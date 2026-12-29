// Pinterest-inspired right-side Inspiration Plaque & Visual Reference Drawer.
// Shows the selected board image with extracted mood palette, editable style tags (shared with MCP),
// and a scrollable "More like this" masonry feed across local reference folders, Are.na v3
// curated channels & block-connection graphs, Art Institute of Chicago color-matched art, and Openverse.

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
const SOURCES = [
  { key: "similar", label: "More like this" },
  { key: "arette", label: "Arette" },
  { key: "arena", label: "Are.na" },
  { key: "museum", label: "Art" },
  { key: "openverse", label: "Photos" },
  { key: "local", label: "Local" },
];
const STARTER_VIBES = [
  "dark fantasy architecture",
  "brutalist concrete fog",
  "moody cinema lighting",
  "editorial poster layout",
  "botanical watercolor",
  "character costume silhouette",
];

let panelEl = null;
let triggerBtn = null;
let open = false;
let userDismissed = false;
let autoOpen = readAutoOpen();
let activeSource = readStoredSource();
let customQuery = "";
let aretteAvoid = "";
let aretteLook = null;
let aretteVariety = null;
let aretteEstimated = 0;
let loadingMore = false;
let hasMoreArette = false;
let settingsOpen = false;
let loading = false;
let inFlightKey = "";
let searchToken = 0;
let analysisToken = 0;
let lastBoardId = null;
let lastSeedSignature = "";
let wholeBoardVibe = false;
let seedAnalysis = null;
let feedItems = [];
let feedEffectiveQuery = "";
let feedSourcesUsed = [];
let feedWarnings = [];
let pivotStack = [];
let refFolders = [];
let arenaTokenConfigured = false;
let pexelsKeyConfigured = false;
let aretteConfig = { url: "http://127.0.0.1:8790", helperUrl: "", tokenConfigured: false };
let aretteStatusText = "";
let dragState = null;
let recentlyAdded = new Set();

function readStoredSource() {
  try {
    const raw = localStorage.getItem(SOURCE_KEY);
    if (raw && SOURCES.some((entry) => entry.key === raw)) return raw;
  } catch {
    /* ignore */
  }
  return "similar";
}

function storeSource(value) {
  activeSource = SOURCES.some((entry) => entry.key === value) ? value : "similar";
  try {
    localStorage.setItem(SOURCE_KEY, activeSource);
  } catch {
    /* ignore */
  }
}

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

function escapeHtml(value) {
  return String(value ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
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

function boardHasVisualCards() {
  if (!state.board) return false;
  return (state.board.cards || []).some(
    (card) => (card.type === "image" && card.src) || (card.type === "link" && card.headerImage)
  );
}

function cardImageSrc(card) {
  if (!card) return "";
  return card.type === "image" ? card.src || "" : card.headerImage || "";
}

function currentPivot() {
  return pivotStack.length ? pivotStack[pivotStack.length - 1] : null;
}

function syncButtonState() {
  if (triggerBtn) {
    triggerBtn.classList.toggle("is-active", open);
    triggerBtn.setAttribute("aria-pressed", open ? "true" : "false");
  }
}

export function isInspirationOpen() {
  return open;
}

export function openInspiration({ cardId = null, focusSearch = false } = {}) {
  if (!panelEl) return;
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
      void refreshForCurrentContext({ force: true });
    }
  } else {
    void refreshForCurrentContext({ force: !feedItems.length && !loading });
  }
  renderPanel();
  if (focusSearch) {
    requestAnimationFrame(() => panelEl?.querySelector("[data-insp-search]")?.focus());
  }
}

export function closeInspiration({ dismissed = true } = {}) {
  if (!panelEl) return;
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

  panelEl.addEventListener("click", onPanelClick);
  panelEl.addEventListener("change", onPanelChange);
  panelEl.addEventListener("keydown", onPanelKeyDown);
  panelEl.addEventListener("pointerdown", onPanelPointerDown);
  panelEl.addEventListener("error", onPanelImageError, true);
  window.addEventListener("pointermove", onWindowPointerMove);
  window.addEventListener("pointerup", onWindowPointerUp);
  window.addEventListener("pointercancel", cancelTileDrag);
  window.addEventListener("mn:open-inspiration", (event) => {
    openInspiration({ cardId: event.detail?.cardId || null });
  });

  subscribe((kind) => {
    if (kind === "board") {
      if (state.board?.id !== lastBoardId) {
        lastBoardId = state.board?.id || null;
        lastSeedSignature = "";
        wholeBoardVibe = false;
        pivotStack = [];
        seedAnalysis = null;
      }
      if (open) {
        void refreshForCurrentContext({ force: false });
        renderPanel();
      }
    } else if (kind === "selection") {
      onSelectionChanged();
    }
  });

  void refreshSettingsData();
}

async function refreshSettingsData() {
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
      aretteStatusText = "Online · API key required";
    } else {
      const count = Number(st?.images);
      aretteStatusText = Number.isFinite(count)
        ? `Connected · ${count.toLocaleString()} images`
        : "Connected";
    }
  } catch {
    aretteStatusText = "Offline / unreachable";
  }
  if (open && settingsOpen) renderPanel();
}

function onSelectionChanged() {
  const cards = selectedVisualCards();
  if (cards.length) {
    const signature = cards.map((card) => card.id).sort().join(",");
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
      customQuery = "";
      seedAnalysis = null;
      void refreshForCurrentContext({ force: true });
      renderPanel();
    }
  } else if (open) {
    lastSeedSignature = "";
    if (!pivotStack.length && !wholeBoardVibe) {
      seedAnalysis = null;
      renderPanel();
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
    if (open) renderPanel();
    return analysis;
  } catch {
    return null;
  }
}

