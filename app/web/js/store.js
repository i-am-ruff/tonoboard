// Application state, undo history and persistence scheduling.

import * as bridge from "./bridge.js";
import { createCard, layoutColumns, migrateLegacyKanban, newBoardDoc, uid, welcomeBoard } from "./model.js";
import { applyTheme as applyDocumentTheme, readStoredTheme, storeTheme } from "./theme.js";

export const state = {
  board: null,
  boards: [],
  selection: new Set(),
  view: { x: 0, y: 0, zoom: 1 },
  tool: "select",
  connectionSelection: null,
  theme: "light",
  editing: null,
  dirty: false,
  viewDirty: false,
  saveState: "saved", // saved | saving | unsaved | error | conflict
  conflict: null,
  baseUpdatedAt: null,
  loaded: false,
  readOnly: false,
};

function viewStorageKey(boardId) {
  return "ky.view." + boardId;
}

function readStoredView(boardId) {
  try {
    const parsed = JSON.parse(localStorage.getItem(viewStorageKey(boardId)) || "null");
    return parsed && Number.isFinite(Number(parsed.zoom)) ? parsed : null;
  } catch {
    return null;
  }
}

function storeView(boardId, view) {
  if (!boardId || !view) return;
  try {
    localStorage.setItem(
      viewStorageKey(boardId),
      JSON.stringify({ x: Number(view.x) || 0, y: Number(view.y) || 0, zoom: Number(view.zoom) || 1 })
    );
  } catch {
    /* private mode */
  }
}

// The viewport is written from the pan/zoom path, which runs once per frame. localStorage is a
// synchronous write, so keep the latest view in memory and persist it once the gesture pauses.
const VIEW_STORE_MS = 250;
let viewStoreTimer = 0;
let viewStorePending = null;

function scheduleViewStore(boardId, view) {
  if (!boardId || !view) return;
  viewStorePending = { boardId, view };
  if (viewStoreTimer) return;
  viewStoreTimer = setTimeout(flushViewStore, VIEW_STORE_MS);
}

function flushViewStore() {
  clearTimeout(viewStoreTimer);
  viewStoreTimer = 0;
  const pending = viewStorePending;
  viewStorePending = null;
  if (pending) storeView(pending.boardId, pending.view);
}

const subscribers = new Set();
export function subscribe(fn) {
  subscribers.add(fn);
  return () => subscribers.delete(fn);
}
export function notify(kind = "board") {
  // Viewport is a per-device preference. Keeping it out of the board row avoids multi-window
  // write conflicts when the same board is open on a desktop and a phone/tunnel at once.
  if (kind === "view" && state.loaded && state.board) {
    state.viewDirty = false;
    scheduleViewStore(state.board.id, state.view);
  }
  for (const fn of subscribers) {
    try {
      fn(kind);
    } catch (error) {
      console.error("[store] subscriber failed", error);
    }
  }
}

// ------------------------------------------------------------------ history

export const history = { past: [], future: [] };

function historyEntry(board, label = "") {
  return { snapshot: JSON.stringify(board), label: String(label || "") };
}

function parseHistoryEntry(entry) {
  if (typeof entry === "string") return { doc: JSON.parse(entry), label: "" };
  return { doc: JSON.parse(entry.snapshot), label: entry.label || "" };
}

export function checkpoint(label = "") {
  if (!state.board) return;
  history.past.push(historyEntry(state.board, label));
  if (history.past.length > 120) history.past.shift();
  history.future.length = 0;
  notify("history");
}

function restoreHistory() {
  const board = state.board;
  if (!board) return;
  state.selection = new Set();
  state.editing = null;
  layoutColumns(board);
  state.view = readStoredView(board.id) || state.view;
  notify("board");
  notify("view");
  notify("history");
  scheduleSave();
}

export function undo() {
  if (!history.past.length || !state.board) return;
  const prev = parseHistoryEntry(history.past.pop());
  history.future.push(historyEntry(state.board, prev.label));
  state.board = prev.doc;
  restoreHistory();
}

export function redo() {
  if (!history.future.length || !state.board) return;
  const next = parseHistoryEntry(history.future.pop());
  history.past.push(historyEntry(state.board, next.label));
  state.board = next.doc;
  restoreHistory();
}

