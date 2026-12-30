// Smoke test for the MCP server: spawns khaoyu-board-mcp against a temporary database
// and exercises the tools over newline-delimited JSON-RPC on stdio.
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const packageVersion = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8")).version;
const binaryName = process.platform === "win32" ? "khaoyu-board-mcp.exe" : "khaoyu-board-mcp";
const candidates = [
  process.argv[2],
  path.join(root, "app", "src-tauri", "target", "debug", binaryName),
  path.join(root, "app", "src-tauri", "target", "release", binaryName),
  path.join(root, "dist", binaryName),
]
  .filter(Boolean)
  .map((entry) => path.resolve(entry));
const exe = candidates.find((entry) => fs.existsSync(entry));
if (!exe) {
  console.error("Could not find the MCP binary. Pass it as the first argument or build it first.");
  console.error("Looked in:\n" + candidates.join("\n"));
  process.exit(1);
}
console.log("using " + exe);
const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "mn-mcp-"));

const results = [];
function check(name, condition, detail = "") {
  results.push({ name, ok: Boolean(condition) });
  console.log(`${condition ? "PASS" : "FAIL"}  ${name}${detail ? "  ::  " + String(detail).slice(0, 120) : ""}`);
}

const proc = spawn(exe, [], {
  env: { ...process.env, KHAOYU_BOARD_DB_DIR: dataDir },
  stdio: ["pipe", "pipe", "pipe"],
});

let buffer = "";
const pending = new Map();
let seq = 0;
const stderr = [];
proc.stderr.on("data", (chunk) => stderr.push(chunk.toString()));

proc.stdout.on("data", (chunk) => {
  buffer += chunk.toString();
  let index;
  while ((index = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, index).trim();
    buffer = buffer.slice(index + 1);
    if (!line) continue;
    try {
      const message = JSON.parse(line);
      if (message.id !== undefined && pending.has(message.id)) {
        pending.get(message.id)(message);
        pending.delete(message.id);
      }
    } catch (error) {
      console.log("unparsed line", line);
    }
  }
});

function request(method, params = {}, timeoutMs = 10000) {
  return new Promise((resolve, reject) => {
    const id = ++seq;
    const timer = setTimeout(() => {
      pending.delete(id);
      reject(new Error(`timeout waiting for ${method}`));
    }, timeoutMs);
    pending.set(id, (message) => {
      clearTimeout(timer);
      resolve(message);
    });
    proc.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });
}

async function toolRaw(name, args = {}) {
  const response = await request("tools/call", { name, arguments: args });
  const result = response.result;
  if (!result || !Array.isArray(result.content)) {
    throw new Error("malformed tool response: " + JSON.stringify(response));
  }
  if (result.isError) {
    throw new Error(result.content.find((c) => c.type === "text")?.text || "tool error");
  }
  const textBlock = result.content.find((c) => c.type === "text");
  const imageBlock = result.content.find((c) => c.type === "image") || null;
  return {
    data: textBlock ? JSON.parse(textBlock.text) : null,
    image: imageBlock,
    content: result.content,
  };
}

async function tool(name, args = {}) {
  return (await toolRaw(name, args)).data;
}