function buildSearchRequest({ append = false } = {}) {
  const pivot = currentPivot();
  const cards = selectedVisualCards();
  const req = {
    source: activeSource,
    limit: activeSource === "arette" ? 24 : 18,
  };
  if (customQuery.trim()) {
    req.query = customQuery.trim();
  }
  if (activeSource === "arette") {
    if (aretteAvoid.trim()) req.avoid = aretteAvoid.trim();
    if (typeof aretteLook === "number" && Number.isFinite(aretteLook)) {
      req.look = aretteLook;
    }
    if (typeof aretteVariety === "number" && Number.isFinite(aretteVariety)) {
      req.variety = aretteVariety;
    }
    if (append && feedItems.length) {
      req.exclude = feedItems
        .filter((item) => item.source === "arette" && item.id)
        .map((item) => item.id.replace(/^arette:/, ""));
    }
  }
  if (pivot) {
    if (pivot.source === "arette" && pivot.id) {
      req.seedAretteId = pivot.id.replace(/^arette:/, "");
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

async function refreshForCurrentContext({ force = false, append = false } = {}) {
  const pivot = currentPivot();
  const cards = selectedVisualCards();
  const single = cards.length === 1 ? cards[0] : null;
  if (!pivot && single && !seedAnalysis) {
    void analyzeSelectedCard(single);
  }
  if (
    !force &&
    !append &&
    !pivot &&
    !cards.length &&
    !wholeBoardVibe &&
    !customQuery.trim() &&
    activeSource !== "local"
  ) {
    return;
  }
  if (append && (loading || loadingMore || activeSource !== "arette")) {
    return;
  }

  const req = buildSearchRequest({ append });

  // Avoid sending duplicate identical requests while a slow search is already in flight.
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
    aretteEstimated = 0;
    hasMoreArette = false;
  }
  renderPanel();
  try {
    const result = await bridge.searchReferences(req);
    if (token !== searchToken) return;
    const incoming = Array.isArray(result?.items) ? result.items : [];
    if (append) {
      const seen = new Set(feedItems.map((i) => i.id));
      const added = incoming.filter((i) => i?.id && !seen.has(i.id));
      feedItems = [...feedItems, ...added];
      hasMoreArette = added.length >= 4;
    } else {
      feedItems = incoming;
      hasMoreArette = activeSource === "arette" && incoming.length >= 8;
    }
    feedEffectiveQuery = result?.effectiveQuery || "";
    feedSourcesUsed = Array.isArray(result?.sourcesUsed) ? result.sourcesUsed : [];
    feedWarnings = Array.isArray(result?.warnings) ? result.warnings : [];
    aretteEstimated = Number(result?.aretteEstimated) || 0;
    if (result?.seedAnalysis) {
      seedAnalysis = result.seedAnalysis;
    }
  } catch (error) {
    if (token !== searchToken) return;
    if (!append) feedItems = [];
    hasMoreArette = false;
    feedWarnings = [String(error?.message || error || "Reference search failed")];
    if (append) toast(feedWarnings[0]);
  } finally {
    if (token === searchToken) {
      loading = false;
      loadingMore = false;
      inFlightKey = "";
      renderPanel();
    }
  }
}

function spotNextToSelected(w, h) {
  const cards = selectedVisualCards();
  if (cards.length && state.board) {
    const pad = 20;
    const maxRight = Math.max(...cards.map((c) => c.x + c.w));
    const minTop = Math.min(...cards.map((c) => c.y));
    const baseX = maxRight + 24;
    const baseY = minTop;
    const overlaps = (x, y) =>
      state.board.cards.some(
        (other) =>
          other.type !== "section" &&
          x < other.x + other.w + pad &&
          x + w + pad > other.x &&
          y < other.y + other.h + pad &&
          y + h + pad > other.y
      );
    if (!overlaps(baseX, baseY)) return { x: Math.round(baseX), y: Math.round(baseY) };
    for (let step = 1; step <= 6; step += 1) {
      for (const [dx, dy] of [
        [step, 0],
        [0, step],
        [step, step],
        [0, -step],
      ]) {
        const cx = baseX + dx * (w + 20);
        const cy = baseY + dy * (h + 20);
        if (!overlaps(cx, cy)) return { x: Math.round(cx), y: Math.round(cy) };
      }
    }
  }
  return freeSpot(w, h);
}

async function addReferenceToBoard(item, dropWorldPoint = null) {
  if (!state.board || !item) return;
  const fromArette = item.source === "arette";
  const sourceType = fromArette ? "arette" : item.localPath ? "path" : "url";
  const source = fromArette ? item.id : item.localPath || item.imageUrl || item.thumbUrl;
  if (!source) return;

  toast("Adding image to board...");
  try {
    const imported = await bridge.importReferenceImage(
      sourceType,
      source,
      item.title ? item.title.slice(0, 40) : null
    );
    const analysis = imported?.analysis;
    const width = 280;
    const aspect = analysis?.aspect || item.aspect || 1.25;
    const height = Math.max(70, Math.round(width / aspect) + 24);
    const pos = dropWorldPoint
      ? { x: Math.round(dropWorldPoint.x - width / 2), y: Math.round(dropWorldPoint.y - height / 2) }
      : spotNextToSelected(width, height);

    const extra = {
      src: imported?.path || source,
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

    checkpoint();
    const card = createCard("image", pos.x, pos.y, extra);
    card.w = width;
    card.h = height;
    card.z = maxZ(state.board) + 1;
    state.board.cards.push(card);
    markDirty("board");

    recentlyAdded.add(item.id);
    renderPanel();
    setTimeout(() => {
      recentlyAdded.delete(item.id);
      if (open) renderPanel();
    }, 1800);
    toast("Added reference to board");
  } catch (error) {
    toast(String(error?.message || error || "Could not import image"));
  }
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
  void refreshForCurrentContext({ force: true });
  renderPanel();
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
  void refreshForCurrentContext({ force: true });
  renderPanel();
}

function tileImageSrc(item) {
  if (!item) return "";
  if (item.localPath || item.source === "local") {
    return resolvePreviewMediaSrc(item.thumbUrl || item.localPath || item.imageUrl);
  }
  return item.thumbUrl || item.imageUrl || "";
}

function sourceLabel(source) {
  switch (source) {
    case "arette":
      return "Arette";
    case "wallhaven":
      return "Wallhaven";
    case "pexels":
      return "Pexels";
    case "arena":
      return "Are.na";
    case "museum":
    case "artic":
      return "Art";
    case "openverse":
      return "Photo";
    case "local":
      return "Local";
    default:
      return source || "";
  }
}

// ------------------------------------------------------------------ rendering

function renderPlaqueHtml() {
  const pivot = currentPivot();
  const cards = selectedVisualCards();
  const card = cards.length === 1 ? cards[0] : null;

  if (pivot) {
    const imgSrc = tileImageSrc(pivot);
    const metaBits = [
      sourceLabel(pivot.source),
      pivot.arenaChannelTitle || pivot.creator || "",
      pivot.width && pivot.height ? `${pivot.width}×${pivot.height}` : "",
    ].filter(Boolean);
    const tags = Array.isArray(pivot.tags) ? pivot.tags.slice(0, 5) : [];
    const palette = seedAnalysis?.palette?.length ? seedAnalysis.palette : [];
    const added = recentlyAdded.has(pivot.id);
    return `<section class="mn-insp-plaque is-pivot">
      <div class="mn-insp-plaque-bar">
        <button type="button" class="mn-insp-link-btn" data-insp-back>
          ${icon("back", 13)}<span>${pivotStack.length > 1 ? "Previous" : card ? "Back to card" : "Back"}</span>
        </button>
        ${
          pivot.sourceUrl
            ? `<button type="button" class="mn-insp-link-btn" data-insp-open-url="${escapeHtml(
                pivot.sourceUrl
              )}" title="Open original source">${icon("externalLink", 12)}<span>Source</span></button>`
            : ""
        }
      </div>
      <div class="mn-insp-hero">
        <img src="${escapeHtml(imgSrc)}" alt="" draggable="false" />
      </div>
      <div class="mn-insp-plaque-body">
        <div class="mn-insp-plaque-title">${escapeHtml(pivot.title || "Reference")}</div>
        ${metaBits.length ? `<div class="mn-insp-plaque-meta">${escapeHtml(metaBits.join(" · "))}</div>` : ""}
        ${
          palette.length
            ? `<div class="mn-insp-palette-row">
                <div class="mn-insp-swatches">
                  ${palette
                    .map(
                      (hex) =>
                        `<button type="button" class="mn-insp-swatch" style="background:${escapeHtml(
                          hex
                        )}" data-insp-copy-hex="${escapeHtml(hex)}" title="Copy ${escapeHtml(hex)}"></button>`
                    )
                    .join("")}
                </div>
                <button type="button" class="mn-insp-mini-btn" data-insp-drop-palette title="Add palette as Color cards">
                  ${icon("plus", 11)}<span>Palette</span>
                </button>
              </div>`
            : ""
        }
        ${
          tags.length
            ? `<div class="mn-insp-tags">${tags
                .map(
                  (tag) =>
                    `<button type="button" class="mn-insp-tag is-clickable" data-insp-query="${escapeHtml(
                      tag
                    )}">${escapeHtml(tag)}</button>`
                )
                .join("")}</div>`
            : ""
        }
        <div class="mn-insp-plaque-actions">
          <button type="button" class="mn-btn mn-btn-primary mn-insp-add-main" data-insp-add-pivot>
            ${icon(added ? "check" : "plus", 13)}<span>${added ? "Added" : "Add to board"}</span>
          </button>
        </div>
      </div>
    </section>`;
  }

  if (card) {
    const imgSrc = resolvePreviewMediaSrc(cardImageSrc(card));
    const palette = seedAnalysis?.palette?.length
      ? seedAnalysis.palette
      : Array.isArray(card.palette)
        ? card.palette
        : [];
    const userTags = Array.isArray(card.tags) ? card.tags : [];
    const suggestedMood = (seedAnalysis?.moodTags || [])
      .filter((t) => !["landscape", "portrait", "square"].includes(t))
      .filter((t) => !userTags.some((u) => u.toLowerCase() === t.toLowerCase()))
      .slice(0, 4);
    const dims =
      seedAnalysis?.width && seedAnalysis?.height
        ? `${seedAnalysis.width}×${seedAnalysis.height}`
        : `${Math.round(card.w)}×${Math.round(card.h)}`;

    return `<section class="mn-insp-plaque">
      <div class="mn-insp-hero">
        <img src="${escapeHtml(imgSrc)}" alt="" draggable="false" />
        <span class="mn-insp-hero-badge">Selected</span>
      </div>
      <div class="mn-insp-plaque-body">
        <div class="mn-insp-plaque-top">
          <div class="mn-insp-plaque-title">${escapeHtml(card.caption || card.title || "Selected image")}</div>
          <span class="mn-insp-plaque-dims">${escapeHtml(dims)}</span>
        </div>
        ${
          card.sourceUrl
            ? `<button type="button" class="mn-insp-link-btn" data-insp-open-url="${escapeHtml(
                card.sourceUrl
              )}">${icon("externalLink", 11)}<span>Open source</span></button>`
            : ""
        }
        ${
          palette.length
            ? `<div class="mn-insp-palette-row">
                <div class="mn-insp-swatches">
                  ${palette
                    .map(
                      (hex) =>
                        `<button type="button" class="mn-insp-swatch" style="background:${escapeHtml(
                          hex
                        )}" data-insp-copy-hex="${escapeHtml(hex)}" title="Copy ${escapeHtml(hex)}"></button>`
                    )
                    .join("")}
                </div>
                <button type="button" class="mn-insp-mini-btn" data-insp-drop-palette title="Add palette as Color cards">
                  ${icon("plus", 11)}<span>Palette</span>
                </button>
              </div>`
            : ""
        }
        <div class="mn-insp-tags">
          ${userTags
            .map(
              (tag) =>
                `<span class="mn-insp-tag">${escapeHtml(
                  tag
                )}<button type="button" class="mn-insp-tag-x" data-insp-remove-tag="${escapeHtml(
                  tag
                )}" title="Remove tag" aria-label="Remove tag">${icon("close", 10)}</button></span>`
            )
            .join("")}
          ${suggestedMood
            .map(
              (mood) =>
                `<button type="button" class="mn-insp-tag is-suggested" data-insp-add-tag="${escapeHtml(
                  mood
                )}" title="Add mood tag to refine More like this">+ ${escapeHtml(mood)}</button>`
            )
            .join("")}
        </div>
        <div class="mn-insp-tag-form">
          <span class="mn-insp-tag-icon">${icon("tag", 12)}</span>
          <input type="text" class="mn-insp-tag-input" data-insp-tag-input placeholder="Add style tag (shared with MCP)..." />
        </div>
      </div>
    </section>`;
  }

  if (cards.length > 1) {
    const palette = seedAnalysis?.palette?.length ? seedAnalysis.palette : [];
    const tagSet = new Set();
    for (const c of cards) {
      for (const t of c.tags || []) tagSet.add(t);
    }
    const sharedTags = [...tagSet].slice(0, 8);
    const suggestedMood = (seedAnalysis?.moodTags || [])
      .filter((t) => !["landscape", "portrait", "square"].includes(t))
      .filter((t) => !sharedTags.some((u) => u.toLowerCase() === t.toLowerCase()))
      .slice(0, 4);
    const thumbs = cards.slice(0, 4);
    return `<section class="mn-insp-plaque is-multi">
      <div class="mn-insp-collage count-${thumbs.length}">
        ${thumbs
          .map(
            (item) =>
              `<div class="mn-insp-collage-cell"><img src="${escapeHtml(
                resolvePreviewMediaSrc(cardImageSrc(item))
              )}" alt="" draggable="false" /></div>`
          )
          .join("")}
        <span class="mn-insp-hero-badge">${cards.length} images blended</span>
      </div>
      <div class="mn-insp-plaque-body">
        <div class="mn-insp-plaque-top">
          <div class="mn-insp-plaque-title">Multi-image vibe</div>
          <span class="mn-insp-plaque-dims">${cards.length} selected</span>
        </div>
        ${
          palette.length
            ? `<div class="mn-insp-palette-row">
                <div class="mn-insp-swatches">
                  ${palette
                    .map(
                      (hex) =>
                        `<button type="button" class="mn-insp-swatch" style="background:${escapeHtml(
                          hex
                        )}" data-insp-copy-hex="${escapeHtml(hex)}" title="Copy ${escapeHtml(hex)}"></button>`
                    )
                    .join("")}
                </div>
                <button type="button" class="mn-insp-mini-btn" data-insp-drop-palette title="Add blended palette as Color cards">
                  ${icon("plus", 11)}<span>Palette</span>
                </button>
              </div>`
            : ""
        }
        <div class="mn-insp-tags">
          ${sharedTags
            .map(
              (tag) =>
                `<span class="mn-insp-tag">${escapeHtml(
                  tag
                )}<button type="button" class="mn-insp-tag-x" data-insp-remove-tag="${escapeHtml(
                  tag
                )}" title="Remove tag from selected images" aria-label="Remove tag">${icon("close", 10)}</button></span>`
            )
            .join("")}
          ${suggestedMood
            .map(
              (mood) =>
                `<button type="button" class="mn-insp-tag is-suggested" data-insp-add-tag="${escapeHtml(
                  mood
                )}" title="Add mood tag to all selected images">+ ${escapeHtml(mood)}</button>`
            )
            .join("")}
        </div>
        <div class="mn-insp-tag-form">
          <span class="mn-insp-tag-icon">${icon("tag", 12)}</span>
          <input type="text" class="mn-insp-tag-input" data-insp-tag-input placeholder="Tag all ${cards.length} images..." />
        </div>
      </div>
    </section>`;
  }

  return `<section class="mn-insp-empty-plaque">
    <p class="mn-insp-hint">Select one or several images on your board to blend their palette and find visually similar references, or explore a vibe below.</p>
    ${
      boardHasVisualCards()
        ? `<button type="button" class="mn-btn mn-btn-primary mn-insp-board-vibe" data-insp-whole-board>
            ${icon("sparkle", 13)}<span>${wholeBoardVibe ? "Refreshing whole-board vibe" : "Match this whole board's vibe"}</span>
          </button>`
        : ""
    }
    <div class="mn-insp-starters">
      ${STARTER_VIBES.map(
        (vibe) =>
          `<button type="button" class="mn-insp-tag is-clickable" data-insp-query="${escapeHtml(
            vibe
          )}">${escapeHtml(vibe)}</button>`
      ).join("")}
    </div>
  </section>`;
}

function renderSettingsHtml() {
  if (!settingsOpen) return "";
  return `<section class="mn-insp-settings">
    <label class="mn-insp-check-row">
      <input type="checkbox" class="mn-check" data-insp-auto-open ${autoOpen ? "checked" : ""} />
      <span>Auto-open plaque when selecting an image</span>
    </label>
    <div class="mn-insp-settings-block">
      <div class="mn-insp-settings-head">
        <span>Arette visual index</span>
        <span class="mn-insp-muted">${escapeHtml(aretteStatusText || "Checking...")}</span>
      </div>
      <div class="mn-insp-muted">Local or remote HTTPS Arette server (default http://127.0.0.1:8790).</div>
      <div class="mn-insp-token-row">
        <input type="text" class="ky-input" data-insp-arette-url value="${escapeHtml(
          aretteConfig.url || "http://127.0.0.1:8790"
        )}" placeholder="https://your-arette-server or http://127.0.0.1:8790" />
      </div>
      <div class="mn-insp-token-row">
        <input type="password" class="ky-input" data-insp-arette-token placeholder="${
          aretteConfig.tokenConfigured
            ? "API key saved (enter new to replace)"
            : "Bearer API key (required for HTTPS server)"
        }" />
        <button type="button" class="mn-insp-mini-btn" data-insp-save-arette>Save</button>
        ${
          aretteConfig.tokenConfigured
            ? `<button type="button" class="mn-insp-mini-btn" data-insp-clear-arette-token>Clear</button>`
            : ""
        }
      </div>
      <div class="mn-insp-token-row">
        <input type="text" class="ky-input" data-insp-arette-helper value="${escapeHtml(
          aretteConfig.helperUrl || ""
        )}" placeholder="Optional local GPU helper (http://127.0.0.1:8791)" title="Optional local --measure-only helper for exact SigLIP 2 moods on a remote server" />
      </div>
    </div>
    <div class="mn-insp-settings-block">
      <div class="mn-insp-settings-head">
        <span>Local reference folders</span>
        <button type="button" class="mn-insp-mini-btn" data-insp-pick-folder>${icon("folder", 12)}<span>Add folder</span></button>
      </div>
      ${
        refFolders.length
          ? `<ul class="mn-insp-folder-list">${refFolders
              .map(
                (folder) =>
                  `<li><span title="${escapeHtml(folder)}">${escapeHtml(
                    folder
                  )}</span><button type="button" class="mn-icon-btn" data-insp-remove-folder="${escapeHtml(
                    folder
                  )}" title="Remove folder">${icon("close", 12)}</button></li>`
              )
              .join("")}</ul>`
          : `<div class="mn-insp-muted">No folders added yet. Add a PureRef or Pinterest dump folder for instant offline visual matching.</div>`
      }
    </div>
    <div class="mn-insp-settings-block">
      <div class="mn-insp-settings-head">
        <span>Pexels API key (optional)</span>
        <span class="mn-insp-muted">${pexelsKeyConfigured ? "Configured" : "Optional"}</span>
      </div>
      <div class="mn-insp-muted">Free key from pexels.com/api unlocks exact-color editorial photography.</div>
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
        <span>Are.na v3 token (optional)</span>
        <span class="mn-insp-muted">${arenaTokenConfigured ? "Configured" : "Public mode"}</span>
      </div>
      <div class="mn-insp-token-row">
        <input type="password" class="ky-input" data-insp-arena-token placeholder="${
          arenaTokenConfigured ? "Token saved (enter new to replace)" : "Personal access token for v3 search"
        }" />
        <button type="button" class="mn-insp-mini-btn" data-insp-save-token>Save</button>
        ${
          arenaTokenConfigured
            ? `<button type="button" class="mn-insp-mini-btn" data-insp-clear-token>Clear</button>`
            : ""
        }
      </div>
    </div>
  </section>`;
}