export function undoLabel() {
  const last = history.past[history.past.length - 1];
  return last && typeof last === "object" ? last.label || "" : "";
}

export function redoLabel() {
  const last = history.future[history.future.length - 1];
  return last && typeof last === "object" ? last.label || "" : "";
}

export function canUndo() {
  return history.past.length > 0;
}
export function canRedo() {
  return history.future.length > 0;
}

// ---------------------------------------------------------------- selections

let activeContextTimer = 0;

function scheduleActiveContextSync() {
  if (resetInProgress) return;
  clearTimeout(activeContextTimer);
  activeContextTimer = setTimeout(() => {
    activeContextTimer = 0;
    const boardId = state.board?.id || null;
    const selected = [...state.selection];
    void bridge.setActiveContext(boardId, selected);
  }, 140);
}

export function selectedCards() {
  if (!state.board) return [];
  return state.board.cards.filter((card) => state.selection.has(card.id));
}

export function setSelection(ids) {
  state.selection = new Set(ids);
  notify("selection");
  scheduleActiveContextSync();
}

export function toggleSelection(id) {
  if (state.selection.has(id)) state.selection.delete(id);
  else state.selection.add(id);
  notify("selection");
  scheduleActiveContextSync();
}

export function clearSelection() {
  if (!state.selection.size) return;
  state.selection.clear();
  notify("selection");
  scheduleActiveContextSync();
}

// ------------------------------------------------------------------ live MCP sync

let externalSyncTimer = 0;
let externalSyncInFlight = false;

export function startExternalSync() {
  if (!bridge.hasTauri || externalSyncTimer) return;
  externalSyncTimer = setInterval(async () => {
    if (
      externalSyncInFlight ||
      resetInProgress ||
      saveInFlight ||
      !state.loaded ||
      !state.board ||
      state.dirty ||
      state.editing ||
      state.conflict ||
      state.readOnly ||
      document.visibilityState !== "visible"
    ) {
      return;
    }
    const boardId = state.board.id;
    const localBase = Number(state.baseUpdatedAt || 0);
    externalSyncInFlight = true;
    try {
      const remoteUpdatedAt = await bridge.getBoardUpdatedAt(boardId);
      if (
        typeof remoteUpdatedAt === "number" &&
        Number.isFinite(remoteUpdatedAt) &&
        remoteUpdatedAt > localBase &&
        state.board?.id === boardId &&
        !state.dirty &&
        !saveInFlight &&
        !state.editing
      ) {
        const raw = await bridge.loadBoard(boardId);
        if (!raw || state.board?.id !== boardId || state.dirty || state.editing) return;
        const doc = JSON.parse(raw);
        if (!Array.isArray(doc.trash)) doc.trash = [];
        const prevBoard = state.board;
        const prevById = new Map((prevBoard.cards || []).map((c) => [c.id, JSON.stringify(c)]));
        const nextById = new Map((doc.cards || []).map((c) => [c.id, c]));
        const added = [];
        const updated = [];
        for (const card of doc.cards || []) {
          const old = prevById.get(card.id);
          if (!old) added.push(card);
          else if (old !== JSON.stringify(card)) updated.push(card);
        }
        let removedCount = 0;
        for (const id of prevById.keys()) {
          if (!nextById.has(id)) removedCount += 1;
        }
        const summary = summarizeExternalDiff(added, updated, removedCount);
        // Push pre-MCP board snapshot onto Undo history so agent edits are 1-click reversible.
        history.past.push(historyEntry(prevBoard, summary));
        if (history.past.length > 120) history.past.shift();
        history.future.length = 0;

        const keepView = { ...state.view };
        const validIds = new Set((doc.cards || []).map((card) => card.id));
        const keptSelection = [...state.selection].filter((id) => validIds.has(id));
        state.board = doc;
        state.baseUpdatedAt = Number.isFinite(doc.updatedAt) ? doc.updatedAt : remoteUpdatedAt;
        state.view = keepView;
        state.selection = new Set(keptSelection);
        notify("board");
        notify("selection");
        notify("history");
        void refreshBoards();
        window.dispatchEvent(
          new CustomEvent("mn:mcp-sync", {
            detail: {
              summary,
              addedIds: added.map((c) => c.id),
              updatedIds: updated.map((c) => c.id),
              changedIds: [...added.map((c) => c.id), ...updated.map((c) => c.id)],
              removedCount,
            },
          })
        );
      }
    } catch {
      /* retry on next tick */
    } finally {
      externalSyncInFlight = false;
    }
  }, 1200);
}

