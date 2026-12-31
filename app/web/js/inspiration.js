// Inspiration panel: incremental 2-column visual masonry backed by Arette 1.2, local folders,
// and web fallback sources. Builds its DOM shell once and updates sections/tiles surgically so
// adding, selecting, hiding, and infinite scrolling never disturb the scroll position.

import { freeSpot } from "./actions.js";
import * as bridge from "./bridge.js";
import { colorNameForHex } from "./color-names.js";
import { openLinkUrl } from "./external-links.js";
import { icon } from "./icons.js";
import { createCard, getCard, maxZ } from "./model.js";
import { resolvePreviewMediaSrc } from "./preview.js";
import { worldPointFromEvent } from "./render.js";
import { checkpoint, markDirty, selectedCards, setSelection, state, subscribe } from "./store.js";
import { toast } from "./ui.js";

const AUTO_OPEN_KEY = "ky.inspiration.autoOpen";
const SOURCE_KEY = "ky.inspiration.source";
const MIGRATED_KEY = "ky.inspiration.migratedAretteV2";

const WHERE_CHOICES = [
  { key: "arette", label: "Arette" },
  { key: "local", label: "My folders" },
  { key: "similar", label: "Other sites" },
];
const KIND_CHOICES = [
  { key: "", label: "All" },
  { key: "photo", label: "Photo" },
  { key: "painting", label: "Painting" },
  { key: "drawing", label: "Drawing" },
  { key: "poster", label: "Poster" },
];
const LOOK_CHOICES = [
  { key: "subject", label: "Same subject" },
  { key: "balanced", label: "Balanced" },
  { key: "style", label: "Same colours" },
];
const STARTER_VIBES = [
  "dark fantasy architecture",
  "brutalist concrete fog",
  "moody cinema lighting",
  "editorial poster layout",
  "botanical watercolor",
  "character costume silhouette",
];
const SKELETON_ASPECTS = [0.76, 1.35, 1.25, 0.72, 0.95, 1.45, 0.82, 1.15, 1.3, 0.78];

let panelEl = null;
let triggerBtn = null;
let dom = null;

let open = false;
let userDismissed = false;
let autoOpen = readAutoOpen();
let activeSource = readStoredSource();
let lookMode = "balanced"; // "subject" | "balanced" | "style"
let activeKind = "";
let activeVaried = ""; // "" | "1"
let activeColour = "";
let activeAvoid = "";
let customQuery = "";

let detailsOpen = false;
let settingsOpen = false;
let popOpen = false;

let loading = false;
let loadingMore = false;
let hasMore = false;
let searchToken = 0;
let inFlightKey = "";
let analysisToken = 0;
let slowSearchTimer = null;

let lastBoardId = null;
let lastSeedSignature = "";
let wholeBoardVibe = false;
let seedAnalysis = null;

// Pivot history: each entry stores { item, colour } so stepping back restores each view cleanly.
let pivotStack = [];

// Incremental feed state (never forces a full-panel redraw).
let colHeights = [0, 0];
let feedMap = new Map();
let shownIds = new Set();
let shownRawIds = new Set();
let hiddenRawIds = new Set();
let pickedIds = new Set();
let hoveredTile = null;

// Spacebar big preview state.
let bigPreviewId = null;
let bigPreviewToken = 0;
const fullPreviewCache = new Map();

// Settings state (loaded lazily when Settings opens, never blocking app startup).
let refFolders = [];
let arenaTokenConfigured = false;
let pexelsKeyConfigured = false;
let aretteConfig = { url: "http://127.0.0.1:8790", helperUrl: "", tokenConfigured: false };
let aretteStatusText = "";
let settingsLoaded = false;

let dragState = null;

function readAutoOpen() {
  try {
    const raw = localStorage.getItem(AUTO_OPEN_KEY);
    if (raw === "true") return true;
    if (raw === "false") return false;
  } catch {
    /* ignore */
  }
  return bridge.hasTauri;
}

function storeAutoOpen(value) {
  autoOpen = Boolean(value);
  try {
    localStorage.setItem(AUTO_OPEN_KEY, autoOpen ? "true" : "false");
  } catch {
    /* ignore */
  }
}

function readStoredSource() {
  try {
    if (localStorage.getItem(MIGRATED_KEY) !== "1") {
      const existing = localStorage.getItem(SOURCE_KEY);
      if (!existing || existing === "similar") {
        localStorage.setItem(SOURCE_KEY, "arette");
      }
      localStorage.setItem(MIGRATED_KEY, "1");
    }
    const raw = localStorage.getItem(SOURCE_KEY);
    if (raw === "arette" || raw === "local" || raw === "similar") return raw;
    if (raw === "arena" || raw === "museum" || raw === "openverse") return "similar";
  } catch {
    /* ignore */
  }
  return "arette";
}

function storeSource(value) {
  activeSource = WHERE_CHOICES.some((entry) => entry.key === value) ? value : "arette";
  try {
    localStorage.setItem(SOURCE_KEY, activeSource);
  } catch {
    /* ignore */
  }
}

