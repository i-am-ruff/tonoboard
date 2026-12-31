// Floating contextual toolbar: positioned cleanly above a single selected card (with quick
// direct-manipulation actions), WCAG contrast badge when 2 color swatches are selected, or
// bottom-docked pen/eraser controls while using the Draw tool.

import {
  applyImageCrop,
  deleteSelected,
  duplicateSelected,
  setCardsLocked,
  setSectionPositionLocked,
} from "./actions.js";
import * as bridge from "./bridge.js";
import { openImageCrop } from "./image-crop.js";
import { openInspiration } from "./inspiration.js";
import { icon } from "./icons.js";
import { getCard, SECTION_COLORS } from "./model.js";
import { cardElement } from "./render.js";
import { checkpoint, markDirty, notify, state, subscribe } from "./store.js";

let bar = null;
let renderTimer = 0;
let copiedHex = null;

const FORMAT_BUTTONS = [
  { cmd: "bold", label: "B", title: "Bold" },
  { cmd: "italic", label: "I", title: "Italic" },
  { cmd: "underline", label: "U", title: "Underline" },
  { cmd: "strikeThrough", label: "S", title: "Strikethrough" },
  { cmd: "formatBlock", value: "pre", iconName: "code", title: "Code block" },
  { cmd: "insertUnorderedList", iconName: "listBullet", title: "Bullet list" },
  { cmd: "insertOrderedList", iconName: "listOrdered", title: "Numbered list" },
];

const DRAW_MODES = [
  { mode: "move", iconName: "pointer", title: "Move" },
  { mode: "pen", iconName: "draw", title: "Pen" },
  { mode: "eraser", iconName: "eraser", title: "Eraser" },
];

