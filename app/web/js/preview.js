// Shared visual preview painter used by the home gallery and nested board cards.

import * as bridge from "./bridge.js";
import { isTemporarilyDisabledType } from "./limits.js";

const SVG_NS = "http://www.w3.org/2000/svg";
const DEFAULT_MAX_SCALE = 0.75;
const DEFAULT_MAX_IMAGES = 24;

export const PREVIEW_TYPE_COLORS = {
  note: "var(--ky-palette-black-7, #ffffff)",
  heading: "var(--ky-palette-black-7, #ffffff)",
  link: "var(--ky-palette-black-7, #ffffff)",
  todo: "var(--ky-palette-black-7, #ffffff)",
  document: "var(--ky-palette-black-7, #ffffff)",
  comment: "var(--ky-palette-black-7, #ffffff)",
  table: "var(--ky-palette-black-7, #ffffff)",
  sketch: "var(--ky-palette-black-6, #fdfdfd)",
  image: "var(--ky-control-active, rgba(0,0,0,.1))",
  video: "var(--ky-control-active, rgba(0,0,0,.1))",
  map: "var(--ky-control-active, rgba(0,0,0,.1))",
  audio: "var(--ky-control, rgba(0,0,0,.05))",
  file: "var(--ky-control, rgba(0,0,0,.05))",
  board: "var(--ky-control, rgba(0,0,0,.05))",
  column: "var(--ky-palette-black-6, #fdfdfd)",
};

export function resolvePreviewMediaSrc(value) {
  if (!value) return "";
  const str = String(value);
  if (str.startsWith("data:") || /^https?:/i.test(str) || str.startsWith("blob:")) return str;
  return bridge.convertFileSrc(str);
}