function escapeHtml(value) {
  return String(value ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function isArenaUrl(text) {
  const trimmed = String(text || "").trim();
  if (!trimmed) return false;
  try {
    const u = new URL(trimmed);
    const host = u.hostname.toLowerCase();
    return (host === "are.na" || host === "www.are.na") && u.pathname.split("/").filter(Boolean).length >= 2;
  } catch {
    return false;
  }
}

function isAretteMode() {
  return activeSource === "arette" && !isArenaUrl(customQuery);
}

function rawAretteId(id) {
  return String(id || "").replace(/^arette:/, "");
}

function selectedVisualCards() {
  if (!state.board) return [];
  return selectedCards().filter(
    (card) => (card.type === "image" && card.src) || (card.type === "link" && card.headerImage)
  );
}

function selectedVisualCard() {
  const cards = selectedVisualCards();
  return cards.length === 1 ? cards[0] : null;
}

function boardVisualCards() {
  if (!state.board) return [];
  return (state.board.cards || []).filter(
    (card) => (card.type === "image" && card.src) || (card.type === "link" && card.headerImage)
  );
}

function cardImageSrc(card) {
  if (!card) return "";
  return card.type === "image" ? card.src || "" : card.headerImage || "";
}

function currentPivotEntry() {
  return pivotStack.length ? pivotStack[pivotStack.length - 1] : null;
}

function currentPivot() {
  return currentPivotEntry()?.item || null;
}

function tileImageSrc(item) {
  if (!item) return "";
  if (item.localPath || item.source === "local") {
    return resolvePreviewMediaSrc(item.thumbUrl || item.localPath || item.imageUrl);
  }
  return item.thumbUrl || item.imageUrl || "";
}

function shortSourceLabel(item) {
  if (!item) return "";
  let raw = item.arenaChannelTitle || item.creator || "";
  if (!raw && item.sourceUrl) {
    try {
      raw = new URL(item.sourceUrl).hostname;
    } catch {
      raw = "";
    }
  }
  const clean = String(raw || "")
    .trim()
    .replace(/^www\./i, "");
  return clean && clean.length < 21 ? clean : "";
}

function tileCaptionText(item) {
  const dims = item.width && item.height ? `${item.width} × ${item.height}` : "";
  const src = shortSourceLabel(item);
  if (dims && src) return `${dims} · ${src}`;
  return dims || src || "";
}

function whereLabel(key) {
  return WHERE_CHOICES.find((entry) => entry.key === key)?.label || key;
}

function syncButtonState() {
  if (triggerBtn) {
    triggerBtn.classList.toggle("is-active", open);
    triggerBtn.setAttribute("aria-pressed", open ? "true" : "false");
  }
}

function hasSearchSignal() {
  if (currentPivot()) return true;
  if (selectedVisualCards().length) return true;
  if (wholeBoardVibe && boardVisualCards().length) return true;
  if (customQuery.trim()) return true;
  if (activeColour && isAretteMode()) return true;
  if (activeSource === "local") return true;
  return false;
}

// ------------------------------------------------------------------ public API

export function isInspirationOpen() {
  return open;
}

export function openInspiration({ cardId = null, focusSearch = false } = {}) {
  if (!panelEl || !dom) return;
  userDismissed = false;
  open = true;
  panelEl.hidden = false;
  syncButtonState();

  if (cardId && state.board) {
    const card = getCard(state.board, cardId);
    if (card) {
      setSelection([card.id]);
      pivotStack = [];
      customQuery = "";
      activeColour = "";
      hiddenRawIds.clear();
      dom.searchInput.value = "";
      lastSeedSignature = card.id;
      seedAnalysis = null;
      updateSeed();
      updateControls();
      void runSearch({ reset: true });
    }
  } else {
    updateSeed();
    updateControls();
    if (!shownIds.size && !loading && hasSearchSignal()) {
      void runSearch({ reset: true });
    }
  }

  if (focusSearch) {
    requestAnimationFrame(() => dom.searchInput.focus());
  }
}

export function closeInspiration({ dismissed = true } = {}) {
  if (!panelEl) return;
  clearSlowSearchTimer();
  closeBigPreview();
  setPopOpen(false);
  open = false;
  if (dismissed) userDismissed = true;
  panelEl.hidden = true;
  syncButtonState();
}

export function toggleInspiration() {
  if (open) closeInspiration({ dismissed: true });
  else openInspiration();
}

export function initInspiration({ panel, button } = {}) {
  panelEl = panel || document.getElementById("inspiration-panel");
  triggerBtn = button || document.getElementById("inspiration-btn");
  if (!panelEl) return;

  if (triggerBtn) {
    triggerBtn.innerHTML = icon("sparkle", 16);
    triggerBtn.addEventListener("click", () => toggleInspiration());
    syncButtonState();
  }

  buildShell();
  bindEvents();
  updateSeed();
  updateControls();

  subscribe((kind) => {
    if (kind === "board") {
      if (state.board?.id !== lastBoardId) {
        lastBoardId = state.board?.id || null;
        lastSeedSignature = "";
        wholeBoardVibe = false;
        pivotStack = [];
        activeColour = "";
        hiddenRawIds.clear();
        seedAnalysis = null;
        detailsOpen = false;
        if (open) {
          updateSeed();
          updateControls();
          clearFeedView();
        }
      } else if (open) {
        // Undo/redo or card deletion can clear state.selection without a separate "selection" event.
        const currentSig = selectedVisualCards()
          .map((card) => card.id)
          .sort()
          .join(",");
        if (!currentSig && lastSeedSignature) {
          lastSeedSignature = "";
          if (!pivotStack.length && !wholeBoardVibe) {
            seedAnalysis = null;
            detailsOpen = false;
            activeColour = "";
            updateSeed();
            updateControls();
            if (!customQuery.trim() && activeSource !== "local") clearFeedView();
          } else {
            updateSeed();
          }
        } else {
          // Card tags/caption or board items changed (e.g. adding from this panel); keep scroll untouched.
          updateSeed();
        }
      }
    } else if (kind === "selection") {
      onSelectionChanged();
    }
  });
}

// ------------------------------------------------------------------ one-time DOM shell

function buildShell() {
  panelEl.innerHTML = `
    <header class="mn-insp-head">
      <div class="mn-insp-head-title">
        ${icon("sparkle", 14)}
        <span>Inspiration</span>
      </div>
      <div class="mn-insp-head-actions">
        <button type="button" class="mn-insp-ib" data-insp-settings title="Settings" aria-label="Reference settings">${icon("sliders", 14)}</button>
        <button type="button" class="mn-insp-ib" data-insp-close title="Close" aria-label="Close Inspiration panel">${icon("close", 14)}</button>
      </div>
    </header>
    <section class="mn-insp-settings" data-insp-settings-panel hidden></section>
    <div class="mn-insp-ctl" data-insp-ctl>
      <div class="mn-insp-seed" data-insp-seed></div>
      <div class="mn-insp-more" data-insp-more hidden></div>
      <div class="mn-insp-field">
        <span class="mn-insp-field-icon">${icon("search", 13)}</span>
        <input type="text" class="mn-insp-search-input" data-insp-search placeholder="Search, or add words" aria-label="Search" />
        <button type="button" class="mn-insp-ib mn-insp-clear" data-insp-clear-search title="Clear" aria-label="Clear search" hidden>${icon("close", 12)}</button>
      </div>
      <div class="mn-insp-tune" data-insp-tune>
        <div class="mn-insp-seg" data-insp-look role="group" aria-label="What should match">
          ${LOOK_CHOICES.map(
            (c) => `<button type="button" data-insp-look-btn="${c.key}">${escapeHtml(c.label)}</button>`
          ).join("")}
        </div>
        <button type="button" class="mn-insp-ib mn-insp-flt" data-insp-flt title="Filters" aria-label="Filters" aria-expanded="false">${icon("sliders", 15)}</button>
      </div>
      <div class="mn-insp-chips mn-insp-act" data-insp-act hidden></div>
      <div class="mn-insp-pop" data-insp-pop hidden>
        <h4 data-insp-pop-arette-h>Kind</h4>
        <div class="mn-insp-chips" data-insp-kinds></div>
        <h4 data-insp-pop-arette-h>Variety</h4>
        <div class="mn-insp-seg" data-insp-vari role="group" aria-label="Variety">
          <button type="button" data-insp-vari-btn="">Normal</button>
          <button type="button" data-insp-vari-btn="1">More varied</button>
        </div>
        <h4 data-insp-pop-arette-h>Avoid</h4>
        <div class="mn-insp-field mn-insp-avoid-field" data-insp-avoid-wrap>
          <input type="text" class="mn-insp-avoid-input" data-insp-avoid placeholder="people, text, neon" aria-label="Avoid" />
        </div>
        <h4>Pictures from</h4>
        <div class="mn-insp-chips" data-insp-where></div>
      </div>
    </div>
    <div class="mn-insp-scroll" data-insp-scroll>
      <div class="mn-insp-progress" data-insp-progress hidden>
        <span class="mn-insp-spinner" aria-hidden="true"></span>
        <span data-insp-progress-text></span>
      </div>
      <div class="mn-insp-cols" data-insp-cols>
        <div class="mn-insp-col" data-insp-col="0"></div>
        <div class="mn-insp-col" data-insp-col="1"></div>
      </div>
      <div class="mn-insp-msg" data-insp-msg hidden></div>
    </div>
    <div class="mn-insp-bar" data-insp-bar hidden></div>
  `;

  // Spacebar big preview overlay lives in #viewport (covering the board area left of the panel).
  let bigEl = document.getElementById("mn-insp-big");
  if (!bigEl) {
    bigEl = document.createElement("div");
    bigEl.id = "mn-insp-big";
    bigEl.className = "mn-insp-big";
    bigEl.hidden = true;
    bigEl.innerHTML = `<img alt="" />`;
    const host = document.getElementById("viewport") || document.body;
    host.append(bigEl);
  }

  dom = {
    settingsBtn: panelEl.querySelector("[data-insp-settings]"),
    closeBtn: panelEl.querySelector("[data-insp-close]"),
    settingsEl: panelEl.querySelector("[data-insp-settings-panel]"),
    ctl: panelEl.querySelector("[data-insp-ctl]"),
    seedEl: panelEl.querySelector("[data-insp-seed]"),
    moreEl: panelEl.querySelector("[data-insp-more]"),
    searchInput: panelEl.querySelector("[data-insp-search]"),
    clearSearchBtn: panelEl.querySelector("[data-insp-clear-search]"),
    tuneEl: panelEl.querySelector("[data-insp-tune]"),
    lookSeg: panelEl.querySelector("[data-insp-look]"),
    fltBtn: panelEl.querySelector("[data-insp-flt]"),
    actEl: panelEl.querySelector("[data-insp-act]"),
    popEl: panelEl.querySelector("[data-insp-pop]"),
    kindsEl: panelEl.querySelector("[data-insp-kinds]"),
    variSeg: panelEl.querySelector("[data-insp-vari]"),
    avoidWrap: panelEl.querySelector("[data-insp-avoid-wrap]"),
    avoidInput: panelEl.querySelector("[data-insp-avoid]"),
    whereEl: panelEl.querySelector("[data-insp-where]"),
    scrollEl: panelEl.querySelector("[data-insp-scroll]"),
    progressEl: panelEl.querySelector("[data-insp-progress]"),
    progressTextEl: panelEl.querySelector("[data-insp-progress-text]"),
    colsEl: panelEl.querySelector("[data-insp-cols]"),
    cols: [
      panelEl.querySelector('[data-insp-col="0"]'),
      panelEl.querySelector('[data-insp-col="1"]'),
    ],
    msgEl: panelEl.querySelector("[data-insp-msg]"),
    barEl: panelEl.querySelector("[data-insp-bar]"),
    bigEl,
    bigImg: bigEl.querySelector("img"),
  };
}

function bindEvents() {
  panelEl.addEventListener("click", onPanelClick);
  panelEl.addEventListener("change", onPanelChange);
  panelEl.addEventListener("keydown", onPanelKeyDown);
  panelEl.addEventListener("pointerdown", onPanelPointerDown);

  dom.searchInput.addEventListener("input", () => {
    dom.clearSearchBtn.hidden = !dom.searchInput.value;
  });
  dom.avoidInput.addEventListener("blur", () => {
    const val = dom.avoidInput.value.trim();
    if (val !== activeAvoid) {
      activeAvoid = val;
      updateControls();
      void runSearch({ reset: true });
    }
  });

  dom.scrollEl.addEventListener("scroll", maybeLoadMore, { passive: true });
  dom.scrollEl.addEventListener("pointerover", (event) => {
    const tile = event.target.closest?.(".mn-insp-tile");
    if (tile) hoveredTile = tile;
  });
  dom.scrollEl.addEventListener("pointerleave", () => {
    hoveredTile = null;
  });

  document.addEventListener("pointerdown", (event) => {
    if (popOpen && !event.target.closest("[data-insp-pop], [data-insp-flt]")) {
      setPopOpen(false);
    }
  });

  document.addEventListener("keydown", onGlobalKeyDown);
  window.addEventListener("pointermove", onWindowPointerMove);
  window.addEventListener("pointerup", onWindowPointerUp);
  window.addEventListener("pointercancel", cancelTileDrag);
  window.addEventListener("mn:open-inspiration", (event) => {
    openInspiration({ cardId: event.detail?.cardId || null });
  });
}

// ------------------------------------------------------------------ settings (lazy loaded)

async function refreshSettingsData() {
  settingsLoaded = true;
  try {
    refFolders = await bridge.listReferenceFolders();
    arenaTokenConfigured = await bridge.getArenaTokenStatus();
    pexelsKeyConfigured = await bridge.getPexelsKeyStatus();
    aretteConfig = (await bridge.getAretteConfig()) || {
      url: "http://127.0.0.1:8790",
      helperUrl: "",
      tokenConfigured: false,
    };
  } catch {
    refFolders = [];
    arenaTokenConfigured = false;
    pexelsKeyConfigured = false;
  }
  try {
    const st = await bridge.getAretteStatus();
    if (st?.authRequired) {
      aretteStatusText = "API key required";
    } else {
      const count = Number(st?.images);
      if (Number.isFinite(count) && count > 0) {
        aretteStatusText =
          count >= 1_000_000
            ? `${(count / 1_000_000).toFixed(count >= 10_000_000 ? 0 : 1)}M images`
            : `${count.toLocaleString()} images`;
      } else {
        aretteStatusText = "Ready";
      }
    }
  } catch {
    aretteStatusText = "Offline";
  }
  if (settingsOpen) updateSettingsPanel();
}

function setSettingsOpen(next) {
  settingsOpen = Boolean(next);
  dom.settingsEl.hidden = !settingsOpen;
  dom.settingsBtn.classList.toggle("is-on", settingsOpen);
  if (settingsOpen) {
    setPopOpen(false);
    updateSettingsPanel();
    void refreshSettingsData();
  }
}

function updateSettingsPanel() {
  if (!settingsOpen) {
    dom.settingsEl.hidden = true;
    return;
  }
  dom.settingsEl.hidden = false;
  const fallbackCount = [aretteConfig.helperUrl, pexelsKeyConfigured, arenaTokenConfigured].filter(Boolean).length;
  dom.settingsEl.innerHTML = `
    <div class="mn-insp-settings-block">
      <div class="mn-insp-settings-head">
        <span>Arette server</span>
        <span class="mn-insp-muted mn-insp-server-meta">${escapeHtml(
          aretteStatusText || (settingsLoaded ? "Offline" : "Checking…")
        )}</span>
      </div>
      <div class="mn-insp-token-row">
        <input type="text" class="ky-input" data-insp-arette-url value="${escapeHtml(
          aretteConfig.url || "http://127.0.0.1:8790"
        )}" placeholder="https://your-arette-server or http://127.0.0.1:8790" />
      </div>
      <div class="mn-insp-token-row">
        <input type="password" class="ky-input" data-insp-arette-token placeholder="${
          aretteConfig.tokenConfigured
            ? "API key saved (enter new to replace)"
            : "Bearer API key (optional for local server)"
        }" />
        <button type="button" class="mn-insp-mini-btn" data-insp-save-arette>Save</button>
        ${
          aretteConfig.tokenConfigured
            ? `<button type="button" class="mn-insp-mini-btn" data-insp-clear-arette-token>Clear</button>`
            : ""
        }
      </div>
    </div>
    <div class="mn-insp-settings-block">
      <div class="mn-insp-settings-head">
        <span>Local folders</span>
        <button type="button" class="mn-insp-mini-btn" data-insp-pick-folder>${icon("folder", 12)}<span>Add folder</span></button>
      </div>
      ${
        refFolders.length
          ? `<ul class="mn-insp-folder-list">${refFolders
              .map(
                (folder) =>
                  `<li><span title="${escapeHtml(folder)}">${escapeHtml(
                    folder
                  )}</span><button type="button" class="mn-insp-ib" data-insp-remove-folder="${escapeHtml(
                    folder
                  )}" title="Remove folder">${icon("close", 12)}</button></li>`
              )
              .join("")}</ul>`
          : `<div class="mn-insp-muted">No folders added yet. Add a folder for offline matching.</div>`
      }
    </div>
    <label class="mn-insp-check-row">
      <input type="checkbox" class="mn-check" data-insp-auto-open ${autoOpen ? "checked" : ""} />
      <span>Auto-open when selecting an image</span>
    </label>
    <details class="mn-insp-disclosure">
      <summary>
        <span>Other sources &amp; local GPU</span>
        <span class="mn-insp-muted">${fallbackCount ? `${fallbackCount} active` : "Optional"}</span>
      </summary>
      <div class="mn-insp-disclosure-body">
        <div class="mn-insp-settings-block">
          <div class="mn-insp-settings-head">
            <span>Local GPU helper</span>
            <span class="mn-insp-muted">${aretteConfig.helperUrl ? "Configured" : "Optional"}</span>
          </div>
          <div class="mn-insp-token-row">
            <input type="text" class="ky-input" data-insp-arette-helper value="${escapeHtml(
              aretteConfig.helperUrl || ""
            )}" placeholder="http://127.0.0.1:8791" title="Optional local --measure-only helper for remote Arette servers" />
            <button type="button" class="mn-insp-mini-btn" data-insp-save-arette>Save</button>
          </div>
        </div>
        <div class="mn-insp-settings-block">
          <div class="mn-insp-settings-head">
            <span>Pexels API key</span>
            <span class="mn-insp-muted">${pexelsKeyConfigured ? "Saved" : "Optional"}</span>
          </div>
          <div class="mn-insp-token-row">
            <input type="password" class="ky-input" data-insp-pexels-key placeholder="${
              pexelsKeyConfigured ? "Key saved (enter new to replace)" : "Paste Pexels API key"
            }" />
            <button type="button" class="mn-insp-mini-btn" data-insp-save-pexels>Save</button>
            ${
              pexelsKeyConfigured
                ? `<button type="button" class="mn-insp-mini-btn" data-insp-clear-pexels>Clear</button>`
                : ""
            }
          </div>
        </div>
        <div class="mn-insp-settings-block">
          <div class="mn-insp-settings-head">
            <span>Are.na v3 token</span>
            <span class="mn-insp-muted">${arenaTokenConfigured ? "Saved" : "Public mode"}</span>
          </div>
          <div class="mn-insp-token-row">
            <input type="password" class="ky-input" data-insp-arena-token placeholder="${
              arenaTokenConfigured ? "Token saved (enter new to replace)" : "Personal access token"
            }" />
            <button type="button" class="mn-insp-mini-btn" data-insp-save-token>Save</button>
            ${
              arenaTokenConfigured
                ? `<button type="button" class="mn-insp-mini-btn" data-insp-clear-token>Clear</button>`
                : ""
            }
          </div>
        </div>
      </div>
    </details>
  `;
}

// ------------------------------------------------------------------ selection & analysis

function onSelectionChanged() {
  const cards = selectedVisualCards();
  if (cards.length) {
    const signature = cards
      .map((card) => card.id)
      .sort()
      .join(",");
    const changed = signature !== lastSeedSignature;
    if (autoOpen && !userDismissed && !open) {
      open = true;
      panelEl.hidden = false;
      syncButtonState();
    }
    if (open && changed) {
      lastSeedSignature = signature;
      wholeBoardVibe = false;
      pivotStack = [];
      activeColour = "";
      hiddenRawIds.clear();
      seedAnalysis = null;
      updateSeed();
      updateControls();
      void runSearch({ reset: true });
    }
  } else if (open) {
    lastSeedSignature = "";
    if (!pivotStack.length && !wholeBoardVibe) {
      seedAnalysis = null;
      detailsOpen = false;
      activeColour = "";
      updateSeed();
      updateControls();
      if (!customQuery.trim() && activeSource !== "local") {
        clearFeedView();
      }
    }
  }
}

async function analyzeSelectedCard(card) {
  const src = cardImageSrc(card);
  if (!src) return null;
  const token = ++analysisToken;
  try {
    const analysis = await bridge.analyzeCardImage(src);
    if (token !== analysisToken) return null;
    seedAnalysis = analysis;
    if (analysis?.palette?.length && !card.palette?.length) {
      card.palette = analysis.palette;
    }
    if (open) updateSeed();
    return analysis;
  } catch {
    return null;
  }
}

// ------------------------------------------------------------------ top seed & details updaters

function currentSeedPalette() {
  const pivot = currentPivot();
  if (pivot) {
    if (Array.isArray(pivot.colours) && pivot.colours.length) return pivot.colours;
    if (seedAnalysis?.palette?.length) return seedAnalysis.palette;
    if (pivot.accentColor) return [pivot.accentColor];
    return [];
  }
  const cards = selectedVisualCards();
  if (seedAnalysis?.palette?.length) return seedAnalysis.palette;
  if (cards.length === 1 && Array.isArray(cards[0].palette) && cards[0].palette.length) {
    return cards[0].palette;
  }
  return [];
}

function renderPaletteStripHtml(palette) {
  const arette = isAretteMode();
  const colors = palette.slice(0, 5);
  if (!colors.length) {
    return `<div class="mn-insp-pal is-empty"></div>`;
  }
  return `<div class="mn-insp-pal${arette ? "" : " is-off"}">${colors
    .map(
      (hex) =>
        `<button type="button" style="background:${escapeHtml(hex)}" data-insp-colour="${escapeHtml(
          hex
        )}" class="${activeColour.toLowerCase() === hex.toLowerCase() ? "is-on" : ""}" title="${
          arette ? `Find ${escapeHtml(hex)}` : "Colour filter requires Arette"
        }" aria-label="Find ${escapeHtml(hex)}"></button>`
    )
    .join("")}</div>`;
}

function updateSeed() {
  if (!dom) return;
  const pivot = currentPivot();
  const cards = selectedVisualCards();
  const single = cards.length === 1 ? cards[0] : null;
  const palette = currentSeedPalette();

  if (pivot) {
    const imgSrc = tileImageSrc(pivot);
    dom.seedEl.classList.remove("is-empty-state");
    dom.seedEl.innerHTML = `
      <button type="button" class="mn-insp-ib" data-insp-back title="${
        pivotStack.length > 1 ? "Previous" : "Back"
      }" aria-label="Back">${icon("back", 14)}</button>
      <img class="mn-insp-seed-thumb" src="${escapeHtml(imgSrc)}" alt="" draggable="false" />
      ${renderPaletteStripHtml(palette)}
      <button type="button" class="mn-insp-ib" data-insp-add-pivot title="Add to board" aria-label="Add to board">${icon("plus", 14)}</button>
    `;
    dom.moreEl.hidden = true;
    return;
  }

  if (single) {
    const imgSrc = resolvePreviewMediaSrc(cardImageSrc(single));
    dom.seedEl.classList.remove("is-empty-state");
    dom.seedEl.innerHTML = `
      <img class="mn-insp-seed-thumb" src="${escapeHtml(imgSrc)}" alt="" draggable="false" />
      ${renderPaletteStripHtml(palette)}
      <button type="button" class="mn-insp-ib" data-insp-details title="Details" aria-label="Details" aria-expanded="${detailsOpen}">${icon(
        detailsOpen ? "chevronUp" : "chevronDown",
        14
      )}</button>
    `;
    updateDetailsPanel(single, cards, palette);
    return;
  }

  if (cards.length > 1) {
    const thumbs = cards.slice(0, 2).map((c) => resolvePreviewMediaSrc(cardImageSrc(c)));
    dom.seedEl.classList.remove("is-empty-state");
    dom.seedEl.innerHTML = `
      <div class="mn-insp-seed-stack" title="${cards.length} images selected">
        ${thumbs[1] ? `<img class="mn-insp-stack-back" src="${escapeHtml(thumbs[1])}" alt="" draggable="false" />` : ""}
        <img class="mn-insp-stack-front" src="${escapeHtml(thumbs[0])}" alt="" draggable="false" />
        <span class="mn-insp-stack-count">${cards.length}</span>
      </div>
      ${renderPaletteStripHtml(palette)}
      <button type="button" class="mn-insp-ib" data-insp-details title="Details" aria-label="Details" aria-expanded="${detailsOpen}">${icon(
        detailsOpen ? "chevronUp" : "chevronDown",
        14
      )}</button>
    `;
    updateDetailsPanel(null, cards, palette);
    return;
  }

  if (wholeBoardVibe) {
    const visuals = boardVisualCards();
    const thumbs = visuals.slice(0, 2).map((c) => resolvePreviewMediaSrc(cardImageSrc(c)));
    dom.seedEl.classList.remove("is-empty-state");
    dom.seedEl.innerHTML = `
      <div class="mn-insp-seed-stack" title="Whole board (${visuals.length} images)">
        ${thumbs[1] ? `<img class="mn-insp-stack-back" src="${escapeHtml(thumbs[1])}" alt="" draggable="false" />` : ""}
        ${thumbs[0] ? `<img class="mn-insp-stack-front" src="${escapeHtml(thumbs[0])}" alt="" draggable="false" />` : ""}
        <span class="mn-insp-stack-count">${visuals.length}</span>
      </div>
      ${renderPaletteStripHtml(palette)}
      <button type="button" class="mn-insp-ib" data-insp-clear-board-vibe title="Clear whole-board match" aria-label="Clear whole-board match">${icon("close", 13)}</button>
    `;
    dom.moreEl.hidden = true;
    return;
  }

  // Nothing selected: "Match this whole board" + starter vibe chips.
  const visuals = boardVisualCards();
  dom.seedEl.classList.add("is-empty-state");
  dom.seedEl.innerHTML = `
    <div class="mn-insp-empty-seed">
      ${
        visuals.length
          ? `<button type="button" class="mn-insp-board-btn" data-insp-whole-board>${icon("sparkle", 13)}<span>Match this whole board</span></button>`
          : ""
      }
      <div class="mn-insp-chips">
        ${STARTER_VIBES.map(
          (vibe) =>
            `<button type="button" class="mn-insp-chip" data-insp-starter="${escapeHtml(vibe)}">${escapeHtml(
              vibe
            )}</button>`
        ).join("")}
      </div>
    </div>
  `;
  dom.moreEl.hidden = true;
}

function updateDetailsPanel(single, cards, palette) {
  if (!detailsOpen || (!single && cards.length < 2)) {
    dom.moreEl.hidden = true;
    return;
  }
  const activeTagFocus = document.activeElement?.matches?.("[data-insp-tag-input]");
  const savedTagDraft = activeTagFocus ? document.activeElement.value : "";

  dom.moreEl.hidden = false;
  const dims = single
    ? seedAnalysis?.width && seedAnalysis?.height
      ? `${seedAnalysis.width} × ${seedAnalysis.height}`
      : `${Math.round(single.w)} × ${Math.round(single.h)}`
    : `${cards.length} selected`;
  const heading = single ? single.caption || single.title || "Selected image" : `${cards.length} images selected`;

  const tagSet = new Set();
  for (const c of cards) {
    for (const t of c.tags || []) tagSet.add(t);
  }
  const userTags = [...tagSet];
  const suggestedMood = (seedAnalysis?.moodTags || [])
    .filter((t) => !["landscape", "portrait", "square"].includes(t))
    .filter((t) => !userTags.some((u) => u.toLowerCase() === t.toLowerCase()))
    .slice(0, 4);

  dom.moreEl.innerHTML = `
    <div class="mn-insp-more-head">
      <b>${escapeHtml(heading)}</b>
      <span>${escapeHtml(dims)}</span>
    </div>
    ${
      single?.sourceUrl
        ? `<button type="button" class="mn-insp-link-btn" data-insp-open-url="${escapeHtml(
            single.sourceUrl
          )}">${icon("externalLink", 11)}<span>Open source</span></button>`
        : ""
    }
    ${
      palette.length
        ? `<div class="mn-insp-chips">
            ${palette
              .slice(0, 5)
              .map(
                (hex) =>
                  `<button type="button" class="mn-insp-chip" data-insp-copy-hex="${escapeHtml(
                    hex
                  )}" title="Copy ${escapeHtml(hex)}"><i style="background:${escapeHtml(hex)}"></i>${escapeHtml(
                    hex
                  )}</button>`
              )
              .join("")}
            <button type="button" class="mn-insp-chip" data-insp-drop-palette>Add palette to board</button>
          </div>`
        : ""
    }
    <div class="mn-insp-chips">
      ${userTags
        .map(
          (tag) =>
            `<button type="button" class="mn-insp-chip" data-insp-remove-tag="${escapeHtml(
              tag
            )}" title="Remove tag">${escapeHtml(tag)} ${icon("close", 10)}</button>`
        )
        .join("")}
      ${suggestedMood
        .map(
          (mood) =>
            `<button type="button" class="mn-insp-chip" data-insp-add-tag="${escapeHtml(
              mood
            )}">+ ${escapeHtml(mood)}</button>`
        )
        .join("")}
    </div>
    <div class="mn-insp-field mn-insp-tag-field">
      <span class="mn-insp-field-icon">${icon("tag", 12)}</span>
      <input type="text" class="mn-insp-tag-input" data-insp-tag-input value="${escapeHtml(
        savedTagDraft
      )}" placeholder="${single ? "Add tag..." : `Tag all ${cards.length} images...`}" />
    </div>
  `;

  if (activeTagFocus) {
    const input = dom.moreEl.querySelector("[data-insp-tag-input]");
    if (input) {
      input.focus();
      input.setSelectionRange(savedTagDraft.length, savedTagDraft.length);
    }
  }
}

// ------------------------------------------------------------------ controls & filter popover

function setPopOpen(next) {
  popOpen = Boolean(next);
  if (!dom) return;
  dom.popEl.hidden = !popOpen;
  dom.fltBtn.setAttribute("aria-expanded", popOpen ? "true" : "false");
  if (popOpen) {
    dom.popEl.style.top = `${dom.tuneEl.offsetTop + dom.tuneEl.offsetHeight + 6}px`;
  }
  updateControls();
}

function updateControls() {
  if (!dom) return;
  const arette = isAretteMode();

  if (document.activeElement !== dom.searchInput) {
    dom.searchInput.value = customQuery;
  }
  dom.clearSearchBtn.hidden = !dom.searchInput.value;

  // Segmented look switch
  dom.lookSeg.classList.toggle("is-off", !arette);
  dom.lookSeg.querySelectorAll("[data-insp-look-btn]").forEach((btn) => {
    btn.classList.toggle("is-on", btn.dataset.inspLookBtn === lookMode);
    btn.disabled = !arette;
  });

  // Colour strip disabled state
  const pal = dom.seedEl.querySelector(".mn-insp-pal");
  if (pal) pal.classList.toggle("is-off", !arette);

  // Filter popover contents
  dom.kindsEl.classList.toggle("is-off", !arette);
  dom.kindsEl.innerHTML = KIND_CHOICES.map(
    (k) =>
      `<button type="button" class="mn-insp-chip${
        k.key === activeKind ? " is-on" : ""
      }" data-insp-kind="${k.key}"${arette ? "" : " disabled"}>${escapeHtml(k.label)}</button>`
  ).join("");

  dom.variSeg.classList.toggle("is-off", !arette);
  dom.variSeg.querySelectorAll("[data-insp-vari-btn]").forEach((btn) => {
    btn.classList.toggle("is-on", btn.dataset.inspVariBtn === activeVaried);
    btn.disabled = !arette;
  });

  dom.avoidWrap.classList.toggle("is-off", !arette);
  dom.avoidInput.disabled = !arette;
  if (document.activeElement !== dom.avoidInput) {
    dom.avoidInput.value = activeAvoid;
  }

  dom.popEl.querySelectorAll("[data-insp-pop-arette-h]").forEach((h) => {
    h.classList.toggle("is-off", !arette);
  });

  dom.whereEl.innerHTML = WHERE_CHOICES.map(
    (w) =>
      `<button type="button" class="mn-insp-chip${
        w.key === activeSource ? " is-on" : ""
      }" data-insp-where="${w.key}">${escapeHtml(w.label)}</button>`
  ).join("");

  // Active filter chips (each removes only its own filter)
  const chips = [];
  if (arette && activeColour) {
    chips.push(
      `<button type="button" class="mn-insp-chip" data-insp-rm="colour"><i style="background:${escapeHtml(
        activeColour
      )}"></i>Colour ${icon("close", 10)}</button>`
    );
  }
  if (arette && activeKind) {
    const label = KIND_CHOICES.find((k) => k.key === activeKind)?.label || activeKind;
    chips.push(
      `<button type="button" class="mn-insp-chip" data-insp-rm="kind">${escapeHtml(label)} ${icon("close", 10)}</button>`
    );
  }
  if (arette && activeVaried) {
    chips.push(
      `<button type="button" class="mn-insp-chip" data-insp-rm="varied">More varied ${icon("close", 10)}</button>`
    );
  }
  if (arette && activeAvoid.trim()) {
    chips.push(
      `<button type="button" class="mn-insp-chip" data-insp-rm="avoid">Avoid: ${escapeHtml(
        activeAvoid.trim()
      )} ${icon("close", 10)}</button>`
    );
  }
  if (activeSource !== "arette") {
    chips.push(
      `<button type="button" class="mn-insp-chip" data-insp-rm="source">${escapeHtml(
        whereLabel(activeSource)
      )} ${icon("close", 10)}</button>`
    );
  }
  dom.actEl.innerHTML = chips.join("");
  dom.actEl.hidden = !chips.length;

  const hasFilterActive =
    (arette && (Boolean(activeKind) || Boolean(activeVaried) || Boolean(activeAvoid.trim()))) ||
    activeSource !== "arette";
  dom.fltBtn.classList.toggle("is-on", popOpen || hasFilterActive);
}