function renderAretteControlsHtml() {
  if (activeSource !== "arette") return "";
  const lookSlider = typeof aretteLook === "number" ? aretteLook : 0.25;
  const lookLabel =
    typeof aretteLook === "number" ? `${Math.round(aretteLook * 100)}%` : "Auto";
  const varSlider = typeof aretteVariety === "number" ? aretteVariety : 0.15;
  const varLabel =
    typeof aretteVariety === "number" ? `${Math.round(aretteVariety * 100)}%` : "Auto";
  return `<div class="mn-insp-arette-bar">
    <div class="mn-insp-arette-look">
      <span class="mn-insp-arette-lbl" title="0 = subject match, 100% = light, colour and texture">Look</span>
      <input type="range" min="0" max="1" step="0.05" value="${lookSlider}" class="mn-insp-range" data-insp-arette-look />
      <span class="mn-insp-arette-val">${escapeHtml(lookLabel)}</span>
      ${
        typeof aretteLook === "number"
          ? `<button type="button" class="mn-insp-link-btn" data-insp-arette-look-reset title="Reset look to auto">Auto</button>`
          : ""
      }
    </div>
    <div class="mn-insp-arette-look">
      <span class="mn-insp-arette-lbl" title="0 = closest matches, 100% = most varied results">Variety</span>
      <input type="range" min="0" max="1" step="0.05" value="${varSlider}" class="mn-insp-range" data-insp-arette-variety />
      <span class="mn-insp-arette-val">${escapeHtml(varLabel)}</span>
      ${
        typeof aretteVariety === "number"
          ? `<button type="button" class="mn-insp-link-btn" data-insp-arette-variety-reset title="Reset variety to auto">Auto</button>`
          : ""
      }
    </div>
    <div class="mn-insp-arette-avoid">
      <input type="text" class="mn-insp-avoid-input" data-insp-arette-avoid value="${escapeHtml(
        aretteAvoid
      )}" placeholder="Avoid (e.g. text, people, neon)..." />
      ${
        aretteAvoid
          ? `<button type="button" class="mn-insp-clear" data-insp-clear-avoid title="Clear avoid">${icon(
              "close",
              11
            )}</button>`
          : ""
      }
    </div>
    ${
      aretteEstimated > 0
        ? `<div class="mn-insp-arette-est">
            <span>Mood estimated for ${aretteEstimated} image${aretteEstimated > 1 ? "s" : ""}</span>
            <button type="button" class="mn-insp-link-btn" data-insp-arette-refresh>Refresh</button>
          </div>`
        : ""
    }
  </div>`;
}

