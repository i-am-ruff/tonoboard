// Unit tests for 2D card resize helpers (model.js) and visual sub-board preview layout (preview.js).
// Run with:
//   node --test tools/test-card-resize-and-preview.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import {
  CARD_ASPECTS,
  cardHeightFor,
  createCard,
  hasCustomHeight,
  isAspectLockedCard,
  MIN_CARD_H,
  MIN_SIZES,
} from "../app/web/js/model.js";
import {
  boardVisualSummary,
  layoutBoardPreview,
  paintBoardPreview,
  resolvePreviewMediaSrc,
} from "../app/web/js/preview.js";

function createMockDom() {
  class MockClassList {
    constructor(el) {
      this.el = el;
      this.set = new Set();
    }
    add(...names) {
      for (const name of names) {
        for (const part of String(name).split(/\s+/).filter(Boolean)) this.set.add(part);
      }
    }
    remove(...names) {
      for (const name of names) this.set.delete(name);
    }
    toggle(name, force) {
      if (force === undefined) {
        if (this.set.has(name)) {
          this.set.delete(name);
          return false;
        }
        this.set.add(name);
        return true;
      }
      if (force) this.set.add(name);
      else this.set.delete(name);
      return Boolean(force);
    }
    contains(name) {
      return this.set.has(name);
    }
  }

  class MockElement {
    constructor(tagName) {
      this.tagName = String(tagName).toUpperCase();
      this.children = [];
      this.parentNode = null;
      this.dataset = {};
      this.attributes = new Map();
      this.classList = new MockClassList(this);
      this.style = {
        props: new Map(),
        setProperty(name, value) {
          this.props.set(name, String(value));
        },
        getPropertyValue(name) {
          return this.props.get(name) || "";
        },
        removeProperty(name) {
          this.props.delete(name);
        },
      };
      this.textContent = "";
      this.clientWidth = 0;
      this.clientHeight = 0;
    }
    set className(value) {
      this.classList.set.clear();
      this.classList.add(value);
    }
    get className() {
      return [...this.classList.set].join(" ");
    }
    set innerHTML(value) {
      if (value === "") this.children = [];
    }
    append(...nodes) {
      for (const node of nodes) {
        if (!node) continue;
        if (node.isFragment) {
          for (const child of node.children) {
            child.parentNode = this;
            this.children.push(child);
          }
          node.children = [];
        } else {
          node.parentNode = this;
          this.children.push(node);
        }
      }
    }
    remove() {
      if (!this.parentNode) return;
      this.parentNode.children = this.parentNode.children.filter((child) => child !== this);
      this.parentNode = null;
    }
    setAttribute(name, value) {
      if (name === "class") this.className = value;
      this.attributes.set(name, String(value));
    }
    getAttribute(name) {
      return this.attributes.get(name) ?? null;
    }
    addEventListener() {}
    getBoundingClientRect() {
      return { width: this.clientWidth, height: this.clientHeight };
    }
    querySelectorAll(selector) {
      const cls = selector.startsWith(".") ? selector.slice(1) : null;
      const found = [];
      const walk = (node) => {
        for (const child of node.children) {
          if (cls ? child.classList.contains(cls) : child.tagName === selector.toUpperCase()) {
            found.push(child);
          }
          walk(child);
        }
      };
      walk(this);
      return found;
    }
  }

  return {
    createElement: (tag) => new MockElement(tag),
    createElementNS: (_ns, tag) => new MockElement(tag),
    createDocumentFragment: () => ({
      isFragment: true,
      children: [],
      append(...nodes) {
        this.children.push(...nodes);
      },
    }),
  };
}

test("model 2D resize helpers preserve aspect-locked types and honor customHeight on regular cards", () => {
  const note = createCard("note", 0, 0);
  assert.equal(hasCustomHeight(note), false);
  assert.equal(isAspectLockedCard(note), false);

  note.customHeight = 240;
  assert.equal(hasCustomHeight(note), true);
  assert.equal(cardHeightFor(note), 240);

  // Tiny customHeight clamps to the card's minimum height.
  note.customHeight = 12;
  assert.equal(cardHeightFor(note), MIN_SIZES.note[1]);

  // Color cards default to CARD_ASPECTS.color, then honor customHeight when vertically resized.
  const color = createCard("color", 0, 0);
  assert.equal(isAspectLockedCard(color), false);
  assert.equal(cardHeightFor(color), Math.max(MIN_CARD_H, Math.round(color.w / CARD_ASPECTS.color)));
  color.customHeight = 310;
  assert.equal(cardHeightFor(color), 310);

  // Image and sketch cards stay aspect-locked even if customHeight is present.
  // Untitled images take their exact photo aspect height; captioned images reserve 24 px for the caption strip.
  const image = createCard("image", 0, 0);
  image.w = 320;
  image.customHeight = 500;
  assert.equal(isAspectLockedCard(image), true);
  assert.equal(cardHeightFor(image), Math.round(320 / CARD_ASPECTS.image));
  image.caption = "Reference";
  assert.equal(cardHeightFor(image), Math.round(320 / CARD_ASPECTS.image + 24));

  const sketch = createCard("sketch", 0, 0);
  sketch.w = 320;
  sketch.customHeight = 500;
  assert.equal(isAspectLockedCard(sketch), true);
  assert.equal(cardHeightFor(sketch), Math.round(320 / CARD_ASPECTS.sketch));
});