// ------------------------------------------------------------------ search & incremental masonry

function buildSearchRequest({ append = false } = {}) {
  const pivot = currentPivot();
  const cards = selectedVisualCards();
  const arenaPasted = isArenaUrl(customQuery);
  const effectiveSource = arenaPasted ? "arena" : activeSource;
  const arette = effectiveSource === "arette";

  const req = {
    source: effectiveSource,
    limit: arette ? 24 : 20,
  };
  if (customQuery.trim()) {
    req.query = customQuery.trim();
  }
  if (arette) {
    if (lookMode === "subject") req.look = 0;
    else if (lookMode === "style") req.look = 0.5;
    if (activeVaried === "1") req.variety = 1;
    if (activeKind) req.kind = activeKind;
    if (activeColour) req.colours = [activeColour];
    if (activeAvoid.trim()) req.avoid = activeAvoid.trim();
    if (append || hiddenRawIds.size) {
      const excl = [];
      if (append) {
        for (const id of shownRawIds) excl.push(id);
      }
      for (const id of hiddenRawIds) {
        if (!excl.includes(id)) excl.push(id);
      }
      if (excl.length) req.exclude = excl.slice(0, 1500);
    }
  }

  if (pivot) {
    if (pivot.source === "arette" && pivot.id) {
      req.seedAretteId = rawAretteId(pivot.id);
    }
    if (pivot.arenaBlockId) req.arenaBlockId = pivot.arenaBlockId;
    if (pivot.arenaChannelSlug) req.arenaChannelSlug = pivot.arenaChannelSlug;
    if (pivot.localPath) {
      req.seedPath = pivot.localPath;
    } else if (pivot.thumbUrl || pivot.imageUrl) {
      req.seedUrl = pivot.thumbUrl || pivot.imageUrl;
    }
    if (pivot.aspect) req.aspect = pivot.aspect;
    if (Array.isArray(pivot.tags) && pivot.tags.length) req.tags = pivot.tags;
  } else if (cards.length === 1) {
    const card = cards[0];
    req.seedBoardId = state.board?.id || null;
    req.seedCardId = card.id;
    const src = cardImageSrc(card);
    if (src && !src.startsWith("http")) req.seedPath = src;
    if (card.arenaBlockId) req.arenaBlockId = card.arenaBlockId;
    if (card.arenaChannelSlug) req.arenaChannelSlug = card.arenaChannelSlug;
    if (card.aspect) req.aspect = card.aspect;
    if (Array.isArray(card.tags) && card.tags.length) req.tags = card.tags;
  } else if (cards.length > 1) {
    req.seedBoardId = state.board?.id || null;
    req.seedCardIds = cards.map((card) => card.id);
  } else if (wholeBoardVibe && state.board?.id) {
    req.seedBoardId = state.board.id;
  }

  return req;
}