function summarizeExternalDiff(added, updated, removedCount) {
  const plural = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;
  if (added.length > 0 && updated.length === 0 && removedCount === 0) {
    const types = new Set(added.map((c) => c.type));
    const kind = types.size === 1 ? (added[0].type === "color" ? "swatch" : added[0].type) : "card";
    return `MCP added ${plural(added.length, kind)}`;
  }
  if (updated.length > 0 && added.length === 0 && removedCount === 0) {
    return `MCP updated ${plural(updated.length, "card")}`;
  }
  if (removedCount > 0 && added.length === 0 && updated.length === 0) {
    return `MCP removed ${plural(removedCount, "card")}`;
  }
  const parts = [];
  if (added.length) parts.push(`+${added.length}`);
  if (updated.length) parts.push(`${updated.length} edited`);
  if (removedCount) parts.push(`-${removedCount}`);
  return parts.length ? `MCP synced (${parts.join(", ")})` : "MCP updated board";
}

export function computeFitView(doc, { cardIds = null, padding = 72, maxZoom = 1 } = {}) {
  if (!doc || !Array.isArray(doc.cards) || !doc.cards.length) return null;
  const viewport = typeof document !== "undefined" ? document.getElementById("viewport") : null;
  const width = viewport?.clientWidth || (typeof window !== "undefined" ? window.innerWidth - 64 : 1200);
  const height = viewport?.clientHeight || (typeof window !== "undefined" ? window.innerHeight - 64 : 760);
  const filter = cardIds && cardIds.size ? cardIds : null;
  const targets = doc.cards.filter((card) => {
    if (card.parentId && !filter) return false;
    if (filter && !filter.has(card.id)) return false;
    return Number.isFinite(card.x) && Number.isFinite(card.y);
  });
  if (!targets.length) return null;
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const card of targets) {
    const w = Math.max(40, Number(card.w) || 240);
    const h = Math.max(40, Number(card.h) || 140);
    minX = Math.min(minX, card.x);
    minY = Math.min(minY, card.y);
    maxX = Math.max(maxX, card.x + w);
    maxY = Math.max(maxY, card.y + h);
  }
  const contentW = Math.max(1, maxX - minX);
  const contentH = Math.max(1, maxY - minY);
  const availW = Math.max(120, width - padding * 2);
  const availH = Math.max(120, height - padding * 2);
  const zoom = Math.max(0.25, Math.min(maxZoom, Math.min(availW / contentW, availH / contentH)));
  const cx = (minX + maxX) / 2;
  const cy = (minY + maxY) / 2;
  return {
    x: Math.round(width / 2 - cx * zoom),
    y: Math.round(height / 2 - cy * zoom),
    zoom: Number(zoom.toFixed(3)),
  };
}

// ------------------------------------------------------------------ saving

let saveTimer = 0;
let retryTimer = 0;
let retryDelay = 1000;
let saveInFlight = false;
let resetInProgress = false;

// Autosave is intentionally aggressive. Web/localStorage builds persist a board on a short throttle
// even while the user keeps typing; desktop keeps a small idle window before its SQLite write.
const IDLE_SAVE_MS = bridge.hasWeb ? 80 : 250;
const MAX_RETRY_DELAY = 30000;

export function markDirty(kind = "board") {
  if (!state.board || state.readOnly) return;
  state.board.updatedAt = Date.now();
  state.dirty = true;
  scheduleSave();
  notify(kind);
}

export function scheduleSave() {
  if (resetInProgress || !state.board || state.readOnly) return;
  state.dirty = true;
  if (!autoSaveEnabled()) {
    state.saveState = "unsaved";
    notify("save");
    return;
  }
  state.saveState = "saving";
  notify("save");
  const pending = saveTimer;
  clearTimeout(saveTimer);
  // Both remote team boards and browser-localStorage boards save on a short throttle even while the
  // user keeps typing. Keep an already scheduled save instead of resetting it on every keystroke.
  if (bridge.hasWeb && pending) return;
  saveTimer = setTimeout(saveNow, IDLE_SAVE_MS);
}