function renderMasonryHtml() {
  if (loading) {
    const msg =
      activeSource === "arette"
        ? "Searching Arette... (first search measures new board images)"
        : "Finding visually related references...";
    return `<div class="mn-insp-status">${escapeHtml(msg)}</div>`;
  }
  if (!feedItems.length) {
    const warn = feedWarnings.length
      ? `<div class="mn-insp-warn">${escapeHtml(feedWarnings[0])}</div>`
      : "";
    const hint =
      activeSource === "arette"
        ? "Select image(s) on your board or enter a mood query. Configure your Arette server URL & API key in Settings (folder icon)."
        : activeSource === "local"
          ? "Add a local reference folder above or add more images across your boards to see offline visual matches."
          : "Type a mood/style query, paste an Are.na channel URL, or select an image card on your board.";
    return `<div class="mn-insp-status">${escapeHtml(hint)}${warn}</div>`;
  }

  // Distribute items cleanly across 2 balanced masonry columns by aspect ratio.
  const left = [];
  const right = [];
  let leftH = 0;
  let rightH = 0;
  for (const item of feedItems) {
    const ratio = Number(item.aspect) > 0.2 ? Number(item.aspect) : 1.0;
    const estH = 1 / ratio;
    if (leftH <= rightH) {
      left.push(item);
      leftH += estH;
    } else {
      right.push(item);
      rightH += estH;
    }
  }

  const tileHtml = (item) => {
    const src = tileImageSrc(item);
    const added = recentlyAdded.has(item.id);
    const simPct =
      typeof item.similarity === "number" && item.similarity > 0
        ? `${Math.round(item.similarity * 100)}%`
        : "";
    const sub = item.arenaChannelTitle || item.creator || "";
    return `<article class="mn-insp-tile" data-insp-tile="${escapeHtml(item.id)}">
      <div class="mn-insp-tile-media"${
        item.accentColor ? ` style="background:${escapeHtml(item.accentColor)}"` : ""
      }>
        <img src="${escapeHtml(src)}" alt="" loading="lazy" decoding="async" draggable="false" />
        <span class="mn-insp-tile-badge">${escapeHtml(sourceLabel(item.source))}${
      simPct ? ` · ${simPct}` : ""
    }</span>
        <button type="button" class="mn-insp-tile-add${added ? " is-added" : ""}" data-insp-add-tile="${escapeHtml(
      item.id
    )}" title="Add to board" aria-label="Add to board">${icon(added ? "check" : "plus", 13)}</button>
      </div>
      <div class="mn-insp-tile-caption">
        <span class="mn-insp-tile-title">${escapeHtml(item.title || "Reference")}</span>
        ${sub ? `<span class="mn-insp-tile-sub">${escapeHtml(sub)}</span>` : ""}
      </div>
    </article>`;
  };

  const loadMoreHtml =
    activeSource === "arette" && hasMoreArette
      ? `<button type="button" class="mn-btn mn-insp-load-more" data-insp-load-more ${
          loadingMore ? "disabled" : ""
        }>${loadingMore ? "Loading more..." : "Load more"}</button>`
      : "";

  return `<div class="mn-insp-masonry">
    <div class="mn-insp-col">${left.map(tileHtml).join("")}</div>
    <div class="mn-insp-col">${right.map(tileHtml).join("")}</div>
  </div>${loadMoreHtml}`;
}