function clearSlowSearchTimer() {
  if (slowSearchTimer) {
    clearTimeout(slowSearchTimer);
    slowSearchTimer = null;
  }
  if (dom?.progressEl) dom.progressEl.hidden = true;
}

function clearFeedView() {
  if (!dom) return;
  clearSlowSearchTimer();
  dom.cols[0].replaceChildren();
  dom.cols[1].replaceChildren();
  colHeights = [0, 0];
  feedMap.clear();
  shownIds.clear();
  shownRawIds.clear();
  pickedIds.clear();
  hoveredTile = null;
  hasMore = false;
  dom.msgEl.hidden = true;
  dom.scrollEl.scrollTop = 0;
  updateSelectionBar();
}

function showSkeletons() {
  dom.cols[0].replaceChildren();
  dom.cols[1].replaceChildren();
  colHeights = [0, 0];
  for (const ratio of SKELETON_ASPECTS) {
    const el = document.createElement("div");
    el.className = "mn-insp-tile mn-insp-skel";
    el.style.aspectRatio = String(ratio);
    const k = colHeights[0] <= colHeights[1] ? 0 : 1;
    dom.cols[k].append(el);
    colHeights[k] += 1 / ratio + 0.04;
  }
}

function clearSkeletons() {
  dom.colsEl.querySelectorAll(".mn-insp-skel").forEach((el) => el.remove());
  colHeights = dom.cols.map((col) =>
    [...col.children].reduce((sum, tile) => sum + 1 / (parseFloat(tile.style.aspectRatio) || 1) + 0.04, 0)
  );
}