function autoSaveEnabled() {
  try {
    const raw = localStorage.getItem("ky.settings");
    if (!raw) return true;
    return JSON.parse(raw).autoUpdateOpenDocuments !== false;
  } catch {
    return true;
  }
}

function clearRetry() {
  if (retryTimer) {
    clearTimeout(retryTimer);
    retryTimer = 0;
  }
}

function scheduleRetry() {
  if (retryTimer) return;
  retryTimer = setTimeout(() => {
    retryTimer = 0;
    saveNow();
  }, retryDelay);
  retryDelay = Math.min(retryDelay * 2, MAX_RETRY_DELAY);
}

function isConflict(error) {
  const text = String((error && error.message) || error || "");
  return text.startsWith("conflict:") || text.includes("conflict:");
}

function dispatchConflict(conflict) {
  window.dispatchEvent(
    new CustomEvent("mn:save-conflict", {
      detail: { boardId: conflict.boardId, title: conflict.title, doc: conflict.doc },
    })
  );
}

// Called by the destructive reset flows before the native/web database is wiped. The in-memory
// board must not be written back by an autosave or beforeunload handler during the reload.
export function prepareForReset() {
  resetInProgress = true;
  clearTimeout(saveTimer);
  clearTimeout(retryTimer);
  clearTimeout(viewStoreTimer);
  saveTimer = 0;
  retryTimer = 0;
  viewStoreTimer = 0;
  viewStorePending = null;
  state.dirty = false;
  state.viewDirty = false;
  state.conflict = null;
  state.board = null;
  state.boards = [];
  state.selection = new Set();
  state.editing = null;
  state.loaded = false;
}

export async function saveNow() {
  if (resetInProgress || !state.board || state.readOnly) return;
  flushViewStore();
  if (state.conflict) {
    // Keep asking the user to resolve the conflict instead of overwriting either version.
    // A pan or zoom alone must not interrupt them with a dialog; that view is simply not saved.
    if (state.dirty) dispatchConflict(state.conflict);
    else state.viewDirty = false;
    return;
  }
  if (!state.dirty && !state.viewDirty) return;
  if (saveInFlight) {
    // A change arrived while a save was running; retry shortly instead of dropping it.
    clearTimeout(saveTimer);
    saveTimer = setTimeout(saveNow, 500);
    return;
  }
  saveInFlight = true;
  clearTimeout(saveTimer);
  saveTimer = 0;
  const hadContentChanges = state.dirty;
  state.dirty = false;
  state.viewDirty = false;
  const snapshot = JSON.stringify(state.board);
  const boardId = state.board.id;
  const base = Number.isFinite(state.baseUpdatedAt) ? state.baseUpdatedAt : null;
  try {
    const updatedAt = await bridge.saveBoard(boardId, snapshot, base);
    if (typeof updatedAt === "number" && Number.isFinite(updatedAt)) {
      state.baseUpdatedAt = updatedAt;
    }
    retryDelay = 1000;
    clearRetry();
    state.viewDirty = false;
    state.saveState = state.dirty ? "saving" : "saved";
    window.dispatchEvent(
      new CustomEvent("mn:board-saved", { detail: { boardId, board: state.board } })
    );
  } catch (error) {
    console.error("[store] save failed", error);
    if (isConflict(error)) {
      if (!hadContentChanges && !state.dirty) {
        // Only the viewport was being flushed, so there is nothing worth interrupting the user for.
        state.viewDirty = false;
        state.saveState = "saved";
      } else {
        state.dirty = true;
        state.saveState = "conflict";
        state.conflict = {
          boardId,
          title: state.board && state.board.title ? state.board.title : "Untitled board",
          doc: snapshot,
        };
        dispatchConflict(state.conflict);
      }
    } else {
      state.dirty = true;
      state.saveState = "error";
      scheduleRetry();
    }
  } finally {
    saveInFlight = false;
    notify("save");
  }
}

