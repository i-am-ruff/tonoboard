// Board switcher popover: opaque quick list of local boards, Home shortcut, and Board trash.
import { icon } from "./icons.js";

const MAX_VISIBLE_BOARDS = 10;

let popover = null;
let currentBoardId = "";

function escapeText(value) {
  return String(value ?? "")
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function closePopover() {
  popover?.remove();
  popover = null;
}

async function currentBoardState() {
  try {
    const { state } = await import("./store.js");
    return {
      id: state.board?.id || "",
      trashCount: Array.isArray(state.board?.trash) ? state.board.trash.length : 0,
    };
  } catch {
    return { id: "", trashCount: 0 };
  }
}

function ensurePopover(anchor) {
  closePopover();
  popover = document.createElement("section");
  popover.className = "mn-workspace-popover";
  popover.setAttribute("role", "menu");
  popover.setAttribute("aria-label", "Boards");
  const rect = anchor?.getBoundingClientRect();
  const left = Math.max(8, Math.min(window.innerWidth - 280, rect ? rect.left : 12));
  const top = Math.min(window.innerHeight - 80, (rect ? rect.bottom : 46) + 6);
  popover.style.left = `${Math.round(left)}px`;
  popover.style.top = `${Math.round(Math.max(8, top))}px`;
  document.body.append(popover);

  const onKey = (event) => {
    if (event.key !== "Escape") return;
    closePopover();
    document.removeEventListener("keydown", onKey, true);
  };
  document.addEventListener("keydown", onKey, true);

  setTimeout(() => {
    const outside = (event) => {
      if (!popover || popover.contains(event.target) || anchor?.contains(event.target)) return;
      closePopover();
      document.removeEventListener("pointerdown", outside, true);
    };
    document.addEventListener("pointerdown", outside, true);
  }, 0);

  return popover;
}

async function localBoards() {
  const bridge = await import("./bridge.js");
  return (await bridge.listBoards())
    .filter((board) => !board.parentId && !board.archivedAt && !board.trashedAt)
    .slice(0, MAX_VISIBLE_BOARDS);
}

function boardRow(board, canRemove) {
  const isActive = board.id === currentBoardId;
  const remove = canRemove
    ? `<button type="button" class="mn-icon-btn mn-workspace-local-remove" data-local-remove="${escapeText(
        board.id
      )}" title="Remove board" aria-label="Remove ${escapeText(
        board.title || "board"
      )}">${icon("close", 12)}</button>`
    : "";
  return `<div class="mn-workspace-local-row">
    <button type="button" class="mn-workspace-popover-board${isActive ? " is-active" : ""}" data-local-board="${escapeText(
      board.id
    )}">
      <strong>${escapeText(board.title || "Untitled")}</strong>
      ${isActive ? '<span class="mn-ws-current">Current</span>' : ""}
    </button>
    ${remove}
  </div>`;
}

async function renderLocalWorkspaces(view) {
  const target = view.querySelector('[data-role="local-workspaces"]');
  if (!target) return;
  try {
    let boards = await localBoards();
    if (!boards.length) {
      const store = await import("./store.js");
      await store.createBoard("Home", { withWelcome: true });
      boards = await localBoards();
    }
    target.innerHTML = boards.length
      ? boards.map((board) => boardRow(board, boards.length > 1)).join("")
      : `<p class="mn-workspace-empty">No boards yet.</p>`;

    for (const button of target.querySelectorAll("[data-local-board]")) {
      button.addEventListener("click", async () => {
        const store = await import("./store.js");
        await store.openBoard(button.dataset.localBoard, { flush: false });
        closePopover();
      });
    }
    for (const button of target.querySelectorAll("[data-local-remove]")) {
      button.addEventListener("click", async (event) => {
        event.stopPropagation();
        const board = boards.find((entry) => entry.id === button.dataset.localRemove);
        if (!board) return;
        const ui = await import("./ui.js");
        const store = await import("./store.js");
        const confirmed = await ui.confirmAction({
          title: "Remove board?",
          message: `“${escapeText(board.title || "Untitled board")}” and its cards will be permanently deleted from this device.`,
          confirmLabel: "Remove",
        });
        if (!confirmed) return;
        await store.removeBoard(board.id);
        await renderLocalWorkspaces(view);
      });
    }
  } catch {
    target.innerHTML = `<p class="mn-workspace-empty">Could not load boards.</p>`;
  }
}

export async function openWorkspacePopover(anchor, { onOpenTrash, onRename } = {}) {
  const cur = await currentBoardState();
  currentBoardId = cur.id;
  const view = ensurePopover(anchor);
  view.innerHTML = `
    <div class="mn-workspace-popover-head"><span>Boards</span></div>
    <div class="mn-workspace-popover-boards" data-role="local-workspaces"></div>
    <div class="mn-workspace-popover-sep"></div>
    <div class="mn-workspace-popover-actions">
      <button type="button" class="mn-workspace-action" data-ws-new>${icon("plus", 14)}<span>New board</span></button>
      ${onRename ? `<button type="button" class="mn-workspace-action" data-ws-rename>${icon("edit", 14)}<span>Rename current board</span></button>` : ""}
      <button type="button" class="mn-workspace-action" data-ws-home>${icon("board", 14)}<span>All boards (Home)</span></button>
      <button type="button" class="mn-workspace-action" data-ws-trash>${icon("trash", 14)}<span>Board trash</span>${
        cur.trashCount ? `<span class="mn-ws-badge">${cur.trashCount}</span>` : ""
      }</button>
    </div>`;

  view.querySelector("[data-ws-new]")?.addEventListener("click", async () => {
    closePopover();
    const store = await import("./store.js");
    await store.createBoard("New board");
  });
  view.querySelector("[data-ws-rename]")?.addEventListener("click", () => {
    closePopover();
    onRename?.();
  });
  view.querySelector("[data-ws-home]")?.addEventListener("click", async () => {
    closePopover();
    const home = await import("./home.js");
    home.showHome();
  });
  view.querySelector("[data-ws-trash]")?.addEventListener("click", () => {
    closePopover();
    onOpenTrash?.();
  });

  await renderLocalWorkspaces(view);
}