function createTileElement(item) {
  const rawAspect =
    Number(item.aspect) || (item.width && item.height ? item.width / item.height : 1);
  const ratio = Math.max(0.5, Math.min(2.2, Number.isFinite(rawAspect) && rawAspect > 0 ? rawAspect : 1));

  const el = document.createElement("div");
  el.className = "mn-insp-tile";
  el.dataset.inspTile = item.id;
  el.tabIndex = 0;
  el.style.aspectRatio = String(ratio);
  if (item.accentColor) el.style.background = item.accentColor;

  const img = document.createElement("img");
  img.alt = "";
  img.decoding = "async";
  img.draggable = false;
  img.src = tileImageSrc(item);
  const markLoaded = () => img.classList.add("is-ok");
  img.addEventListener("load", markLoaded, { once: true });
  img.addEventListener(
    "error",
    () => {
      el.remove();
      maybeLoadMore();
    },
    { once: true }
  );
  if (img.complete && img.naturalWidth > 0) markLoaded();

  const capText = tileCaptionText(item);
  el.append(img);
  el.insertAdjacentHTML(
    "beforeend",
    `<button type="button" class="mn-insp-ov mn-insp-tb mn-insp-pick" data-insp-pick title="Select" aria-label="Select">${icon("check", 13)}</button>` +
      `<button type="button" class="mn-insp-ov mn-insp-tb mn-insp-add" data-insp-add title="Add to board" aria-label="Add to board">${icon("plus", 14)}</button>` +
      (capText ? `<span class="mn-insp-ov mn-insp-cap">${escapeHtml(capText)}</span>` : "") +
      `<button type="button" class="mn-insp-ov mn-insp-tb mn-insp-less" data-insp-less title="Hide this one" aria-label="Hide this one">${icon("minus", 14)}</button>`
  );
  return { el, ratio };
}

function appendTiles(items) {
  let addedCount = 0;
  const pivotId = currentPivot()?.id || null;
  for (const item of items) {
    if (!item || !item.id) continue;
    if (pivotId && item.id === pivotId) continue;
    if (shownIds.has(item.id)) continue;
    const rawId = item.source === "arette" ? rawAretteId(item.id) : item.id;
    if (hiddenRawIds.has(rawId)) continue;

    shownIds.add(item.id);
    shownRawIds.add(rawId);
    feedMap.set(item.id, item);

    const { el, ratio } = createTileElement(item);
    const k = colHeights[0] <= colHeights[1] ? 0 : 1;
    dom.cols[k].append(el);
    colHeights[k] += 1 / ratio + 0.04;
    addedCount += 1;
  }
  return addedCount;
}

function showFeedMessage(html) {
  dom.msgEl.innerHTML = html;
  dom.msgEl.hidden = false;
}

function formatAretteError(rawError) {
  const msg = String(rawError || "").trim();
  const lower = msg.toLowerCase();
  if (lower.includes("api key") || lower.includes("401") || lower.includes("unauthorized") || lower.includes("bearer")) {
    return "Arette key missing or rejected.";
  }
  if (lower.includes("too many") || lower.includes("429") || lower.includes("rate limit")) {
    return msg || "Too many requests — try again in a moment.";
  }
  if (lower.includes("cannot reach") || lower.includes("not running")) {
    return msg;
  }
  return msg || "Arette did not answer.";
}