function normalizeHex(value) {
  const raw = String(value || "").trim();
  if (/^#[0-9a-f]{6}$/i.test(raw)) return raw.toUpperCase();
  if (/^#[0-9a-f]{3}$/i.test(raw)) {
    const [, r, g, b] = raw;
    return `#${r}${r}${g}${g}${b}${b}`.toUpperCase();
  }
  return null;
}

function previewCards(doc) {
  const all = ((doc && doc.cards) || []).filter(
    (card) => card && !isTemporarilyDisabledType(card.type)
  );
  if (!all.length) return [];
  const byId = new Map(all.map((card) => [card.id, card]));
  const hiddenByCollapse = (card) => {
    let parentId = card.parentId;
    let guard = 0;
    while (parentId && guard < 16) {
      const parent = byId.get(parentId);
      if (!parent) break;
      if (parent.collapsed) return true;
      parentId = parent.parentId;
      guard += 1;
    }
    return false;
  };
  return all.filter((card) => !hiddenByCollapse(card));
}

function cardGeometry(card) {
  return {
    x: Number.isFinite(card.x) ? card.x : 0,
    y: Number.isFinite(card.y) ? card.y : 0,
    w: Math.max(1, Number.isFinite(card.w) && card.w > 0 ? card.w : 240),
    h: Math.max(1, Number.isFinite(card.h) && card.h > 0 ? card.h : 70),
  };
}

function previewZOrder(card, byId) {
  if (card.type === "section") return 1 + Math.min(998, card.z || 1);
  if (card.parentId) {
    const chain = [];
    let parent = byId.get(card.parentId);
    let guard = 0;
    while (parent && guard < 16) {
      chain.push(parent);
      parent = parent.parentId ? byId.get(parent.parentId) : null;
      guard += 1;
    }
    if (chain.length) {
      const root = chain[chain.length - 1];
      const base = (root.z || 1) * 1000;
      if (chain.length === 1) return base + 1 + Math.min(499, card.order || 0);
      return base + 500 + Math.min(499, card.order || 0);
    }
  }
  return (card.z || 1) * 1000;
}

function createPreviewImage(src, crop) {
  const resolved = resolvePreviewMediaSrc(src);
  if (!resolved) return null;
  const img = document.createElement("img");
  img.className = "mn-project-shape-img";
  img.alt = "";
  img.draggable = false;
  img.loading = "lazy";
  img.decoding = "async";
  img.src = resolved;
  if (
    crop &&
    Number.isFinite(crop.w) &&
    crop.w > 0 &&
    Number.isFinite(crop.h) &&
    crop.h > 0
  ) {
    img.style.position = "absolute";
    img.style.width = `${100 / crop.w}%`;
    img.style.height = `${100 / crop.h}%`;
    img.style.left = `${(-(Number(crop.x) || 0) / crop.w) * 100}%`;
    img.style.top = `${(-(Number(crop.y) || 0) / crop.h) * 100}%`;
    img.style.maxWidth = "none";
    img.style.objectFit = "fill";
  }
  img.addEventListener("error", () => img.remove(), { once: true });
  return img;
}

function samplePoints(points, limit = 30) {
  if (!Array.isArray(points) || points.length <= limit) return points || [];
  const sampled = [];
  const step = (points.length - 1) / (limit - 1);
  for (let i = 0; i < limit; i += 1) {
    sampled.push(points[Math.round(i * step)]);
  }
  return sampled;
}

function buildSketchSvg(strokes) {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("class", "mn-project-shape-svg");
  svg.setAttribute("viewBox", "0 0 100 100");
  svg.setAttribute("preserveAspectRatio", "none");
  svg.setAttribute("aria-hidden", "true");
  for (const stroke of strokes.slice(0, 40)) {
    const pts = samplePoints(stroke?.points, 28);
    if (pts.length < 2) continue;
    const poly = document.createElementNS(SVG_NS, "polyline");
    poly.setAttribute(
      "points",
      pts
        .map((point) => `${(Number(point.x) * 100).toFixed(1)},${(Number(point.y) * 100).toFixed(1)}`)
        .join(" ")
    );
    poly.setAttribute("fill", "none");
    poly.setAttribute("stroke", stroke.color || "currentColor");
    poly.setAttribute("stroke-linecap", "round");
    poly.setAttribute("stroke-linejoin", "round");
    const isHighlight = stroke.tool === "highlighter";
    const opacity = typeof stroke.a === "number" ? stroke.a : isHighlight ? 0.35 : 1;
    poly.setAttribute("stroke-opacity", String(opacity));
    poly.setAttribute("stroke-width", String(Math.max(1.4, (Number(stroke.w) || 0.01) * 140)));
    svg.append(poly);
  }
  return svg;
}

function buildDrawingSvg(card, width, height) {
  const pts = samplePoints(card.points, 40);
  if (pts.length < 2) return null;
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("class", "mn-project-shape-svg");
  svg.setAttribute("viewBox", `0 0 ${width} ${height}`);
  svg.setAttribute("preserveAspectRatio", "none");
  svg.setAttribute("aria-hidden", "true");
  const poly = document.createElementNS(SVG_NS, "polyline");
  poly.setAttribute(
    "points",
    pts.map((point) => `${Number(point.x).toFixed(1)},${Number(point.y).toFixed(1)}`).join(" ")
  );
  poly.setAttribute("fill", "none");
  poly.setAttribute("stroke", "currentColor");
  poly.setAttribute("stroke-linecap", "round");
  poly.setAttribute("stroke-linejoin", "round");
  poly.setAttribute("stroke-width", String(Math.max(2, Number(card.strokeWidth) || 3)));
  svg.append(poly);
  return svg;
}

function appendCardCueLines(shape, card) {
  if (card.type === "table") {
    const grid = document.createElement("span");
    grid.className = "mn-project-shape-grid";
    for (let i = 0; i < 6; i += 1) {
      grid.append(document.createElement("span"));
    }
    shape.append(grid);
    return;
  }
  const lines = document.createElement("span");
  lines.className = "mn-project-shape-lines";
  if (card.type === "heading") {
    const bar = document.createElement("span");
    bar.className = "mn-project-shape-line is-heading";
    bar.style.width = "74%";
    lines.append(bar);
  } else if (card.type === "todo") {
    const count = Math.min(3, Math.max(2, (card.items || []).length));
    for (let i = 0; i < count; i += 1) {
      const row = document.createElement("span");
      row.className = "mn-project-shape-todo-row";
      const dot = document.createElement("span");
      dot.className = "mn-project-shape-dot";
      const bar = document.createElement("span");
      bar.className = "mn-project-shape-line";
      bar.style.width = i === 0 ? "68%" : i === 1 ? "54%" : "44%";
      row.append(dot, bar);
      lines.append(row);
    }
  } else {
    const widths = card.type === "file" ? ["64%"] : ["76%", "56%", "40%"];
    widths.forEach((width, index) => {
      const bar = document.createElement("span");
      bar.className = index === 0 && card.type === "document"
        ? "mn-project-shape-line is-heading"
        : "mn-project-shape-line";
      bar.style.width = width;
      lines.append(bar);
    });
  }
  shape.append(lines);
}

// Extract the visual vibe of a board (lead cover image + palette colors) for board card metadata.
export function boardVisualSummary(doc) {
  const cards = previewCards(doc);
  let cover = null;
  const palette = [];
  const seen = new Set();
  const pushColor = (value) => {
    const hex = normalizeHex(value);
    if (!hex || seen.has(hex) || palette.length >= 4) return;
    seen.add(hex);
    palette.push(hex);
  };

  for (const card of cards) {
    const geom = cardGeometry(card);
    const area = geom.w * geom.h;
    if (card.type === "image" && card.src) {
      const score = area + 1e9;
      if (!cover || score > cover.score) {
        cover = { src: card.src, crop: card.imageCrop || null, score };
      }
    } else if (card.type === "link" && card.headerImage) {
      const score = area;
      if (!cover || score > cover.score) {
        cover = { src: card.headerImage, crop: card.headerImageCrop || null, score };
      }
    }
  }

  for (const card of cards) {
    if (card.type === "color" && card.color) pushColor(card.color);
  }
  for (const card of cards) {
    if (card.type === "section" && card.sectionColor) pushColor(card.sectionColor);
  }
  if (doc?.view?.background) pushColor(doc.view.background);

  return {
    coverSrc: cover ? resolvePreviewMediaSrc(cover.src) : "",
    coverCrop: cover ? cover.crop : null,
    accentColor: palette[0] || null,
    palette,
  };
}

// Re-normalize and center existing preview shapes against the container's current local CSS size
// without tearing down loaded <img> nodes (keeps board card resizing smooth and flicker-free).
export function layoutBoardPreview(container) {
  const bounds = container?._previewBounds;
  if (!bounds) return;
  const width = container.clientWidth || Math.round(container.getBoundingClientRect().width) || 240;
  const height = container.clientHeight || Math.round(container.getBoundingClientRect().height) || 128;
  const pad = Math.min(12, Math.max(6, Math.round(Math.min(width, height) * 0.07)));
  const availW = Math.max(1, width - pad * 2);
  const availH = Math.max(1, height - pad * 2);
  const scale = Math.min(
    availW / bounds.contentW,
    availH / bounds.contentH,
    bounds.maxScale
  );
  const offsetX = (width - bounds.contentW * scale) / 2;
  const offsetY = (height - bounds.contentH * scale) / 2;
  for (const shape of container.querySelectorAll(".mn-project-shape")) {
    const cx = Number(shape.dataset.cx) || 0;
    const cy = Number(shape.dataset.cy) || 0;
    const cw = Math.max(1, Number(shape.dataset.cw) || 1);
    const ch = Math.max(1, Number(shape.dataset.ch) || 1);
    const shapeW = Math.max(3, cw * scale);
    const shapeH = Math.max(3, ch * scale);
    shape.style.left = `${offsetX + (cx - bounds.minX) * scale}px`;
    shape.style.top = `${offsetY + (cy - bounds.minY) * scale}px`;
    shape.style.width = `${shapeW}px`;
    shape.style.height = `${shapeH}px`;
    shape.style.borderRadius = `${Math.max(2, Math.min(5, Math.round(Math.min(shapeW, shapeH) * 0.14)))}px`;
    shape.classList.toggle("is-compact", shapeH < 16 || shapeW < 18);
  }
}

export function paintBoardPreview(
  container,
  doc,
  { emptyLabel = "Empty board", maxScale = DEFAULT_MAX_SCALE, maxImages = DEFAULT_MAX_IMAGES } = {}
) {
  if (!container) return;
  container.innerHTML = "";
  container.style.backgroundColor = "";
  delete container._previewBounds;

  const cards = previewCards(doc);
  container.classList.toggle("is-empty", cards.length === 0);
  if (!cards.length) {
    const empty = document.createElement("span");
    empty.className = "mn-project-preview-empty";
    empty.textContent = emptyLabel;
    container.append(empty);
    return;
  }

  if (doc?.view?.background) {
    container.style.backgroundColor = doc.view.background;
  }

  const byId = new Map(cards.map((card) => [card.id, card]));
  const geometries = new Map(cards.map((card) => [card.id, cardGeometry(card)]));

  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const geom of geometries.values()) {
    if (geom.x < minX) minX = geom.x;
    if (geom.y < minY) minY = geom.y;
    if (geom.x + geom.w > maxX) maxX = geom.x + geom.w;
    if (geom.y + geom.h > maxY) maxY = geom.y + geom.h;
  }

  // Prioritize largest image-bearing cards when capping loaded <img> nodes on huge boards.
  const imageIds = new Set(
    cards
      .filter((card) => (card.type === "image" && card.src) || (card.type === "link" && card.headerImage))
      .sort((a, b) => {
        const ga = geometries.get(a.id);
        const gb = geometries.get(b.id);
        return gb.w * gb.h - ga.w * ga.h;
      })
      .slice(0, maxImages)
      .map((card) => card.id)
  );

  const ordered = [...cards].sort((a, b) => previewZOrder(a, byId) - previewZOrder(b, byId));
  const fragment = document.createDocumentFragment();

  for (const card of ordered) {
    const geom = geometries.get(card.id);
    const shape = document.createElement("span");
    shape.className = "mn-project-shape";
    shape.dataset.type = card.type;
    shape.dataset.cx = String(geom.x);
    shape.dataset.cy = String(geom.y);
    shape.dataset.cw = String(geom.w);
    shape.dataset.ch = String(geom.h);

    if (card.type === "image") {
      shape.classList.add("mn-project-shape-image");
      const img = imageIds.has(card.id) ? createPreviewImage(card.src, card.imageCrop) : null;
      if (img) shape.append(img);
    } else if (card.type === "link") {
      shape.classList.add("mn-project-shape-link");
      const img = imageIds.has(card.id)
        ? createPreviewImage(card.headerImage, card.headerImageCrop)
        : null;
      if (img) {
        const media = document.createElement("span");
        media.className = "mn-project-shape-media";
        media.append(img);
        const footer = document.createElement("span");
        footer.className = "mn-project-shape-footer";
        shape.append(media, footer);
      } else {
        shape.classList.add("mn-project-shape-card");
        appendCardCueLines(shape, card);
      }
    } else if (card.type === "color") {
      shape.classList.add("mn-project-shape-color");
      if (card.color) {
        const swatch = document.createElement("span");
        swatch.className = "mn-project-shape-swatch";
        swatch.style.background = card.color;
        const footer = document.createElement("span");
        footer.className = "mn-project-shape-footer";
        shape.append(swatch, footer);
      }
    } else if (card.type === "section") {
      shape.classList.add("mn-project-shape-section");
      shape.style.setProperty("--section-color", card.sectionColor || "#F8D7DA");
    } else if (card.type === "column") {
      shape.classList.add("mn-project-shape-column");
    } else if (card.type === "board") {
      shape.classList.add("mn-project-shape-board");
    } else if (card.type === "sketch") {
      shape.classList.add("mn-project-shape-sketch");
      if (Array.isArray(card.strokes) && card.strokes.length) {
        shape.append(buildSketchSvg(card.strokes));
      }
    } else if (card.type === "drawing") {
      shape.classList.add("mn-project-shape-drawing");
      const svg = buildDrawingSvg(card, geom.w, geom.h);
      if (svg) shape.append(svg);
    } else {
      shape.classList.add("mn-project-shape-card");
      appendCardCueLines(shape, card);
    }

    fragment.append(shape);
  }

  container.append(fragment);
  container._previewBounds = {
    minX,
    minY,
    contentW: Math.max(1, maxX - minX),
    contentH: Math.max(1, maxY - minY),
    maxScale,
  };
  layoutBoardPreview(container);
}