function renderPanel() {
  if (!panelEl || !open) return;
  const activeEl = document.activeElement;
  const keepSearch = activeEl?.matches?.("[data-insp-search]");
  const keepAvoid = activeEl?.matches?.("[data-insp-arette-avoid]");
  const searchVal = keepSearch ? activeEl.value : customQuery;
  const searchSel = keepSearch ? activeEl.selectionStart : null;
  const avoidSel = keepAvoid ? activeEl.selectionStart : null;

  panelEl.innerHTML = `
    <header class="mn-insp-head">
      <div class="mn-insp-head-title">
        ${icon("sparkle", 14)}
        <span>Inspiration</span>
      </div>
      <div class="mn-insp-head-actions">
        <button type="button" class="mn-icon-btn${settingsOpen ? " is-active" : ""}" data-insp-settings title="Reference folders &amp; sources" aria-label="Reference settings">${icon(
          "folder",
          14
        )}</button>
        <button type="button" class="mn-icon-btn" data-insp-close title="Close Inspiration panel" aria-label="Close Inspiration panel">${icon(
          "close",
          14
        )}</button>
      </div>
    </header>
    <div class="mn-insp-scroll">
      ${renderSettingsHtml()}
      ${renderPlaqueHtml()}
      <section class="mn-insp-discover">
        <div class="mn-insp-search-row">
          <span class="mn-insp-search-icon">${icon("search", 13)}</span>
          <input type="text" class="mn-insp-search-input" data-insp-search value="${escapeHtml(
            searchVal
          )}" placeholder="${escapeHtml(
            feedEffectiveQuery
              ? `Similar: ${feedEffectiveQuery}`
              : "Search style, mood, or Are.na URL..."
          )}" />
          ${
            searchVal
              ? `<button type="button" class="mn-insp-clear" data-insp-clear-search title="Clear">${icon(
                  "close",
                  11
                )}</button>`
              : ""
          }
        </div>
        <div class="mn-insp-tabs" role="tablist">
          ${SOURCES.map(
            (src) =>
              `<button type="button" class="mn-insp-tab${
                activeSource === src.key ? " is-active" : ""
              }" data-insp-source="${src.key}" role="tab">${src.label}</button>`
          ).join("")}
        </div>
        ${renderAretteControlsHtml()}
        <div class="mn-insp-feed-head">
          <span>${
            currentPivot()
              ? "More like this"
              : selectedVisualCards().length > 1
                ? "More like these"
                : selectedVisualCard()
                  ? "More like this"
                  : wholeBoardVibe
                    ? "Board vibe"
                    : "Explore"
          }</span>
          ${
            feedSourcesUsed.length
              ? `<span class="mn-insp-sources-used">${escapeHtml(
                  feedSourcesUsed.map(sourceLabel).join(" · ")
                )}</span>`
              : ""
          }
        </div>
        ${renderMasonryHtml()}
      </section>
    </div>
  `;

  if (keepSearch) {
    const input = panelEl.querySelector("[data-insp-search]");
    if (input) {
      input.focus();
      if (typeof searchSel === "number") input.setSelectionRange(searchSel, searchSel);
    }
  } else if (keepAvoid) {
    const input = panelEl.querySelector("[data-insp-arette-avoid]");
    if (input) {
      input.focus();
      if (typeof avoidSel === "number") input.setSelectionRange(avoidSel, avoidSel);
    }
  }
}

// ------------------------------------------------------------------ events & drag-to-board

function itemById(id) {
  return feedItems.find((item) => item.id === id) || null;
}

async function onPanelClick(event) {
  const target = event.target;
  if (target.closest("[data-insp-close]")) {
    closeInspiration({ dismissed: true });
    return;
  }
  if (target.closest("[data-insp-settings]")) {
    settingsOpen = !settingsOpen;
    if (settingsOpen) await refreshSettingsData();
    renderPanel();
    return;
  }
  if (target.closest("[data-insp-back]")) {
    pivotStack.pop();
    customQuery = "";
    seedAnalysis = null;
    void refreshForCurrentContext({ force: true });
    renderPanel();
    return;
  }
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
  if (target.closest("[data-insp-whole-board]")) {
    wholeBoardVibe = true;
    pivotStack = [];
    customQuery = "";
    seedAnalysis = null;
    void refreshForCurrentContext({ force: true });
    renderPanel();
    return;
  }
  if (target.closest("[data-insp-drop-palette]")) {
    const cards = selectedVisualCards();
    const palette = seedAnalysis?.palette?.length ? seedAnalysis.palette : cards[0]?.palette || [];
    dropPaletteAsColorCards(palette);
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
  const queryChip = target.closest("[data-insp-query]");
  if (queryChip) {
    customQuery = queryChip.dataset.inspQuery || "";
    void refreshForCurrentContext({ force: true });
    renderPanel();
    return;
  }
  if (target.closest("[data-insp-clear-search]")) {
    customQuery = "";
    void refreshForCurrentContext({ force: true });
    renderPanel();
    return;
  }
  const sourceTab = target.closest("[data-insp-source]");
  if (sourceTab) {
    const next = sourceTab.dataset.inspSource || "similar";
    if (next !== activeSource || !loading) {
      storeSource(next);
      void refreshForCurrentContext({ force: true });
      renderPanel();
    }
    return;
  }
  if (target.closest("[data-insp-arette-look-reset]")) {
    aretteLook = null;
    void refreshForCurrentContext({ force: true });
    renderPanel();
    return;
  }
  if (target.closest("[data-insp-arette-variety-reset]")) {
    aretteVariety = null;
    void refreshForCurrentContext({ force: true });
    renderPanel();
    return;
  }
  if (target.closest("[data-insp-arette-refresh]")) {
    void refreshForCurrentContext({ force: true });
    return;
  }
  if (target.closest("[data-insp-load-more]")) {
    void refreshForCurrentContext({ append: true });
    return;
  }
  if (target.closest("[data-insp-clear-avoid]")) {
    aretteAvoid = "";
    void refreshForCurrentContext({ force: true });
    renderPanel();
    return;
  }
  if (target.closest("[data-insp-save-arette]")) {
    const urlInput = panelEl.querySelector("[data-insp-arette-url]");
    const tokInput = panelEl.querySelector("[data-insp-arette-token]");
    const helperInput = panelEl.querySelector("[data-insp-arette-helper]");
    const urlVal = (urlInput?.value || "").trim();
    const tokVal = (tokInput?.value || "").trim();
    const helperVal = (helperInput?.value || "").trim();
    try {
      aretteConfig = await bridge.setAretteConfig(
        urlVal,
        tokVal ? tokVal : null,
        helperVal
      );
      toast("Arette settings saved");
      await refreshSettingsData();
      if (activeSource === "arette") void refreshForCurrentContext({ force: true });
    } catch (error) {
      toast(String(error?.message || error || "Could not save Arette settings"));
    }
    return;
  }
  if (target.closest("[data-insp-clear-arette-token]")) {
    try {
      aretteConfig = await bridge.setAretteConfig(
        aretteConfig.url || "",
        "",
        aretteConfig.helperUrl || ""
      );
      toast("Arette API key cleared");
      await refreshSettingsData();
    } catch {
      /* ignore */
    }
    return;
  }
  if (target.closest("[data-insp-add-pivot]")) {
    const pivot = currentPivot();
    if (pivot) void addReferenceToBoard(pivot);
    return;
  }
  const addTileBtn = target.closest("[data-insp-add-tile]");
  if (addTileBtn) {
    event.stopPropagation();
    const item = itemById(addTileBtn.dataset.inspAddTile);
    if (item) void addReferenceToBoard(item);
    return;
  }
  if (target.closest("[data-insp-pick-folder]")) {
    try {
      const picked = await bridge.pickReferenceFolder();
      if (picked) {
        refFolders = await bridge.addReferenceFolder(picked);
        toast("Added reference folder");
        renderPanel();
        if (activeSource === "local" || activeSource === "similar") {
          void refreshForCurrentContext({ force: true });
        }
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
      renderPanel();
    } catch {
      /* ignore */
    }
    return;
  }
  if (target.closest("[data-insp-save-pexels]")) {
    const input = panelEl.querySelector("[data-insp-pexels-key]");
    const key = (input?.value || "").trim();
    if (!key) return;
    try {
      pexelsKeyConfigured = await bridge.setPexelsKey(key);
      toast("Pexels API key saved");
      renderPanel();
      void refreshForCurrentContext({ force: true });
    } catch (error) {
      toast(String(error?.message || error || "Could not save Pexels key"));
    }
    return;
  }
  if (target.closest("[data-insp-clear-pexels]")) {
    try {
      pexelsKeyConfigured = await bridge.setPexelsKey("");
      toast("Pexels API key cleared");
      renderPanel();
    } catch {
      /* ignore */
    }
    return;
  }
  if (target.closest("[data-insp-save-token]")) {
    const input = panelEl.querySelector("[data-insp-arena-token]");
    const token = (input?.value || "").trim();
    if (!token) return;
    try {
      arenaTokenConfigured = await bridge.setArenaToken(token);
      toast("Are.na v3 token saved");
      renderPanel();
    } catch (error) {
      toast(String(error?.message || error || "Could not save token"));
    }
    return;
  }
  if (target.closest("[data-insp-clear-token]")) {
    try {
      arenaTokenConfigured = await bridge.setArenaToken("");
      toast("Are.na token cleared");
      renderPanel();
    } catch {
      /* ignore */
    }
    return;
  }

  // Clicking a tile pivots into its "More like this" rabbit hole (like Pinterest).
  const tile = target.closest("[data-insp-tile]");
  if (tile) {
    const item = itemById(tile.dataset.inspTile);
    if (item) {
      pivotStack.push(item);
      customQuery = "";
      seedAnalysis = null;
      void refreshForCurrentContext({ force: true });
      renderPanel();
      panelEl.querySelector(".mn-insp-scroll")?.scrollTo({ top: 0, behavior: "smooth" });
    }
  }
}

function onPanelImageError(event) {
  const img = event.target;
  if (!(img instanceof HTMLImageElement)) return;
  const tile = img.closest("[data-insp-tile]");
  if (tile) tile.remove();
}

function onPanelChange(event) {
  if (event.target.matches("[data-insp-auto-open]")) {
    storeAutoOpen(event.target.checked);
    return;
  }
  if (event.target.matches("[data-insp-arette-look]")) {
    const parsed = Number(event.target.value);
    if (Number.isFinite(parsed)) {
      aretteLook = Math.round(parsed * 100) / 100;
      void refreshForCurrentContext({ force: true });
      renderPanel();
    }
    return;
  }
  if (event.target.matches("[data-insp-arette-variety]")) {
    const parsed = Number(event.target.value);
    if (Number.isFinite(parsed)) {
      aretteVariety = Math.round(parsed * 100) / 100;
      void refreshForCurrentContext({ force: true });
      renderPanel();
    }
  }
}

function onPanelKeyDown(event) {
  if (event.key === "Enter" && event.target.matches("[data-insp-search]")) {
    event.preventDefault();
    customQuery = event.target.value.trim();
    void refreshForCurrentContext({ force: true });
    return;
  }
  if (event.key === "Enter" && event.target.matches("[data-insp-arette-avoid]")) {
    event.preventDefault();
    aretteAvoid = event.target.value.trim();
    void refreshForCurrentContext({ force: true });
    return;
  }
  if (event.key === "Enter" && event.target.matches("[data-insp-tag-input]")) {
    event.preventDefault();
    const val = event.target.value.trim();
    event.target.value = "";
    if (val) addTagToSelectedCard(val);
    return;
  }
  if (event.key === "Escape") {
    event.stopPropagation();
    closeInspiration({ dismissed: true });
  }
}

function onPanelPointerDown(event) {
  if (event.button !== 0) return;
  if (event.target.closest("button, input, a")) return;
  const tile = event.target.closest("[data-insp-tile]");
  if (!tile) return;
  const item = itemById(tile.dataset.inspTile);
  if (!item) return;
  dragState = {
    item,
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

  // Suppress the trailing click on the tile after a drag-to-board gesture.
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
    void addReferenceToBoard(current.item, world);
  }
}

function cancelTileDrag() {
  if (!dragState) return;
  dragState.ghost?.remove();
  dragState = null;
}