async function runSearch({ reset = false, append = false } = {}) {
  if (!dom) return;
  const pivot = currentPivot();
  const cards = selectedVisualCards();
  const single = cards.length === 1 ? cards[0] : null;
  if (!pivot && single && !seedAnalysis) {
    void analyzeSelectedCard(single);
  }
  if (!hasSearchSignal()) {
    if (reset) clearFeedView();
    return;
  }
  if (append && (loading || loadingMore || !hasMore || !isAretteMode())) {
    return;
  }

  const req = buildSearchRequest({ append });
  const requestKey = JSON.stringify(req);
  if (!append && loading && requestKey === inFlightKey) {
    return;
  }

  const token = ++searchToken;
  inFlightKey = requestKey;
  if (append) {
    loadingMore = true;
  } else {
    loading = true;
    loadingMore = false;
    hasMore = false;
    clearFeedView();
    showSkeletons();
    const hasVisualSeed = Boolean(
      req.seedPath || req.seedCardId || req.seedCardIds?.length || req.seedUrl || req.seedAretteId
    );
    const label =
      req.source === "arette"
        ? hasVisualSeed
          ? "Measuring image on Arette…"
          : "Searching Arette…"
        : "Searching references…";
    slowSearchTimer = setTimeout(() => {
      if (token === searchToken && loading && dom?.progressEl) {
        dom.progressTextEl.textContent = label;
        dom.progressEl.hidden = false;
      }
    }, 900);
  }

  try {
    const result = await bridge.searchReferences(req);
    if (token !== searchToken) return;

    if (!append) {
      clearSlowSearchTimer();
      clearSkeletons();
    }
    const items = Array.isArray(result?.items) ? result.items : [];
    const added = appendTiles(items);

    if (result?.seedAnalysis) {
      seedAnalysis = result.seedAnalysis;
      updateSeed();
    }

    if (req.source === "arette") {
      hasMore = added > 0 && items.length >= 6 && shownRawIds.size + hiddenRawIds.size < 1500;
    } else {
      hasMore = false;
    }

    if (!shownIds.size) {
      const warn = Array.isArray(result?.warnings) && result.warnings.length ? result.warnings[0] : "";
      if (req.source === "local") {
        showFeedMessage(
          `<div>No matching pictures in your folders yet.</div>` +
            `<div class="mn-insp-msg-actions"><button type="button" class="mn-insp-chip" data-insp-open-settings>Settings</button></div>`
        );
      } else if (warn) {
        showFeedMessage(`<div>${escapeHtml(warn)}</div>`);
      } else {
        showFeedMessage(`<div>No pictures found for this filter.</div>`);
      }
    } else {
      dom.msgEl.hidden = true;
    }
  } catch (error) {
    if (token !== searchToken) return;
    if (!append) {
      clearSlowSearchTimer();
      clearSkeletons();
      const raw = String(error?.message || error || "");
      if (req.source === "arette") {
        const line = formatAretteError(raw);
        showFeedMessage(
          `<div>${escapeHtml(line)}</div>` +
            `<div class="mn-insp-msg-actions">` +
            `<button type="button" class="mn-insp-chip" data-insp-open-settings>Settings</button>` +
            `<button type="button" class="mn-insp-chip" data-insp-use-other>Use other sites</button>` +
            `</div>`
        );
      } else {
        showFeedMessage(`<div>${escapeHtml(raw || "Search failed.")}</div>`);
      }
    } else {
      hasMore = false;
    }
  } finally {
    if (token === searchToken) {
      clearSlowSearchTimer();
      loading = false;
      loadingMore = false;
      inFlightKey = "";
      if (hasMore && open) {
        requestAnimationFrame(maybeLoadMore);
      }
    }
  }
}

function maybeLoadMore() {
  if (!open || !dom || loading || loadingMore || !hasMore || !isAretteMode()) return;
  const s = dom.scrollEl;
  if (s.scrollHeight - s.scrollTop - s.clientHeight < 500) {
    void runSearch({ append: true });
  }
}

// ------------------------------------------------------------------ tile mutations (no redraw)

function updateSelectionBar() {
  if (!dom) return;
  const count = pickedIds.size;
  dom.barEl.hidden = !count;
  if (!count) return;
  dom.barEl.innerHTML = `
    <span>${count} selected</span>
    <button type="button" class="mn-insp-ib" data-insp-clear-pick title="Clear selection" aria-label="Clear selection">${icon("close", 14)}</button>
    <button type="button" class="mn-insp-pb" data-insp-add-picked>Add to board</button>
  `;
}

function clearPicked() {
  pickedIds.clear();
  dom.colsEl.querySelectorAll(".mn-insp-tile.is-selected").forEach((el) => el.classList.remove("is-selected"));
  updateSelectionBar();
}

function toggleTilePicked(tileEl, itemId) {
  if (pickedIds.has(itemId)) {
    pickedIds.delete(itemId);
    tileEl.classList.remove("is-selected");
  } else {
    pickedIds.add(itemId);
    tileEl.classList.add("is-selected");
  }
  updateSelectionBar();
}

function flashTileAdded(tileEl) {
  const btn = tileEl?.querySelector("[data-insp-add]");
  if (!btn) return;
  btn.innerHTML = icon("check", 14);
  btn.classList.add("is-added");
  clearTimeout(btn._tickTimer);
  btn._tickTimer = setTimeout(() => {
    btn.innerHTML = icon("plus", 14);
    btn.classList.remove("is-added");
  }, 1500);
}

function hideTile(tileEl, itemId) {
  const item = feedMap.get(itemId);
  const rawId = item?.source === "arette" ? rawAretteId(itemId) : itemId;
  hiddenRawIds.add(rawId);
  if (pickedIds.delete(itemId)) updateSelectionBar();
  if (bigPreviewId === itemId) closeBigPreview();
  if (hoveredTile === tileEl) hoveredTile = null;

  tileEl.classList.add("is-gone");
  setTimeout(() => {
    const col = tileEl.parentNode;
    if (!col) return;
    const siblings = [...col.children];
    const idx = siblings.indexOf(tileEl);
    const below = idx >= 0 ? siblings.slice(idx + 1) : [];
    const shift = tileEl.offsetHeight + 6;
    tileEl.remove();
    colHeights = dom.cols.map((c) =>
      [...c.children].reduce((sum, t) => sum + 1 / (parseFloat(t.style.aspectRatio) || 1) + 0.04, 0)
    );
    for (const next of below) {
      next.animate?.([{ transform: `translateY(${shift}px)` }, { transform: "none" }], {
        duration: 180,
        easing: "ease-out",
      });
    }
    maybeLoadMore();
  }, 160);
}

// ------------------------------------------------------------------ Spacebar big preview

function openBigPreview(item) {
  if (!dom || !item) return;
  const token = ++bigPreviewToken;
  bigPreviewId = item.id;
  dom.bigImg.src = tileImageSrc(item);
  dom.bigEl.hidden = false;

  if (item.source === "arette") {
    const cached = fullPreviewCache.get(item.id);
    if (cached) {
      dom.bigImg.src = cached;
      return;
    }
    bridge
      .fetchAretteFullImage(item.id)
      .then((dataUrl) => {
        if (!dataUrl) return;
        if (fullPreviewCache.size >= 12) {
          const oldest = fullPreviewCache.keys().next().value;
          fullPreviewCache.delete(oldest);
        }
        fullPreviewCache.set(item.id, dataUrl);
        if (token === bigPreviewToken && !dom.bigEl.hidden) {
          dom.bigImg.src = dataUrl;
        }
      })
      .catch(() => {
        /* keep the thumbnail if full-size fetch fails */
      });
  } else if (item.localPath) {
    const full = resolvePreviewMediaSrc(item.localPath);
    if (full) dom.bigImg.src = full;
  } else if (item.imageUrl && item.imageUrl !== item.thumbUrl) {
    const loader = new Image();
    loader.onload = () => {
      if (token === bigPreviewToken && !dom.bigEl.hidden) {
        dom.bigImg.src = item.imageUrl;
      }
    };
    loader.src = item.imageUrl;
  }
}

function closeBigPreview() {
  if (!dom) return;
  bigPreviewToken += 1;
  bigPreviewId = null;
  dom.bigEl.hidden = true;
}

// ------------------------------------------------------------------ board placement & tags

function findNonOverlappingSpot(w, h, placedRects, anchorRect) {
  const pad = 20;
  const existing = (state.board?.cards || []).filter((c) => c.type !== "section");
  const collides = (x, y) => {
    for (const other of existing) {
      if (
        x < other.x + other.w + pad &&
        x + w + pad > other.x &&
        y < other.y + other.h + pad &&
        y + h + pad > other.y
      ) {
        return true;
      }
    }
    for (const other of placedRects) {
      if (
        x < other.x + other.w + pad &&
        x + w + pad > other.x &&
        y < other.y + other.h + pad &&
        y + h + pad > other.y
      ) {
        return true;
      }
    }
    return false;
  };

  if (anchorRect) {
    const baseX = Math.round(anchorRect.x);
    const baseY = Math.round(anchorRect.y);
    if (!collides(baseX, baseY)) return { x: baseX, y: baseY };
    for (let ring = 1; ring <= 10; ring += 1) {
      const candidates = [
        [baseX + ring * (w + pad), baseY],
        [baseX, baseY + ring * (h + pad)],
        [baseX + ring * (w + pad), baseY + ring * (h + pad)],
        [baseX, baseY - ring * (h + pad)],
      ];
      for (const [cx, cy] of candidates) {
        if (!collides(cx, cy)) return { x: Math.round(cx), y: Math.round(cy) };
      }
    }
  }

  const fallback = freeSpot(w, h);
  if (!collides(fallback.x, fallback.y)) return fallback;
  for (let i = 1; i <= 12; i += 1) {
    const cx = Math.round(fallback.x + i * (w + pad));
    if (!collides(cx, fallback.y)) return { x: cx, y: Math.round(fallback.y) };
  }
  return fallback;
}

function defaultPlacementAnchor() {
  const cards = selectedVisualCards();
  if (cards.length) {
    const maxRight = Math.max(...cards.map((c) => c.x + c.w));
    const minTop = Math.min(...cards.map((c) => c.y));
    return { x: maxRight + 24, y: minTop };
  }
  return null;
}

async function importSingleReference(item) {
  const fromArette = item.source === "arette";
  const sourceType = fromArette ? "arette" : item.localPath ? "path" : "url";
  const source = fromArette ? item.id : item.localPath || item.imageUrl || item.thumbUrl;
  if (!source) throw new Error("Missing image source");
  const imported = await bridge.importReferenceImage(
    sourceType,
    source,
    item.title ? item.title.slice(0, 40) : null
  );
  return { item, imported, fallbackSource: source };
}