function hexContrast(h1, h2) {
  const parse = (hex) => {
    const clean = String(hex || "").replace(/^#/, "");
    const full = clean.length === 3 ? clean.split("").map((c) => c + c).join("") : clean;
    if (!/^[0-9a-f]{6}$/i.test(full)) return null;
    const rgb = [0, 2, 4].map((i) => {
      const c = parseInt(full.slice(i, i + 2), 16) / 255;
      return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
    });
    return 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
  };
  const l1 = parse(h1);
  const l2 = parse(h2);
  if (l1 === null || l2 === null) return null;
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

export function initContextToolbar() {
  bar = document.createElement("div");
  bar.className = "mn-context-bar";
  bar.hidden = true;
  document.body.append(bar);
  bar.addEventListener("pointerdown", (event) => {
    if (!event.target.closest("input, textarea")) event.preventDefault();
  });
  bar.addEventListener("click", onClick);
  subscribe((kind) => {
    if (kind === "view") {
      positionBar();
      return;
    }
    renderBar();
  });
  window.addEventListener("resize", positionBar);
  document.addEventListener("focusin", (event) => {
    if (event.target.closest?.(".mn-note-text, .mn-heading-text")) renderBar();
  });
  document.addEventListener("focusout", () => scheduleRender());
  document.addEventListener("selectionchange", () => scheduleRender());
  renderBar();
}

function scheduleRender() {
  clearTimeout(renderTimer);
  renderTimer = window.setTimeout(renderBar, 100);
}

let anchorCardIds = [];

function positionBar() {
  if (!bar || bar.hidden) return;
  if (bar.classList.contains("is-bottom-dock")) {
    bar.style.left = "";
    bar.style.top = "";
    return;
  }
  const els = anchorCardIds.map((id) => cardElement(id)).filter(Boolean);
  if (!els.length) return;
  let minLeft = Infinity;
  let maxRight = -Infinity;
  let minTop = Infinity;
  let maxBottom = -Infinity;
  for (const el of els) {
    const r = el.getBoundingClientRect();
    if (!r.width && !r.height) continue;
    minLeft = Math.min(minLeft, r.left);
    maxRight = Math.max(maxRight, r.right);
    minTop = Math.min(minTop, r.top);
    maxBottom = Math.max(maxBottom, r.bottom);
  }
  if (!Number.isFinite(minLeft)) return;
  const barW = bar.offsetWidth || 240;
  const barH = bar.offsetHeight || 34;
  const headerBottom = 54;
  let left = minLeft + (maxRight - minLeft) / 2 - barW / 2;
  left = Math.max(58, Math.min(window.innerWidth - barW - 14, left));
  let top = minTop - barH - 10;
  if (top < headerBottom) {
    top = Math.min(window.innerHeight - barH - 58, maxBottom + 10);
  }
  bar.style.left = `${Math.round(left)}px`;
  bar.style.top = `${Math.round(top)}px`;
}

function commonActionsHtml(card, { locked = Boolean(card.locked), lockAttr = "data-card-lock" } = {}) {
  return `<span class="mn-context-sep"></span>
    <button type="button" class="mn-context-btn${locked ? " is-active" : ""}" ${lockAttr} title="${
      locked ? "Unlock" : "Lock"
    }" aria-label="${locked ? "Unlock" : "Lock"}">${icon("lock", 14)}</button>
    <button type="button" class="mn-context-btn" data-card-duplicate title="Duplicate (Ctrl+D)" aria-label="Duplicate">${icon(
      "copy",
      14
    )}</button>
    <button type="button" class="mn-context-btn is-danger" data-card-delete title="Delete (Del)" aria-label="Delete">${icon(
      "trash",
      14
    )}</button>`;
}

function renderBar() {
  if (!bar) return;
  if (!state.board || state.readOnly) {
    bar.hidden = true;
    bar.innerHTML = "";
    anchorCardIds = [];
    return;
  }

  // Draw tool mode stays cleanly docked at bottom center.
  const drawingSelected =
    state.selection.size === 1 &&
    getCard(state.board, [...state.selection][0])?.type === "drawing";
  if (state.tool === "draw" || drawingSelected) {
    anchorCardIds = [];
    bar.classList.add("is-bottom-dock");
    bar.hidden = false;
    bar.innerHTML = `<span class="mn-context-group">${DRAW_MODES.map(
      (entry) =>
        `<button type="button" class="mn-context-btn${
          (state.drawMode || "pen") === entry.mode ? " is-active" : ""
        }" data-draw-mode="${entry.mode}" title="${entry.title}" aria-label="${entry.title}">${icon(
          entry.iconName,
          16
        )}</button>`
    ).join("")}</span>`;
    return;
  }

  // Two color swatches selected -> show WCAG contrast ratio pill above them!
  if (state.selection.size === 2) {
    const ids = [...state.selection];
    const pair = ids.map((id) => getCard(state.board, id)).filter(Boolean);
    if (pair.length === 2 && pair[0].type === "color" && pair[1].type === "color") {
      const ratio = hexContrast(pair[0].color, pair[1].color);
      if (ratio) {
        const grade = ratio >= 7 ? "AAA" : ratio >= 4.5 ? "AA" : ratio >= 3 ? "AA Large" : "Low";
        anchorCardIds = ids;
        bar.classList.remove("is-bottom-dock");
        bar.hidden = false;
        bar.innerHTML = `<span class="mn-contrast-pill">Contrast <strong>${ratio.toFixed(
          2
        )}:1</strong> · ${grade}</span>`;
        requestAnimationFrame(positionBar);
        return;
      }
    }
  }

  // Single selected card -> floating contextual bar right above the card.
  if (state.selection.size !== 1) {
    bar.hidden = true;
    bar.innerHTML = "";
    anchorCardIds = [];
    return;
  }

  const [cardId] = state.selection;
  const card = getCard(state.board, cardId);
  if (!card) {
    bar.hidden = true;
    bar.innerHTML = "";
    anchorCardIds = [];
    return;
  }

  anchorCardIds = [card.id];
  bar.classList.remove("is-bottom-dock");
  bar.hidden = false;

  if (card.type === "section") {
    bar.innerHTML = `<span class="mn-context-group mn-section-colors">${SECTION_COLORS.map(
      (entry) =>
        `<button type="button" class="mn-context-btn mn-section-swatch${
          (card.sectionColor || "") === entry.color ? " is-active" : ""
        }" data-section-color="${entry.color}" title="${entry.name}" aria-label="${entry.name}" style="--section-swatch:${entry.color}"><span></span></button>`
    ).join("")}</span>${commonActionsHtml(card, {
      locked: Boolean(card.positionLocked),
      lockAttr: "data-section-lock",
    })}`;
  } else if (card.type === "image") {
    bar.innerHTML = `<span class="mn-context-group">
      <button type="button" class="mn-context-btn mn-context-labeled" data-image-replace title="Replace image">${icon(
        "image",
        14
      )}<span>Replace</span></button>
      ${
        card.src
          ? `<button type="button" class="mn-context-btn mn-context-labeled" data-image-crop title="Crop image">${icon(
              "crop",
              14
            )}<span>Crop</span></button>
             <button type="button" class="mn-context-btn mn-context-labeled" data-image-similar title="More like this">${icon(
               "sparkle",
               14
             )}<span>Similar</span></button>`
          : ""
      }
    </span>${commonActionsHtml(card)}`;
  } else if (card.type === "note" || card.type === "heading") {
    bar.innerHTML = `<span class="mn-context-group">${FORMAT_BUTTONS.map((entry) => {
      const content = entry.iconName ? icon(entry.iconName, 15) : entry.label;
      return `<button type="button" class="mn-context-btn mn-context-format" data-format="${entry.cmd}"${
        entry.value ? ` data-value="${entry.value}"` : ""
      } title="${entry.title}" aria-label="${entry.title}">${content}</button>`;
    }).join("")}${
      card.type === "note" && card.noteColor
        ? `<button type="button" class="mn-context-btn mn-context-labeled" data-clear-tint title="Clear note tint"><span>Clear tint</span></button>`
        : ""
    }</span>${commonActionsHtml(card)}`;
  } else if (card.type === "color") {
    const hex = (card.color || "").toUpperCase();
    bar.innerHTML = `<span class="mn-context-group">
      <button type="button" class="mn-context-btn mn-context-labeled" data-copy-swatch="${hex}" title="Copy HEX">${icon(
        "copy",
        14
      )}<span>${copiedHex === hex ? "Copied" : hex}</span></button>
    </span>${commonActionsHtml(card)}`;
  } else {
    bar.innerHTML = `<span class="mn-context-group">${commonActionsHtml(card).replace(
      '<span class="mn-context-sep"></span>',
      ""
    )}</span>`;
  }

  requestAnimationFrame(positionBar);
}

function activeSingleCard() {
  if (!state.board || state.selection.size !== 1) return null;
  return getCard(state.board, [...state.selection][0]);
}

function onClick(event) {
  const sectionColor = event.target.closest("[data-section-color]");
  if (sectionColor) {
    const card = activeSingleCard();
    if (card && card.type === "section") {
      checkpoint("Tint section");
      card.sectionColor = sectionColor.dataset.sectionColor;
      markDirty("board");
      renderBar();
    }
    return;
  }

  if (event.target.closest("[data-section-lock]")) {
    const card = activeSingleCard();
    if (card && card.type === "section") {
      setSectionPositionLocked(card.id, !card.positionLocked);
      renderBar();
    }
    return;
  }

  if (event.target.closest("[data-card-lock]")) {
    const card = activeSingleCard();
    if (card) {
      setCardsLocked([card.id], !card.locked);
      renderBar();
    }
    return;
  }

  if (event.target.closest("[data-card-duplicate]")) {
    duplicateSelected();
    return;
  }

  if (event.target.closest("[data-card-delete]")) {
    deleteSelected();
    return;
  }

  if (event.target.closest("[data-image-replace]")) {
    const card = activeSingleCard();
    if (card) {
      window.dispatchEvent(new CustomEvent("mn:pick-image", { detail: { cardId: card.id } }));
    }
    return;
  }

  if (event.target.closest("[data-image-crop]")) {
    const card = activeSingleCard();
    if (card && card.src) {
      openImageCrop({
        src: bridge.convertFileSrc(card.src),
        crop: card.imageCrop,
        onApply: (crop) => applyImageCrop(card.id, crop),
      });
    }
    return;
  }

  if (event.target.closest("[data-image-similar]")) {
    const card = activeSingleCard();
    if (card) openInspiration({ cardId: card.id });
    return;
  }

  if (event.target.closest("[data-clear-tint]")) {
    const card = activeSingleCard();
    if (card && card.type === "note" && card.noteColor) {
      checkpoint("Clear note tint");
      delete card.noteColor;
      markDirty("board");
      renderBar();
    }
    return;
  }

  const copySwatch = event.target.closest("[data-copy-swatch]");
  if (copySwatch) {
    const hex = copySwatch.dataset.copySwatch;
    navigator.clipboard?.writeText(hex).catch(() => {});
    copiedHex = hex;
    renderBar();
    setTimeout(() => {
      copiedHex = null;
      renderBar();
    }, 1100);
    return;
  }

  const drawBtn = event.target.closest("[data-draw-mode]");
  if (drawBtn) {
    state.drawMode = drawBtn.dataset.drawMode;
    notify("tool");
    renderBar();
    return;
  }

  const fmtBtn = event.target.closest("[data-format]");
  if (fmtBtn) {
    const cmd = fmtBtn.dataset.format;
    const val = fmtBtn.dataset.value || null;
    const card = activeSingleCard();
    const el = card ? cardElement(card.id) : null;
    const field = el?.querySelector(".mn-note-text, .mn-heading-text");
    if (field) {
      if (field.getAttribute("contenteditable") !== "true") {
        field.setAttribute("contenteditable", "true");
        field.focus();
      }
      document.execCommand(cmd, false, val);
      field.dispatchEvent(new Event("input", { bubbles: true }));
    }
  }
}