/// Resolve a write conflict without losing either version: load the newer document from disk,
/// or keep the local document as a separate board.
export async function resolveSaveConflict(mode, conflictOverride = null) {
  const conflict = conflictOverride || state.conflict;
  if (!conflict) return;
  state.conflict = null;
  state.saveState = "saved";
  notify("save");
  if (mode === "copy") {
    let local;
    try {
      local =
        state.board && state.board.id === conflict.boardId
          ? JSON.parse(JSON.stringify(state.board))
          : JSON.parse(conflict.doc);
    } catch {
      local = JSON.parse(conflict.doc);
    }
    local.id = uid("b");
    local.title = `${local.title || "Untitled board"} (copy)`;
    local.parentId = null;
    local.createdAt = Date.now();
    local.updatedAt = Date.now();
    local.trash = [];
    try {
      await bridge.saveBoard(local.id, JSON.stringify(local), null);
    } catch (error) {
      console.error("[store] could not save the conflict copy", error);
      state.saveState = "error";
      notify("save");
      window.dispatchEvent(
        new CustomEvent("mn:toast", {
          detail: { message: "Could not save a copy; your edits are still in memory" },
        })
      );
      return;
    }
    state.dirty = false;
    clearTimeout(saveTimer);
    clearRetry();
    await openBoard(local.id, { flush: false });
    window.dispatchEvent(
      new CustomEvent("mn:toast", { detail: { message: "Your version was saved as a copy" } })
    );
    return;
  }
  state.dirty = false;
  clearTimeout(saveTimer);
  clearRetry();
  await openBoard(conflict.boardId, { flush: false });
}

// ------------------------------------------------------------------ boards

export async function refreshBoards() {
  state.boards = await bridge.listBoards();
  notify("boards");
}

/// Pick a board that can actually be opened: a root project first, never a trashed or nested board.
export function firstOpenableBoard() {
  const roots = state.boards.filter((board) => !board.parentId && !board.trashedAt);
  return roots.find((board) => !board.archivedAt) || roots[0] || state.boards.find((board) => !board.trashedAt) || null;
}

function applyTheme(theme) {
  state.theme = theme;
  applyDocumentTheme(theme);
  storeTheme(theme, { key: "ky.theme" });
  notify("theme");
}

export function setTheme(theme) {
  // Theme is a global appearance preference: it is stored once for the app and must not be
  // written into the board document, otherwise switching boards changes the theme.
  applyTheme(theme);
}

export async function openBoard(id, { flush = true } = {}) {
  if (state.conflict) {
    // A conflict is unresolved; do not abandon the unsaved local version silently.
    dispatchConflict(state.conflict);
    return null;
  }
  if (flush && state.board && state.board.id !== id) {
    // Flush pending edits so the board we leave is consistent on disk (and visible to panels).
    await saveNow();
    if (state.conflict) {
      dispatchConflict(state.conflict);
      return null;
    }
    if (state.saveState === "error") {
      window.dispatchEvent(
        new CustomEvent("mn:toast", {
          detail: { message: "Could not save the current board; staying here to retry" },
        })
      );
      return null;
    }
  }
  const raw = await bridge.loadBoard(id);
  let doc = null;
  if (raw) {
    try {
      doc = JSON.parse(raw);
    } catch (error) {
      console.error("[store] corrupt board", error);
    }
  }
  if (!doc) {
    // Never materialise a phantom board from a missing id: board cards, notifications and stale URLs
    // can point at a board that no longer exists, and silently creating "Untitled board" polluted the
    // local workspace list. Fall back to another board (or the welcome board) instead.
    console.warn("[store] board not found", id);
    if (typeof window !== "undefined") {
      window.dispatchEvent(
        new CustomEvent("mn:toast", { detail: { message: "That board no longer exists" } })
      );
    }
    const fallback = state.boards.find(
      (board) => board.id !== id && !board.trashedAt && !board.archivedAt
    );
    if (fallback) return openBoard(fallback.id, { flush: false });
    return createBoard("Home", { withWelcome: true });
  }
  if (!Array.isArray(doc.trash)) doc.trash = [];
  if (migrateLegacyKanban(doc)) {
    doc.updatedAt = Date.now();
  }
  state.board = doc;
  state.readOnly = false;
  // Legacy builds stored a theme per board. Ignore it: the global preference above wins, so a
  // board saved in the past cannot flip the theme when it is opened.
  layoutColumns(doc);
  const storedView = readStoredView(doc.id);
  state.view = storedView || computeFitView(doc, { maxZoom: 1 }) || doc.view || { x: 0, y: 0, zoom: 1 };
  state.selection = new Set();
  state.editing = null;
  state.loaded = true;
  state.saveState = "saved";
  state.conflict = null;
  state.dirty = false;
  state.baseUpdatedAt = Number.isFinite(doc.updatedAt) ? doc.updatedAt : null;
  retryDelay = 1000;
  clearRetry();
  clearTimeout(saveTimer);
  saveTimer = 0;
  localStorage.setItem("ky.lastBoard", doc.id);
  localStorage.setItem("ky.lastLocalBoard", doc.id);
  notify("board");
  notify("view");
  notify("history");
  state.viewDirty = false;
  scheduleActiveContextSync();
  await refreshBoards();
  return doc;
}