async function addItemsToBoard(items, { dropWorldPoint = null, tileElements = [] } = {}) {
  if (!state.board || !items.length) return;
  toast(items.length === 1 ? "Adding image to board..." : `Adding ${items.length} images to board...`);

  const results = await Promise.allSettled(items.map((item) => importSingleReference(item)));
  const succeeded = results
    .map((res, idx) => (res.status === "fulfilled" ? { ...res.value, tile: tileElements[idx] || null } : null))
    .filter(Boolean);

  if (!succeeded.length) {
    const firstErr = results.find((r) => r.status === "rejected")?.reason;
    toast(String(firstErr?.message || firstErr || "Could not import image"));
    return;
  }

  checkpoint();
  let z = maxZ(state.board);
  const placedRects = [];
  let anchor = dropWorldPoint
    ? { x: dropWorldPoint.x - 140, y: dropWorldPoint.y - 120 }
    : defaultPlacementAnchor();

  for (const { item, imported, fallbackSource, tile } of succeeded) {
    const analysis = imported?.analysis;
    const width = 280;
    const aspect = analysis?.aspect || item.aspect || 1.25;
    const height = Math.max(70, Math.round(width / aspect) + (item.title ? 24 : 0));
    const pos =
      dropWorldPoint && succeeded.length === 1
        ? { x: Math.round(dropWorldPoint.x - width / 2), y: Math.round(dropWorldPoint.y - height / 2) }
        : findNonOverlappingSpot(width, height, placedRects, anchor);

    const extra = {
      src: imported?.path || fallbackSource,
      aspect,
      w: width,
      h: height,
      caption: item.title || "",
    };
    if (analysis?.palette?.length) extra.palette = analysis.palette;
    if (analysis?.moodTags?.length) extra.moodTags = analysis.moodTags;
    if (Array.isArray(item.tags) && item.tags.length) extra.tags = [...item.tags.slice(0, 6)];
    if (item.sourceUrl) extra.sourceUrl = item.sourceUrl;
    if (item.arenaBlockId) extra.arenaBlockId = item.arenaBlockId;
    if (item.arenaChannelSlug) extra.arenaChannelSlug = item.arenaChannelSlug;

    const card = createCard("image", pos.x, pos.y, extra);
    card.w = width;
    card.h = height;
    card.z = ++z;
    state.board.cards.push(card);
    placedRects.push({ x: pos.x, y: pos.y, w: width, h: height });
    anchor = { x: pos.x + width + 20, y: pos.y };

    if (tile) flashTileAdded(tile);
  }

  markDirty("board");
  toast(succeeded.length === 1 ? "Added to board" : `Added ${succeeded.length} images to board`);
}

function dropPaletteAsColorCards(palette) {
  if (!state.board || !Array.isArray(palette) || !palette.length) return;
  const anchor = selectedVisualCard();
  const cardW = 160;
  const cardH = 148;
  const gap = 14;
  const start = anchor
    ? { x: Math.round(anchor.x), y: Math.round(anchor.y + anchor.h + 22) }
    : freeSpot(cardW * Math.min(3, palette.length), cardH);

  checkpoint();
  let z = maxZ(state.board);
  const created = [];
  palette.slice(0, 5).forEach((hex, index) => {
    const color = createCard("color", start.x + index * (cardW + gap), start.y, {
      color: hex,
      name: colorNameForHex(hex),
      customHeight: cardH,
    });
    color.w = cardW;
    color.h = cardH;
    color.z = ++z;
    state.board.cards.push(color);
    created.push(color.id);
  });
  setSelection(created);
  markDirty("board");
  toast(`Added ${created.length} color cards`);
}

function addTagToSelectedCard(raw) {
  const cards = selectedVisualCards();
  if (!cards.length) return;
  const tag = String(raw || "").trim().slice(0, 40);
  if (!tag) return;
  checkpoint();
  let changed = false;
  for (const card of cards) {
    const existing = Array.isArray(card.tags) ? [...card.tags] : [];
    if (existing.some((entry) => entry.toLowerCase() === tag.toLowerCase())) continue;
    card.tags = [...existing, tag];
    changed = true;
  }
  if (!changed) return;
  markDirty("save");
  updateSeed();
  if (!isAretteMode()) void runSearch({ reset: true });
}

function removeTagFromSelectedCard(tag) {
  const cards = selectedVisualCards();
  if (!cards.length) return;
  checkpoint();
  for (const card of cards) {
    if (!Array.isArray(card.tags)) continue;
    card.tags = card.tags.filter((entry) => entry !== tag);
  }
  markDirty("save");
  updateSeed();
  if (!isAretteMode()) void runSearch({ reset: true });
}

// ------------------------------------------------------------------ events & drag-to-board

async function onPanelClick(event) {
  const target = event.target;

  // Tile interactions (add, hide, select, or pivot)
  const tileEl = target.closest(".mn-insp-tile");
  if (tileEl && !tileEl.classList.contains("mn-insp-skel")) {
    const itemId = tileEl.dataset.inspTile;
    const item = feedMap.get(itemId);
    if (!item) return;

    if (target.closest("[data-insp-add]")) {
      event.stopPropagation();
      void addItemsToBoard([item], { tileElements: [tileEl] });
      return;
    }
    if (target.closest("[data-insp-less]")) {
      event.stopPropagation();
      hideTile(tileEl, itemId);
      return;
    }
    if (target.closest("[data-insp-pick]") || event.ctrlKey || event.shiftKey || pickedIds.size > 0) {
      event.stopPropagation();
      toggleTilePicked(tileEl, itemId);
      return;
    }

    // Follow result into "More like this"
    pivotStack.push({ item, prevColour: activeColour });
    activeColour = "";
    hiddenRawIds.clear();
    seedAnalysis = null;
    updateSeed();
    updateControls();
    void runSearch({ reset: true });
    return;
  }

  // Header actions
  if (target.closest("[data-insp-close]")) {
    closeInspiration({ dismissed: true });
    return;
  }
  if (target.closest("[data-insp-settings]") || target.closest("[data-insp-open-settings]")) {
    setSettingsOpen(!settingsOpen || Boolean(target.closest("[data-insp-open-settings]")));
    return;
  }

  // Top seed & pivot actions
  if (target.closest("[data-insp-back]")) {
    const popped = pivotStack.pop();
    activeColour = popped?.prevColour || "";
    hiddenRawIds.clear();
    seedAnalysis = null;
    updateSeed();
    updateControls();
    void runSearch({ reset: true });
    return;
  }
  const addPivotBtn = target.closest("[data-insp-add-pivot]");
  if (addPivotBtn) {
    const pivot = currentPivot();
    if (pivot) {
      addPivotBtn.innerHTML = icon("check", 14);
      setTimeout(() => {
        if (addPivotBtn.isConnected) addPivotBtn.innerHTML = icon("plus", 14);
      }, 1500);
      void addItemsToBoard([pivot]);
    }
    return;
  }
  if (target.closest("[data-insp-details]")) {
    detailsOpen = !detailsOpen;
    updateSeed();
    return;
  }
  if (target.closest("[data-insp-whole-board]")) {
    wholeBoardVibe = true;
    pivotStack = [];
    activeColour = "";
    hiddenRawIds.clear();
    seedAnalysis = null;
    updateSeed();
    updateControls();
    void runSearch({ reset: true });
    return;
  }
  if (target.closest("[data-insp-clear-board-vibe]")) {
    wholeBoardVibe = false;
    activeColour = "";
    seedAnalysis = null;
    updateSeed();
    updateControls();
    if (!customQuery.trim() && activeSource !== "local") clearFeedView();
    else void runSearch({ reset: true });
    return;
  }
  const starterBtn = target.closest("[data-insp-starter]");
  if (starterBtn) {
    customQuery = starterBtn.dataset.inspStarter || "";
    dom.searchInput.value = customQuery;
    updateControls();
    void runSearch({ reset: true });
    return;
  }
  const colourBtn = target.closest("[data-insp-colour]");
  if (colourBtn) {
    if (!isAretteMode()) return;
    const hex = colourBtn.dataset.inspColour || "";
    activeColour = activeColour.toLowerCase() === hex.toLowerCase() ? "" : hex;
    updateSeed();
    updateControls();
    void runSearch({ reset: true });
    return;
  }
  if (target.closest("[data-insp-clear-search]")) {
    const hadQuery = Boolean(customQuery);
    customQuery = "";
    dom.searchInput.value = "";
    updateControls();
    if (hadQuery) {
      if (hasSearchSignal()) void runSearch({ reset: true });
      else clearFeedView();
    }
    return;
  }

  // Segmented Look switch
  const lookBtn = target.closest("[data-insp-look-btn]");
  if (lookBtn) {
    if (!isAretteMode()) return;
    const next = lookBtn.dataset.inspLookBtn || "balanced";
    if (next !== lookMode) {
      lookMode = next;
      updateControls();
      void runSearch({ reset: true });
    }
    return;
  }

  // Filter popover toggle & choices
  if (target.closest("[data-insp-flt]")) {
    setPopOpen(!popOpen);
    return;
  }
  const kindBtn = target.closest("[data-insp-kind]");
  if (kindBtn) {
    if (!isAretteMode()) return;
    const next = kindBtn.dataset.inspKind ?? "";
    if (next !== activeKind) {
      activeKind = next;
      updateControls();
      void runSearch({ reset: true });
    }
    return;
  }
  const variBtn = target.closest("[data-insp-vari-btn]");
  if (variBtn) {
    if (!isAretteMode()) return;
    const next = variBtn.dataset.inspVariBtn ?? "";
    if (next !== activeVaried) {
      activeVaried = next;
      updateControls();
      void runSearch({ reset: true });
    }
    return;
  }
  const whereBtn = target.closest("[data-insp-where]");
  if (whereBtn) {
    const next = whereBtn.dataset.inspWhere || "arette";
    if (next !== activeSource) {
      storeSource(next);
      updateSeed();
      updateControls();
      void runSearch({ reset: true });
    }
    return;
  }
  if (target.closest("[data-insp-use-other]")) {
    storeSource("similar");
    updateSeed();
    updateControls();
    void runSearch({ reset: true });
    return;
  }

  // Active filter chip removals (each removes only its own filter)
  const rmBtn = target.closest("[data-insp-rm]");
  if (rmBtn) {
    const which = rmBtn.dataset.inspRm;
    if (which === "colour") activeColour = "";
    else if (which === "kind") activeKind = "";
    else if (which === "varied") activeVaried = "";
    else if (which === "avoid") {
      activeAvoid = "";
      dom.avoidInput.value = "";
    } else if (which === "source") {
      storeSource("arette");
    }
    updateSeed();
    updateControls();
    void runSearch({ reset: true });
    return;
  }

  // Selection bottom bar
  if (target.closest("[data-insp-clear-pick]")) {
    clearPicked();
    return;
  }
  if (target.closest("[data-insp-add-picked]")) {
    const ids = [...pickedIds];
    const items = [];
    const tileEls = [];
    for (const id of ids) {
      const item = feedMap.get(id);
      if (!item) continue;
      items.push(item);
      tileEls.push(dom.colsEl.querySelector(`[data-insp-tile="${CSS.escape(id)}"]`));
    }
    clearPicked();
    if (items.length) void addItemsToBoard(items, { tileElements: tileEls });
    return;
  }

  // Details panel actions
  const openUrlBtn = target.closest("[data-insp-open-url]");
  if (openUrlBtn) {
    const url = openUrlBtn.dataset.inspOpenUrl;
    if (url) void openLinkUrl(url);
    return;
  }
  const copyHexBtn = target.closest("[data-insp-copy-hex]");
  if (copyHexBtn) {
    const hex = copyHexBtn.dataset.inspCopyHex;
    if (hex) {
      navigator.clipboard?.writeText(hex).catch(() => {});
      toast(`Copied ${hex}`);
    }
    return;
  }
  if (target.closest("[data-insp-drop-palette]")) {
    dropPaletteAsColorCards(currentSeedPalette());
    return;
  }
  const addTagBtn = target.closest("[data-insp-add-tag]");
  if (addTagBtn) {
    addTagToSelectedCard(addTagBtn.dataset.inspAddTag);
    return;
  }
  const removeTagBtn = target.closest("[data-insp-remove-tag]");
  if (removeTagBtn) {
    removeTagFromSelectedCard(removeTagBtn.dataset.inspRemoveTag);
    return;
  }

  // Settings actions
  if (target.closest("[data-insp-save-arette]")) {
    const urlVal = (dom.settingsEl.querySelector("[data-insp-arette-url]")?.value || "").trim();
    const tokVal = (dom.settingsEl.querySelector("[data-insp-arette-token]")?.value || "").trim();
    const helperVal = (dom.settingsEl.querySelector("[data-insp-arette-helper]")?.value || "").trim();
    try {
      aretteConfig = await bridge.setAretteConfig(urlVal, tokVal ? tokVal : null, helperVal);
      toast("Arette settings saved");
      await refreshSettingsData();
      if (activeSource === "arette" && hasSearchSignal()) void runSearch({ reset: true });
    } catch (error) {
      toast(String(error?.message || error || "Could not save Arette settings"));
    }
    return;
  }
  if (target.closest("[data-insp-clear-arette-token]")) {
    try {
      aretteConfig = await bridge.setAretteConfig(aretteConfig.url || "", "", aretteConfig.helperUrl || "");
      toast("Arette API key cleared");
      await refreshSettingsData();
    } catch {
      /* ignore */
    }
    return;
  }
  if (target.closest("[data-insp-pick-folder]")) {
    try {
      const picked = await bridge.pickReferenceFolder();
      if (picked) {
        refFolders = await bridge.addReferenceFolder(picked);
        toast("Added reference folder");
        updateSettingsPanel();
        if (activeSource === "local" || activeSource === "similar") void runSearch({ reset: true });
      }
    } catch (error) {
      toast(String(error?.message || error || "Could not add folder"));
    }
    return;
  }
  const removeFolderBtn = target.closest("[data-insp-remove-folder]");
  if (removeFolderBtn) {
    try {
      refFolders = await bridge.removeReferenceFolder(removeFolderBtn.dataset.inspRemoveFolder);
      updateSettingsPanel();
    } catch {
      /* ignore */
    }
    return;
  }
  if (target.closest("[data-insp-save-pexels]")) {
    const key = (dom.settingsEl.querySelector("[data-insp-pexels-key]")?.value || "").trim();
    if (!key) return;
    try {
      pexelsKeyConfigured = await bridge.setPexelsKey(key);
      toast("Pexels API key saved");
      updateSettingsPanel();
      if (activeSource === "similar") void runSearch({ reset: true });
    } catch (error) {
      toast(String(error?.message || error || "Could not save Pexels key"));
    }
    return;
  }
  if (target.closest("[data-insp-clear-pexels]")) {
    try {
      pexelsKeyConfigured = await bridge.setPexelsKey("");
      toast("Pexels API key cleared");
      updateSettingsPanel();
    } catch {
      /* ignore */
    }
    return;
  }
  if (target.closest("[data-insp-save-token]")) {
    const token = (dom.settingsEl.querySelector("[data-insp-arena-token]")?.value || "").trim();
    if (!token) return;
    try {
      arenaTokenConfigured = await bridge.setArenaToken(token);
      toast("Are.na v3 token saved");
      updateSettingsPanel();
    } catch (error) {
      toast(String(error?.message || error || "Could not save token"));
    }
    return;
  }
  if (target.closest("[data-insp-clear-token]")) {
    try {
      arenaTokenConfigured = await bridge.setArenaToken("");
      toast("Are.na token cleared");
      updateSettingsPanel();
    } catch {
      /* ignore */
    }
  }
}