test("boardVisualSummary picks largest image over link header, deduplicates palette, and skips collapsed children", () => {
  const doc = {
    view: { background: "#1a1a1c" },
    cards: [
      {
        id: "col_closed",
        type: "column",
        x: 0,
        y: 0,
        w: 280,
        h: 96,
        collapsed: true,
      },
      {
        id: "hidden_img",
        type: "image",
        parentId: "col_closed",
        x: 14,
        y: 64,
        w: 1000,
        h: 1000,
        src: "data:image/png;base64,HIDDEN",
      },
      {
        id: "link_cover",
        type: "link",
        x: 0,
        y: 0,
        w: 500,
        h: 500,
        headerImage: "data:image/png;base64,LINK",
      },
      {
        id: "img_small",
        type: "image",
        x: 10,
        y: 10,
        w: 120,
        h: 100,
        src: "data:image/png;base64,SMALL",
      },
      {
        id: "img_hero",
        type: "image",
        x: 200,
        y: 10,
        w: 400,
        h: 300,
        src: "data:image/png;base64,HERO",
      },
      { id: "c1", type: "color", x: 0, y: 0, w: 200, h: 200, color: "#b262c0" },
      { id: "c2", type: "color", x: 0, y: 0, w: 200, h: 200, color: "#B262C0" },
      { id: "s1", type: "section", x: 0, y: 0, w: 600, h: 400, sectionColor: "#f8d7da" },
      { id: "c3", type: "color", x: 0, y: 0, w: 200, h: 200, color: "#4aa3a3" },
    ],
  };

  const summary = boardVisualSummary(doc);
  assert.equal(summary.coverSrc, "data:image/png;base64,HERO");
  assert.equal(summary.accentColor, "#B262C0");
  assert.deepEqual(summary.palette, ["#B262C0", "#4AA3A3", "#F8D7DA", "#1A1A1C"]);
  assert.equal(resolvePreviewMediaSrc("https://example.com/a.png"), "https://example.com/a.png");
});

test("paintBoardPreview normalizes, centers, sorts z-order, renders visuals, and relayouts on resize", () => {
  const prevDocument = globalThis.document;
  globalThis.document = createMockDom();
  try {
    const container = globalThis.document.createElement("div");
    container.clientWidth = 248;
    container.clientHeight = 132;

    const doc = {
      view: { background: "#14161a" },
      cards: [
        {
          id: "note1",
          type: "note",
          x: 100,
          y: 100,
          w: 200,
          h: 120,
          z: 3,
          text: "Hello",
        },
        {
          id: "sec1",
          type: "section",
          x: 80,
          y: 80,
          w: 500,
          h: 260,
          z: 99,
          sectionColor: "#DDEBF7",
        },
        {
          id: "img1",
          type: "image",
          x: 340,
          y: 100,
          w: 220,
          h: 200,
          z: 2,
          src: "data:image/svg+xml,<svg/>",
          imageCrop: { x: 0.1, y: 0.2, w: 0.5, h: 0.5, ratio: 1 },
        },
        {
          id: "sk1",
          type: "sketch",
          x: 100,
          y: 230,
          w: 200,
          h: 100,
          z: 4,
          strokes: [
            {
              tool: "pen",
              color: "#D9705F",
              w: 0.01,
              points: [
                { x: 0.1, y: 0.2 },
                { x: 0.9, y: 0.8 },
              ],
            },
          ],
        },
      ],
    };

    paintBoardPreview(container, doc);
    assert.equal(container.classList.contains("is-empty"), false);
    assert.equal(container.style.backgroundColor, "#14161a");

    const shapes = container.querySelectorAll(".mn-project-shape");
    assert.equal(shapes.length, 4);
    // Section must paint first (behind all regular cards even when its z is higher).
    assert.equal(shapes[0].dataset.type, "section");
    assert.equal(shapes[0].style.getPropertyValue("--section-color"), "#DDEBF7");

    // Image shape renders an actual <img> with crop styles.
    const imgShape = shapes.find((shape) => shape.dataset.type === "image");
    const imgs = imgShape.querySelectorAll("img");
    assert.equal(imgs.length, 1);
    assert.equal(imgs[0].src, "data:image/svg+xml,<svg/>");
    assert.equal(imgs[0].style.width, "200%");

    // Sketch shape renders an inline SVG polyline.
    const sketchShape = shapes.find((shape) => shape.dataset.type === "sketch");
    assert.equal(sketchShape.querySelectorAll("polyline").length, 1);

    // Bounding box of painted shapes is centered horizontally and vertically inside 248x132.
    const bounds = shapes.reduce(
      (acc, shape) => {
        const left = parseFloat(shape.style.left);
        const top = parseFloat(shape.style.top);
        const right = left + parseFloat(shape.style.width);
        const bottom = top + parseFloat(shape.style.height);
        return {
          minLeft: Math.min(acc.minLeft, left),
          maxRight: Math.max(acc.maxRight, right),
          minTop: Math.min(acc.minTop, top),
          maxBottom: Math.max(acc.maxBottom, bottom),
        };
      },
      { minLeft: Infinity, maxRight: -Infinity, minTop: Infinity, maxBottom: -Infinity }
    );
    assert.ok(Math.abs((bounds.minLeft + bounds.maxRight) / 2 - 124) < 0.5);
    assert.ok(Math.abs((bounds.minTop + bounds.maxBottom) / 2 - 66) < 0.5);

    // Resizing the preview box relayouts in place without replacing the loaded <img> node.
    const originalImgRef = imgs[0];
    const widthBefore = parseFloat(shapes[0].style.width);
    container.clientWidth = 420;
    container.clientHeight = 260;
    layoutBoardPreview(container);
    assert.equal(imgShape.querySelectorAll("img")[0], originalImgRef);
    assert.ok(parseFloat(shapes[0].style.width) > widthBefore * 1.5);
  } finally {
    globalThis.document = prevDocument;
  }
});