try {
  const init = await request("initialize", {
    protocolVersion: "2024-11-05",
    capabilities: {},
    clientInfo: { name: "mcp-smoke-test", version: "1.0.0" },
  });
  check("initialize returns server info", init.result?.serverInfo?.name === "khaoyu-board", JSON.stringify(init.result?.serverInfo));
  check(
    "MCP version matches the app version",
    init.result?.serverInfo?.version === packageVersion,
    `${init.result?.serverInfo?.version} != ${packageVersion}`
  );
  proc.stdin.write(JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }) + "\n");

  const list = await request("tools/list", {});
  const names = (list.result?.tools || []).map((entry) => entry.name);
  check(
    "tools/list exposes the board and visual tools",
    [
      "get_active_context",
      "create_board",
      "create_card",
      "get_board",
      "view_board",
      "get_card_image",
      "add_image_card",
      "search_references",
      "batch_edit",
      "arrange_cards",
      "search",
      "list_comments",
    ].every((name) => names.includes(name)),
    names.join(", ")
  );

  const activeCtx = await tool("get_active_context", {});
  check(
    "get_active_context returns structured context",
    Array.isArray(activeCtx.selectedCardIds) && Array.isArray(activeCtx.referenceFolders),
    JSON.stringify(activeCtx)
  );

  const board = await tool("create_board", { title: "MCP test project" });
  check("create_board returns an id", typeof board.board_id === "string" && board.board_id.startsWith("b_"), board.board_id);

  const archived = await tool("update_board", { board_id: board.board_id, archived: true });
  check("update_board archives a board", archived.updated === true);
  const archivedRow = (await tool("list_boards", {})).boards.find((row) => row.id === board.board_id);
  check(
    "list_boards exposes archivedAt/trashedAt",
    typeof archivedRow?.archivedAt === "number" && archivedRow?.trashedAt === null,
    JSON.stringify(archivedRow)
  );
  await tool("update_board", { board_id: board.board_id, trashed: true });
  const trashedRow = (await tool("get_board", { board_id: board.board_id }));
  check(
    "get_board shows trashedAt",
    typeof trashedRow?.trashedAt === "number",
    JSON.stringify({ archivedAt: trashedRow?.archivedAt, trashedAt: trashedRow?.trashedAt })
  );
  await tool("update_board", { board_id: board.board_id, trashed: false });
  const restoredRow = (await tool("get_board", { board_id: board.board_id }));
  check("archiving and trashing can be cleared", restoredRow?.trashedAt == null);

  const note = await tool("create_card", {
    board_id: board.board_id,
    type: "note",
    x: 120,
    y: 140,
    text: "Hello from MCP",
  });
  check("create_card returns a note", note.card?.type === "note", note.card?.id);

  const boardView = await tool("get_board", { board_id: board.board_id });
  check("get_board shows the new card", boardView.cards?.length === 1 && boardView.cards[0].summary.includes("Hello from MCP"));

  const updated = await tool("update_card", {
    board_id: board.board_id,
    card_id: note.card.id,
    fields: { text: "Updated by MCP" },
  });
  check("update_card merges fields", updated.card?.text === "Updated by MCP");

  const commentCard = await tool("create_card", { board_id: board.board_id, type: "comment", x: 400, y: 140 });
  await tool("add_comment", { board_id: board.board_id, card_id: commentCard.card.id, text: "Looks good", author: "MCP" });
  const comments = await tool("list_comments", { board_id: board.board_id });
  check("list_comments returns the message", comments.comments?.length === 1 && comments.comments[0].text === "Looks good", JSON.stringify(comments.comments?.[0]));

  const search = await tool("search", { query: "Updated" });
  check("search finds card text", (search.results || []).some((result) => result.cardId === note.card.id), JSON.stringify(search.results?.[0]));

  const unicodeNote = await tool("create_card", {
    board_id: board.board_id,
    type: "note",
    text: "Résumé project 日本語",
  });
  const unicodeSearch = await tool("search", { query: "résumé" });
  const unicodeHit = (unicodeSearch.results || []).find((result) => result.cardId === unicodeNote.card.id);
  check(
    "search keeps unicode snippets readable",
    Boolean(unicodeHit) &&
      unicodeHit.snippet.toLowerCase().includes("résumé") &&
      !unicodeHit.snippet.includes("â"),
    unicodeHit?.snippet
  );

  const forced = await tool("create_card", {
    board_id: board.board_id,
    type: "note",
    text: "Fields must not replace the id or type",
    fields: { id: "forced_id", type: "injected" },
  });
  check(
    "create_card ignores id and type overrides",
    forced.card?.id !== "forced_id" && forced.card?.type === "note",
    `${forced.card?.id} / ${forced.card?.type}`
  );

  const nested = await tool("create_board", { title: "Nested board", parent_id: board.board_id });
  const boards = await tool("list_boards", {});
  const nestedRow = boards.boards.find((row) => row.id === nested.board_id);
  check("nested board keeps its parent", nestedRow?.parentId === board.board_id && nestedRow?.nestedBoards === 0, JSON.stringify(nestedRow));

  const todo = await tool("create_card", {
    board_id: board.board_id,
    type: "todo",
    items: ["One", "Two"],
  });
  check("create_card maps todo items", todo.card?.items?.length === 2 && todo.card.items[0].text === "One");

  const connected = await tool("connect_cards", {
    board_id: board.board_id,
    from_card_id: note.card.id,
    to_card_id: commentCard.card.id,
  });
  check("connect_cards adds a connection", Boolean(connected.connection?.id));

  // Visual MCP tools: add_image_card (base64 PNG), get_card_image, view_board (canvas + contact_sheet),
  // batch_edit, section cards, arrange_cards (masonry + wrap_section) and local search_references.
  const tinyPngBase64 = fs
    .readFileSync(path.join(root, "app", "web", "assets", "favicon-32.png"))
    .toString("base64");
  const addedImg = await tool("add_image_card", {
    board_id: board.board_id,
    source_type: "base64",
    source: tinyPngBase64,
    filename: "red-swatch.png",
    caption: "Mood ref",
    tags: ["crimson", "moody"],
  });
  check(
    "add_image_card stores asset locally and extracts palette",
    addedImg.card?.type === "image" &&
      typeof addedImg.card?.src === "string" &&
      fs.existsSync(addedImg.card.src) &&
      Array.isArray(addedImg.analysis?.palette) &&
      addedImg.analysis.palette.length >= 1,
    JSON.stringify(addedImg.analysis)
  );

  const cardImg = await toolRaw("get_card_image", {
    board_id: board.board_id,
    card_id: addedImg.card.id,
    max_px: 256,
  });
  check(
    "get_card_image returns a native MCP image block and metadata",
    cardImg.image?.type === "image" &&
      typeof cardImg.image?.data === "string" &&
      cardImg.image.data.length > 20 &&
      cardImg.data?.cardId === addedImg.card.id,
    `${cardImg.image?.mimeType} len=${cardImg.image?.data?.length}`
  );

  const batch = await tool("batch_edit", {
    board_id: board.board_id,
    operations: [
      { op: "create_card", ref: "sec", type: "section", title: "Color Mood", section_color: "#DDEBF7", x: 60, y: 400 },
      { op: "create_card", ref: "c1", type: "color", color: "#4AA3A3", x: 100, y: 460 },
      { op: "create_card", ref: "c2", type: "note", text: "Linked note", x: 400, y: 460 },
      { op: "add_image_card", ref: "img2", source_type: "base64", source: tinyPngBase64, filename: "batch-ref.png", caption: "Batch img", tags: ["moody", "minimal"] },
      { op: "connect_cards", from_card_id: "c1", to_card_id: "img2" },
    ],
  });
  check(
    "batch_edit atomically imports images and creates section, cards and connections",
    batch.applied === 5 && batch.createdIds?.length === 4 && batch.connectionsAdded === 1,
    JSON.stringify(batch)
  );

  const arranged = await tool("arrange_cards", {
    board_id: board.board_id,
    card_ids: [addedImg.card.id, batch.createdIds[1], batch.createdIds[2], batch.createdIds[3]],
    layout: "masonry",
    columns: 2,
    gap: 20,
    origin_x: 100,
    origin_y: 100,
    wrap_section: { title: "Curated Grid", color: "#E4DFEC" },
  });
  check(
    "arrange_cards lays out cards in masonry and wraps a section",
    arranged.arranged === 4 && typeof arranged.sectionId === "string" && arranged.sectionId.startsWith("section_"),
    JSON.stringify(arranged)
  );

  const canvasView = await toolRaw("view_board", {
    board_id: board.board_id,
    mode: "canvas",
    max_width: 800,
  });
  check(
    "view_board canvas returns image overview and numbered legend",
    canvasView.image?.type === "image" &&
      canvasView.image.data.length > 100 &&
      Array.isArray(canvasView.data?.legend) &&
      canvasView.data.legend.length >= 4,
    `legend=${canvasView.data?.legend?.length} mime=${canvasView.image?.mimeType}`
  );

  const sheetView = await toolRaw("view_board", {
    board_id: board.board_id,
    mode: "contact_sheet",
    max_width: 800,
  });
  check(
    "view_board contact_sheet returns visual tile sheet",
    sheetView.image?.type === "image" &&
      sheetView.data?.legend?.some((entry) => entry.cardId === addedImg.card.id),
    `legend=${sheetView.data?.legend?.length}`
  );

  const nestedLinked = await tool("create_board", {
    title: "Linked child",
    parent_id: board.board_id,
    link_on_parent: true,
  });
  check(
    "create_board link_on_parent places a board card on parent",
    typeof nestedLinked.parentCardId === "string" && nestedLinked.parentCardId.startsWith("board_"),
    JSON.stringify(nestedLinked)
  );

  const fewImagesRefs = await toolRaw("search_references", {
    source: "local",
    similar_to_board_id: board.board_id,
    similar_to_card_ids: [addedImg.card.id, batch.createdIds[3]],
    include_contact_sheet: true,
  });
  check(
    "search_references blends few-images vibe seed",
    Array.isArray(fewImagesRefs.data?.items) && fewImagesRefs.data?.seedCount === 2,
    JSON.stringify({ seedCount: fewImagesRefs.data?.seedCount, query: fewImagesRefs.data?.effectiveQuery })
  );

  const wholeBoardRefs = await toolRaw("search_references", {
    source: "local",
    similar_to_board_id: board.board_id,
    include_contact_sheet: false,
  });
  check(
    "search_references blends whole-board vibe seed without card IDs",
    Array.isArray(wholeBoardRefs.data?.items) && wholeBoardRefs.data?.seedCount >= 2,
    JSON.stringify({ seedCount: wholeBoardRefs.data?.seedCount, query: wholeBoardRefs.data?.effectiveQuery })
  );

  // Compact JSON, untitled borderless image height, batched add_images + inline arrange_cards,
  // batched multi-query search_references, and view_board card_ids subset.
  const rawBoardText = (await toolRaw("get_board", { board_id: board.board_id })).content.find((c) => c.type === "text")?.text || "";
  check("MCP responses emit compact single-line JSON", !rawBoardText.includes("\n"), `len=${rawBoardText.length}`);

  const untitledImg = await tool("add_image_card", {
    board_id: board.board_id,
    source_type: "base64",
    source: tinyPngBase64,
    width: 240,
  });
  check(
    "untitled image cards reserve no extra caption height",
    untitledImg.card?.w === 240 && untitledImg.card?.h === 240,
    `${untitledImg.card?.w}x${untitledImg.card?.h}`
  );

  const superBatch = await tool("batch_edit", {
    board_id: board.board_id,
    operations: [
      {
        op: "add_images",
        ref: "mood_sec",
        sources: [
          { source: `data:image/png;base64,${tinyPngBase64}`, ref: "bi1", tags: ["warm"] },
          { source: `data:image/png;base64,${tinyPngBase64}`, ref: "bi2", caption: "With cap" },
        ],
        width: 200,
        layout: "masonry",
        columns: 2,
        wrap_section: { title: "Bulk Mood", color: "#DDEBF7" },
      },
      { op: "create_card", ref: "bn1", type: "note", text: "Batch arranged note" },
      { op: "arrange_cards", card_ids: ["bi1", "bn1"], layout: "row", origin_x: 900, origin_y: 120 },
    ],
  });
  check(
    "batch_edit supports parallel add_images with layout/section and inline arrange_cards",
    superBatch.applied === 3 &&
      superBatch.createdIds?.length === 3 &&
      superBatch.sectionIds?.length === 1 &&
      superBatch.sectionIds[0].startsWith("section_"),
    JSON.stringify(superBatch)
  );

  const subsetView = await toolRaw("view_board", {
    board_id: board.board_id,
    mode: "contact_sheet",
    card_ids: [addedImg.card.id, untitledImg.card.id],
    max_width: 640,
  });
  check(
    "view_board card_ids filters contact sheet to specific cards",
    subsetView.image?.type === "image" &&
      subsetView.data?.shownCount === 2 &&
      subsetView.data?.legend?.length === 2,
    `shown=${subsetView.data?.shownCount} total=${subsetView.data?.totalCards}`
  );

  const batchedRefs = await toolRaw("search_references", {
    searches: [
      { label: "Warm", source: "local", similar_to_board_id: board.board_id, similar_to_card_id: addedImg.card.id, limit: 4 },
      { label: "Board", source: "local", similar_to_board_id: board.board_id, limit: 4 },
    ],
    include_contact_sheet: false,
  });
  check(
    "search_references batches multiple queries in one call",
    Array.isArray(batchedRefs.data?.groups) &&
      batchedRefs.data.groups.length === 2 &&
      batchedRefs.data.groups[0].label === "Warm" &&
      batchedRefs.data.groups[1].label === "Board",
    JSON.stringify(batchedRefs.data?.groups)
  );

  await tool("delete_board", { board_id: board.board_id });
  const afterDelete = await tool("list_boards", {});
  check("delete_board removes the board tree", !afterDelete.boards.some((row) => row.id === board.board_id || row.id === nested.board_id));

  const failed = await request("tools/call", { name: "get_board", arguments: { board_id: board.board_id } });
  check("missing board reports a tool error", failed.result?.isError === true);
} catch (error) {
  check("no unexpected errors", false, error.message);
} finally {
  proc.kill();
}

const failedChecks = results.filter((entry) => !entry.ok);
console.log(`\n${results.length - failedChecks.length}/${results.length} checks passed`);
if (stderr.length) console.log("server stderr:", stderr.join("").slice(0, 500));
process.exit(failedChecks.length ? 1 : 0);