export async function createBoard(title = "Untitled board", { withWelcome = false } = {}) {
  const doc = withWelcome ? welcomeBoard() : newBoardDoc(title);
  if (!withWelcome) doc.title = title;
  if (withWelcome) {
    const boardCard = doc.cards.find((card) => card.type === "board");
    if (boardCard) {
      const child = newBoardDoc("Examples board", doc.id);
      const childHeading = createCard("heading", 120, 100, { text: "Examples board" });
      childHeading.w = 320;
      const childNote = createCard("note", 120, 200, {
        text: "Nested boards keep related cards together. Open this board from its card anytime.",
      });
      childNote.w = 320;
      childNote.h = 110;
      child.cards.push(childHeading, childNote);
      child.view = { x: 40, y: -10, zoom: 1 };
      await bridge.saveBoard(child.id, JSON.stringify(child));
      boardCard.boardId = child.id;
    }
  }
  await bridge.saveBoard(doc.id, JSON.stringify(doc), null);
  state.board = doc;
  state.selection = new Set();
  state.editing = null;
  layoutColumns(doc);
  state.view = doc.view || { x: 0, y: 0, zoom: 1 };
  state.loaded = true;
  state.saveState = "saved";
  state.conflict = null;
  state.dirty = false;
  state.baseUpdatedAt = Number.isFinite(doc.updatedAt) ? doc.updatedAt : null;
  retryDelay = 1000;
  clearRetry();
  clearTimeout(saveTimer);
  saveTimer = 0;
  localStorage.setItem("ky.lastBoard", doc.id);
  notify("board");
  notify("view");
  notify("history");
  state.viewDirty = false;
  scheduleActiveContextSync();
  await refreshBoards();
  return doc;
}

export async function removeBoard(id, options = {}) {
  const { openNext = true } = options;
  const remainingRoots = state.boards.filter(
    (board) => board.id !== id && !board.parentId && !board.trashedAt && !board.archivedAt
  );
  if (!remainingRoots.length) {
    window.dispatchEvent(
      new CustomEvent("mn:toast", {
        detail: { message: "Keep at least one local board in Local storage" },
      })
    );
    return;
  }
  const wasOpen = state.board && state.board.id === id;
  if (wasOpen && state.conflict) {
    dispatchConflict(state.conflict);
    return;
  }
  if (wasOpen) {
    // Flush first, then detach, so the next openBoard cannot write the deleted board back to disk.
    await saveNow();
    if (state.conflict) {
      dispatchConflict(state.conflict);
      return;
    }
    if (state.saveState === "error") {
      window.dispatchEvent(
        new CustomEvent("mn:toast", {
          detail: { message: "Could not save this board before deleting it; try again" },
        })
      );
      return;
    }
    state.board = null;
    state.dirty = false;
  }
  await bridge.deleteBoard(id);
  state.baseUpdatedAt = null;
  state.conflict = null;
  await refreshBoards();
  if (state.board && state.board.id === id) {
    state.board = null;
  }
  if (!state.board && openNext) {
    const next = firstOpenableBoard();
    if (next) await openBoard(next.id);
    else await createBoard("Home", { withWelcome: true });
  }
}

export function initTheme() {
  applyTheme(readStoredTheme({ key: "ky.theme", fallback: "light" }));
}

export async function exportCurrentBoard() {
  if (!state.board) return null;
  const json = JSON.stringify(state.board, null, 2);
  return bridge.exportBoard(json);
}