function onPanelChange(event) {
  if (event.target.matches("[data-insp-auto-open]")) {
    storeAutoOpen(event.target.checked);
  }
}

function onPanelKeyDown(event) {
  if (event.key === "Enter" && event.target === dom.searchInput) {
    event.preventDefault();
    customQuery = dom.searchInput.value.trim();
    updateSeed();
    updateControls();
    if (hasSearchSignal()) void runSearch({ reset: true });
    else clearFeedView();
    return;
  }
  if (event.key === "Enter" && event.target === dom.avoidInput) {
    event.preventDefault();
    activeAvoid = dom.avoidInput.value.trim();
    updateControls();
    void runSearch({ reset: true });
    return;
  }
  if (event.key === "Enter" && event.target.matches("[data-insp-tag-input]")) {
    event.preventDefault();
    const val = event.target.value.trim();
    event.target.value = "";
    if (val) addTagToSelectedCard(val);
    return;
  }
  if (event.key === "Enter" && event.target.classList?.contains("mn-insp-tile")) {
    event.preventDefault();
    event.target.click();
  }
}

function isTypingTarget(el) {
  if (!el || !(el instanceof Element)) return false;
  if (el.matches("input, textarea, select")) return true;
  if (el.isContentEditable) return true;
  return Boolean(el.closest('[contenteditable="true"]'));
}

function onGlobalKeyDown(event) {
  if (!open || !dom) return;

  if (event.key === "Escape") {
    if (!dom.bigEl.hidden) {
      event.preventDefault();
      event.stopPropagation();
      closeBigPreview();
      return;
    }
    if (popOpen) {
      event.preventDefault();
      event.stopPropagation();
      setPopOpen(false);
      return;
    }
    if (settingsOpen) {
      event.preventDefault();
      event.stopPropagation();
      setSettingsOpen(false);
      return;
    }
    if (pickedIds.size) {
      event.preventDefault();
      event.stopPropagation();
      clearPicked();
      return;
    }
    if (panelEl.contains(document.activeElement)) {
      event.preventDefault();
      event.stopPropagation();
      closeInspiration({ dismissed: true });
    }
    return;
  }

  if (isTypingTarget(event.target)) return;

  if (event.key === " ") {
    if (!dom.bigEl.hidden) {
      event.preventDefault();
      event.stopPropagation();
      if (!event.repeat) closeBigPreview();
      return;
    }
    const focusedTile = document.activeElement?.closest?.(".mn-insp-tile");
    const targetTile = focusedTile || hoveredTile;
    if (!targetTile || targetTile.classList.contains("mn-insp-skel")) return;
    if (event.target instanceof Element && event.target.closest(".mn-insp-tile button")) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.repeat) return;
    const item = feedMap.get(targetTile.dataset.inspTile);
    if (item) openBigPreview(item);
  }
}

function onPanelPointerDown(event) {
  if (event.button !== 0) return;
  if (event.target.closest("button, input, a")) return;
  const tile = event.target.closest(".mn-insp-tile");
  if (!tile || tile.classList.contains("mn-insp-skel")) return;
  const item = feedMap.get(tile.dataset.inspTile);
  if (!item) return;
  dragState = {
    item,
    tileEl: tile,
    startX: event.clientX,
    startY: event.clientY,
    active: false,
    ghost: null,
  };
}

function onWindowPointerMove(event) {
  if (!dragState) return;
  const dist = Math.hypot(event.clientX - dragState.startX, event.clientY - dragState.startY);
  if (!dragState.active) {
    if (dist < 8) return;
    dragState.active = true;
    const ghost = document.createElement("div");
    ghost.className = "mn-insp-drag-ghost";
    const img = document.createElement("img");
    img.src = tileImageSrc(dragState.item);
    img.alt = "";
    ghost.append(img);
    document.body.append(ghost);
    dragState.ghost = ghost;
  }
  if (dragState.ghost) {
    dragState.ghost.style.left = `${event.clientX + 14}px`;
    dragState.ghost.style.top = `${event.clientY + 14}px`;
  }
}

function onWindowPointerUp(event) {
  if (!dragState) return;
  const current = dragState;
  dragState = null;
  current.ghost?.remove();
  if (!current.active) return;

  const suppressClick = (clickEvent) => {
    clickEvent.preventDefault();
    clickEvent.stopPropagation();
  };
  window.addEventListener("click", suppressClick, { capture: true, once: true });
  setTimeout(() => window.removeEventListener("click", suppressClick, true), 50);

  const overPanel = panelEl && panelEl.contains(event.target);
  const viewport = document.getElementById("viewport");
  if (!overPanel && viewport && viewport.contains(event.target)) {
    const world = worldPointFromEvent(event);
    void addItemsToBoard([current.item], { dropWorldPoint: world, tileElements: [current.tileEl] });
  }
}

function cancelTileDrag() {
  if (!dragState) return;
  dragState.ghost?.remove();
  dragState = null;
}
