// MCP (Model Context Protocol) stdio server for Tonoboard.
//
// It shares the same SQLite database and asset folder as the desktop app, so an agent can inspect
// boards visually (via native MCP image blocks), search references, import images and reorganize
// layouts while the app is open (SQLite WAL allows concurrent readers/writers).
//
// Run it from any MCP client:
//
//   tonoboard-mcp.exe
//
// The database directory defaults to %APPDATA%\com.tonoboard.desktop and can be overridden with
// the TONOBOARD_DB_DIR (or legacy KHAOYU_BOARD_DB_DIR) environment variable.
//
// Transport: newline-delimited JSON-RPC 2.0 on stdin/stdout; logs go to stderr only.

use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tonoboard_lib::{
    delete_board_tree, list_board_meta, migrate_legacy_data_dir, open_db_at, read_doc, references,
    vision, write_doc, write_doc_checked, DB_FILE,
};

const CARD_TYPES: [&str; 17] = [
    "note", "heading", "link", "todo", "document", "comment", "table", "color", "sketch", "image",
    "audio", "video", "map", "file", "board", "column", "section",
];

enum ToolResponse {
    Json(Value),
    WithImage {
        image: vision::EncodedImage,
        data: Value,
    },
}

fn main() {
    let root = data_root();
    if std::env::var("TONOBOARD_DB_DIR").is_err() && std::env::var("KHAOYU_BOARD_DB_DIR").is_err() {
        if let Err(error) = migrate_legacy_data_dir(&root) {
            eprintln!("tonoboard-mcp: cannot migrate the data folder: {error}");
            std::process::exit(1);
        }
    }
    let conn = match open_db_at(&root) {
        Ok(conn) => conn,
        Err(error) => {
            eprintln!(
                "tonoboard-mcp: cannot open database at {}: {error}",
                root.display()
            );
            std::process::exit(1);
        }
    };
    let assets_dir = root.join("assets");
    eprintln!("tonoboard-mcp: serving {}", root.join(DB_FILE).display());

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(line) => line,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(value) => value,
            Err(error) => {
                let response = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {error}") }
                });
                let _ = writeln!(stdout, "{response}");
                let _ = stdout.flush();
                continue;
            }
        };
        let id = message.get("id").cloned();
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if id.is_none() {
            // Notification (for example notifications/initialized): no response.
            continue;
        }
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let response = match handle(&conn, &root, &assets_dir, &method, &params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32603, "message": error }
            }),
        };
        if writeln!(stdout, "{response}").is_err() {
            break;
        }
        let _ = stdout.flush();
    }
}

fn handle(
    conn: &Connection,
    root: &Path,
    assets_dir: &Path,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    match method {
        "initialize" => Ok(initialize_result(params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => call_tool(conn, root, assets_dir, params),
        "resources/list" => Ok(json!({ "resources": [] })),
        "prompts/list" => Ok(json!({ "prompts": [] })),
        "logging/setLevel" => Ok(json!({})),
        "shutdown" => Ok(json!({})),
        other => Err(format!("method not found: {other}")),
    }
}

fn initialize_result(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let supported = ["2024-11-05", "2025-03-26", "2025-06-18"];
    let version = if supported.contains(&requested) {
        requested
    } else {
        "2024-11-05"
    };
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "tonoboard", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "Local-first Tonoboard boards in SQLite with visual inspection and reference discovery. Minimize turns and tokens by batching: (1) Omit board_id (or pass 'active') on view_board/get_board/batch_edit/arrange_cards to target the user's open board without spending a turn on get_active_context. view_board returns the board image, numbered legend, selectedCardIds, and supports card_ids filtering for inspecting specific cards in one call. (2) Batch multiple reference searches into ONE search_references call via 'searches: [...]' (returns one combined numbered contact sheet). Defaults to Arette when configured. (3) Always use batch_edit for multi-card work: combine create_card, add_image_card, add_images (bulk parallel import + auto-layout + optional wrap_section), update_card, delete_card, connect_cards, and arrange_cards (with ref aliases or '$created') into ONE atomic call instead of calling single-card tools in a loop."
    })
}

fn call_tool(
    conn: &Connection,
    root: &Path,
    assets_dir: &Path,
    params: &Value,
) -> Result<Value, String> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or("missing tool name")?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match dispatch(conn, root, assets_dir, name, &args) {
        Ok(ToolResponse::Json(value)) => Ok(json!({
            "content": [{ "type": "text", "text": serde_json::to_string(&value).unwrap_or_default() }]
        })),
        Ok(ToolResponse::WithImage { image, data }) => Ok(json!({
            "content": [
                {
                    "type": "image",
                    "data": image.base64,
                    "mimeType": image.mime_type
                },
                {
                    "type": "text",
                    "text": serde_json::to_string(&data).unwrap_or_default()
                }
            ]
        })),
        Err(error) => Ok(json!({
            "content": [{ "type": "text", "text": error }],
            "isError": true
        })),
    }
}

fn dispatch(
    conn: &Connection,
    root: &Path,
    assets_dir: &Path,
    name: &str,
    args: &Value,
) -> Result<ToolResponse, String> {
    match name {
        "get_active_context" => tool_get_active_context(conn).map(ToolResponse::Json),
        "list_boards" => tool_list_boards(conn).map(ToolResponse::Json),
        "get_board" => tool_get_board(conn, args).map(ToolResponse::Json),
        "get_board_json" => tool_get_board_json(conn, args).map(ToolResponse::Json),
        "view_board" => tool_view_board(conn, assets_dir, args),
        "get_card" => tool_get_card(conn, args).map(ToolResponse::Json),
        "get_card_image" => tool_get_card_image(conn, assets_dir, args),
        "add_image_card" => tool_add_image_card(conn, assets_dir, args).map(ToolResponse::Json),
        "search_references" => tool_search_references(conn, root, assets_dir, args),
        "create_board" => tool_create_board(conn, args).map(ToolResponse::Json),
        "update_board" => tool_update_board(conn, args).map(ToolResponse::Json),
        "delete_board" => tool_delete_board(conn, args).map(ToolResponse::Json),
        "create_card" => tool_create_card(conn, args).map(ToolResponse::Json),
        "update_card" => tool_update_card(conn, args).map(ToolResponse::Json),
        "delete_card" => tool_delete_card(conn, args).map(ToolResponse::Json),
        "batch_edit" => tool_batch_edit(conn, root, assets_dir, args).map(ToolResponse::Json),
        "arrange_cards" => tool_arrange_cards(conn, args).map(ToolResponse::Json),
        "add_comment" => tool_add_comment(conn, args).map(ToolResponse::Json),
        "connect_cards" => tool_connect_cards(conn, args).map(ToolResponse::Json),
        "search" => tool_search(conn, args).map(ToolResponse::Json),
        "list_comments" => tool_list_comments(conn, args).map(ToolResponse::Json),
        other => Err(format!("unknown tool: {other}")),
    }
}

// ------------------------------------------------------------------ tools

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "get_active_context",
            "description": "Return the board and card(s) currently open and selected in the desktop app, plus configured local reference folders. Use this when the user refers to 'this board' or 'the image I selected'.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "list_boards",
            "description": "List every board as a tree: id, title, parentId, updatedAt, card count, archivedAt and trashedAt. Root boards (parentId null) are the projects shown on the home screen.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }),
        json!({
            "name": "get_board",
            "description": "Read one board with compact card geometry, type, tags, palette and summary per card, plus connections. Omit board_id (or pass 'active') to target the open board.",
            "inputSchema": {
                "type": "object",
                "properties": { "board_id": { "type": "string", "description": "Board ID, or omit / 'active' for the currently open board." } },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get_board_json",
            "description": "Return the raw board document JSON. Use it for backups or to inspect every card field. Omit board_id (or pass 'active') for the open board.",
            "inputSchema": {
                "type": "object",
                "properties": { "board_id": { "type": "string" } },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "view_board",
            "description": "Visually inspect a board (or a specific card_ids subset) in ONE call. Omit board_id (or pass 'active') to inspect the open board without calling get_active_context first. Returns an MCP image block with numbered #1..#N badges, compact legend (card_id, geometry, tags, palette), selectedCardIds and connectionCount. Use mode='contact_sheet' for high-legibility moodboard or subset inspection, or mode='canvas' (default) for spatial layout.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string", "description": "Board ID, or omit / 'active' for the currently open board." },
                    "mode": { "type": "string", "enum": ["canvas", "contact_sheet"] },
                    "card_ids": { "type": "array", "items": { "type": "string" }, "description": "Optional subset of card IDs to inspect together in one image instead of calling get_card_image repeatedly." },
                    "max_width": { "type": "integer", "minimum": 480, "maximum": 1800 }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get_card",
            "description": "Return one card with all of its fields.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "card_id": { "type": "string" }
                },
                "required": ["card_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "get_card_image",
            "description": "Return the full visual image of one card as a native MCP image block with palette/mood analysis. To inspect multiple cards at once, prefer view_board with card_ids and mode='contact_sheet'.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "card_id": { "type": "string" },
                    "max_px": { "type": "integer", "minimum": 64, "maximum": 2048 }
                },
                "required": ["card_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "add_image_card",
            "description": "Import one image (URL, local file path, base64, or Arette id like 'arette:...') and place it on a board. For adding 2+ images or combining with layout/sections, ALWAYS use batch_edit with op='add_images' instead.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "source_type": { "type": "string", "enum": ["url", "path", "base64", "arette"], "description": "Optional; auto-inferred from source when omitted." },
                    "source": { "type": "string" },
                    "filename": { "type": "string" },
                    "caption": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "source_url": { "type": "string" },
                    "arena_block_id": { "type": "integer" },
                    "arena_channel_slug": { "type": "string" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "width": { "type": "number" },
                    "parent_id": { "type": "string" },
                    "near_card_id": { "type": "string" }
                },
                "required": ["source"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "search_references",
            "description": "Discover visual references (defaults to Arette when configured; also supports local folders, Wallhaven, Pexels, Are.na v3, museum, Openverse). Supports single search OR up to 6 parallel batched searches in ONE call via 'searches: [...]' returning ONE combined numbered #1..#N contact sheet + compact metadata. Pass Arette ids directly to batch_edit op='add_images'.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "searches": {
                        "type": "array",
                        "maxItems": 6,
                        "description": "Batch up to 6 reference searches in ONE turn (runs in parallel and returns one combined numbered contact sheet). Each entry accepts label, query, source, similar_to_board_id, similar_to_card_id, similar_to_card_ids, kind, colours, avoid, look, variety, blend, exclude, limit.",
                        "items": { "type": "object" }
                    },
                    "query": { "type": "string" },
                    "source": { "type": "string", "enum": ["all", "similar", "arette", "local", "wallhaven", "pexels", "arena", "museum", "openverse"] },
                    "similar_to_board_id": { "type": "string" },
                    "similar_to_card_id": { "type": "string" },
                    "similar_to_card_ids": { "type": "array", "items": { "type": "string" } },
                    "arena_block_id": { "type": "integer" },
                    "arena_channel_slug": { "type": "string" },
                    "kind": { "type": "string", "description": "Filter Arette results by medium/kind (lowercase, e.g. photo, painting, drawing, poster)." },
                    "colours": { "type": "array", "items": { "type": "string" }, "description": "Filter Arette results by hex colour codes (e.g. [\"#3F5866\"])." },
                    "avoid": { "type": "string", "description": "Comma-separated terms to steer Arette results away from (e.g. \"people, text, neon\")." },
                    "look": { "type": "number", "minimum": 0, "maximum": 1 },
                    "variety": { "type": "number", "minimum": 0, "maximum": 1 },
                    "blend": { "type": "number", "minimum": 0, "maximum": 1 },
                    "exclude": { "type": "array", "items": { "type": "string" } },
                    "wait": { "type": "integer", "minimum": 0, "maximum": 60 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 24 },
                    "include_contact_sheet": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "create_board",
            "description": "Create a board. Omit parent_id for a new root project; pass parent_id to create a nested board inside a project. Set link_on_parent=true to also place a linked board card on the parent board.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "parent_id": { "type": "string" },
                    "link_on_parent": { "type": "boolean" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "update_board",
            "description": "Rename a board, change its grid settings, or archive/trash/restore it (archived/trashed set the timestamp; false clears it).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "title": { "type": "string" },
                    "grid": { "type": "integer" },
                    "show_grid": { "type": "boolean" },
                    "archived": { "type": "boolean" },
                    "trashed": { "type": "boolean" }
                },
                "required": ["board_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delete_board",
            "description": "Delete a board and every nested board inside it.",
            "inputSchema": {
                "type": "object",
                "properties": { "board_id": { "type": "string" } },
                "required": ["board_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "create_card",
            "description": "Create a card on a board (including note, heading, link, todo, document, comment, table, color, sketch, image, file, board, column, section). Pass common fields directly and any extra card fields via fields.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "type": { "type": "string", "enum": CARD_TYPES },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "width": { "type": "number" },
                    "height": { "type": "number" },
                    "parent_id": { "type": "string" },
                    "text": { "type": "string" },
                    "title": { "type": "string" },
                    "url": { "type": "string" },
                    "caption": { "type": "string" },
                    "color": { "type": "string" },
                    "section_color": { "type": "string" },
                    "tags": { "type": "array", "items": { "type": "string" } },
                    "query": { "type": "string" },
                    "target_board_id": { "type": "string" },
                    "items": { "type": "array", "items": { "type": "string" } },
                    "messages": { "type": "array", "items": { "type": "string" } },
                    "fields": { "type": "object" }
                },
                "required": ["board_id", "type"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "update_card",
            "description": "Merge fields into an existing card (for example text, title, caption, tags, x, y, w, h, customHeight, color, sectionColor, items, messages).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "card_id": { "type": "string" },
                    "fields": { "type": "object" }
                },
                "required": ["board_id", "card_id", "fields"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "delete_card",
            "description": "Delete a card. If it is a column its children are removed too.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "card_id": { "type": "string" }
                },
                "required": ["board_id", "card_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "batch_edit",
            "description": "PREFERRED write tool for 2+ actions: atomically apply up to 500 ops in ONE turn and ONE SQLite transaction. Omit board_id (or pass 'active') for the open board. Supported ops: 'create_card', 'add_image_card' (auto-infers source_type), 'add_images' (bulk parallel import of sources: ['arette:...', ...] or {source, caption?, tags?, ref?} with optional layout='masonry'|'grid'|'row'|'column', columns, gap, origin_x/y, near_card_id, wrap_section:{title,color}, ref), 'update_card', 'delete_card', 'connect_cards', and 'arrange_cards' (resolves ref aliases and '$created' + optional wrap_section and ref).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string", "description": "Board ID, or omit / 'active' for the currently open board." },
                    "operations": {
                        "type": "array",
                        "items": { "type": "object" }
                    }
                },
                "required": ["operations"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "arrange_cards",
            "description": "Arrange cards cleanly without overlap in a masonry, grid, row, or column layout, optionally wrapping them inside a colored section backdrop. Omit board_id (or pass 'active') for the open board. When combining with card creation or image import, use op='arrange_cards' or op='add_images' inside batch_edit instead.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "card_ids": { "type": "array", "items": { "type": "string" } },
                    "layout": { "type": "string", "enum": ["masonry", "grid", "row", "column"] },
                    "columns": { "type": "integer", "minimum": 1, "maximum": 12 },
                    "gap": { "type": "number", "minimum": 0, "maximum": 200 },
                    "origin_x": { "type": "number" },
                    "origin_y": { "type": "number" },
                    "wrap_section": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" },
                            "color": { "type": "string" }
                        },
                        "additionalProperties": false
                    }
                },
                "required": ["layout"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "add_comment",
            "description": "Append a message to a comment card.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "card_id": { "type": "string" },
                    "text": { "type": "string" },
                    "author": { "type": "string" }
                },
                "required": ["board_id", "card_id", "text"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "connect_cards",
            "description": "Draw a connection line between two cards on the same board.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "from_card_id": { "type": "string" },
                    "to_card_id": { "type": "string" }
                },
                "required": ["board_id", "from_card_id", "to_card_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "search",
            "description": "Search board titles, card text, captions and tags. Returns matching boards and cards with a snippet.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "board_id": { "type": "string" },
                    "limit": { "type": "integer" }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "list_comments",
            "description": "List comments from a board and optionally from its nested boards.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "board_id": { "type": "string" },
                    "include_nested": { "type": "boolean" }
                },
                "required": ["board_id"],
                "additionalProperties": false
            }
        }),
    ]
}

fn tool_get_active_context(conn: &Connection) -> Result<Value, String> {
    let ctx = references::get_active_context(conn)?;
    let folders = references::list_reference_folders(conn).unwrap_or_default();
    let mut board_title = None;
    let mut selected_cards: Vec<Value> = Vec::new();
    if let Some(board_id) = ctx.board_id.as_deref() {
        if let Ok(doc) = load_doc(conn, board_id) {
            board_title = doc.get("title").and_then(Value::as_str).map(String::from);
            for card_id in &ctx.selected_card_ids {
                if let Some(card) = find_card(&doc, card_id) {
                    selected_cards.push(json!({
                        "id": card.get("id"),
                        "type": card.get("type"),
                        "x": card.get("x"),
                        "y": card.get("y"),
                        "w": card.get("w"),
                        "h": card.get("h"),
                        "caption": card.get("caption"),
                        "title": card.get("title"),
                        "tags": card.get("tags").cloned().unwrap_or_else(|| json!([])),
                        "palette": card.get("palette").cloned().unwrap_or_else(|| json!([])),
                        "sourceUrl": card.get("sourceUrl"),
                        "arenaBlockId": card.get("arenaBlockId"),
                        "summary": card_summary(card),
                    }));
                }
            }
        }
    }
    Ok(json!({
        "activeBoardId": ctx.board_id,
        "activeBoardTitle": board_title,
        "selectedCardIds": ctx.selected_card_ids,
        "selectedCards": selected_cards,
        "updatedAt": ctx.updated_at,
        "referenceFolders": folders,
    }))
}

fn tool_list_boards(conn: &Connection) -> Result<Value, String> {
    let metas = list_board_meta(conn)?;
    let nested_count = |id: &str| {
        metas
            .iter()
            .filter(|m| m.parent_id.as_deref() == Some(id))
            .count()
    };
    let cards: Vec<Value> = metas
        .iter()
        .map(|meta| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM cards WHERE board_id = ?1",
                    rusqlite::params![meta.id],
                    |row| row.get(0),
                )
                .unwrap_or(0);
            json!({
                "id": meta.id,
                "title": meta.title,
                "parentId": meta.parent_id,
                "updatedAt": meta.updated_at,
                "archivedAt": meta.archived_at,
                "trashedAt": meta.trashed_at,
                "cards": count,
                "nestedBoards": nested_count(&meta.id),
            })
        })
        .collect();
    Ok(json!({ "boards": cards }))
}

fn compact_board_card(card: &Value) -> Value {
    let mut map = serde_json::Map::new();
    for key in ["id", "type", "x", "y", "w", "h", "z"] {
        if let Some(v) = card.get(key) {
            map.insert(key.into(), v.clone());
        }
    }
    if let Some(pid) = card.get("parentId").and_then(Value::as_str) {
        if !pid.is_empty() {
            map.insert("parentId".into(), json!(pid));
        }
    }
    if let Some(tags) = card.get("tags").and_then(Value::as_array) {
        if !tags.is_empty() {
            map.insert("tags".into(), Value::Array(tags.clone()));
        }
    }
    if let Some(palette) = card.get("palette").and_then(Value::as_array) {
        if !palette.is_empty() {
            map.insert("palette".into(), Value::Array(palette.clone()));
        }
    }
    map.insert("summary".into(), json!(card_summary(card)));
    Value::Object(map)
}

fn tool_get_board(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let doc = load_doc(conn, &board_id)?;
    let cards: Vec<Value> = doc
        .get("cards")
        .and_then(Value::as_array)
        .map(|cards| cards.iter().map(compact_board_card).collect())
        .unwrap_or_default();
    Ok(json!({
        "id": doc.get("id"),
        "title": doc.get("title"),
        "parentId": doc.get("parentId"),
        "updatedAt": doc.get("updatedAt"),
        "grid": doc.get("grid"),
        "showGrid": doc.get("showGrid"),
        "archivedAt": doc.get("archivedAt"),
        "trashedAt": doc.get("trashedAt"),
        "view": doc.get("view"),
        "cards": cards,
        "connections": doc.get("connections").cloned().unwrap_or_else(|| json!([])),
    }))
}

fn tool_get_board_json(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    load_doc(conn, &board_id)
}

fn tool_view_board(
    conn: &Connection,
    assets_dir: &Path,
    args: &Value,
) -> Result<ToolResponse, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let mode_str = args.get("mode").and_then(Value::as_str).unwrap_or("canvas");
    let mode = match mode_str {
        "contact_sheet" => vision::RenderMode::ContactSheet,
        "canvas" => vision::RenderMode::Canvas,
        other => return Err(format!("unsupported mode: {other}")),
    };
    let max_width = args
        .get("max_width")
        .and_then(Value::as_u64)
        .unwrap_or(1280)
        .clamp(480, 1800) as u32;
    let doc = load_doc(conn, &board_id)?;
    let total_cards = doc
        .get("cards")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let connection_count = doc
        .get("connections")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);

    let render_doc = if let Some(filter_ids) = args.get("card_ids").and_then(Value::as_array) {
        let wanted: Vec<&str> = filter_ids.iter().filter_map(Value::as_str).collect();
        if !wanted.is_empty() {
            let mut filtered = doc.clone();
            if let Some(cards) = doc.get("cards").and_then(Value::as_array) {
                let mut subset: Vec<Value> = Vec::with_capacity(wanted.len());
                for id in wanted {
                    if let Some(found) = cards
                        .iter()
                        .find(|c| c.get("id").and_then(Value::as_str) == Some(id))
                    {
                        subset.push(found.clone());
                    }
                }
                filtered["cards"] = Value::Array(subset);
            }
            filtered
        } else {
            doc.clone()
        }
    } else {
        doc.clone()
    };

    let (image, legend) = vision::render_board_overview(&render_doc, assets_dir, mode, max_width)?;
    let mut data_map = serde_json::Map::new();
    data_map.insert("boardId".into(), json!(board_id));
    if let Some(title) = doc.get("title") {
        data_map.insert("title".into(), title.clone());
    }
    data_map.insert("mode".into(), json!(mode_str));
    data_map.insert("imageWidth".into(), json!(image.width));
    data_map.insert("imageHeight".into(), json!(image.height));
    data_map.insert("shownCount".into(), json!(legend.len()));
    if total_cards != legend.len() {
        data_map.insert("totalCards".into(), json!(total_cards));
    }
    if connection_count > 0 {
        data_map.insert("connectionCount".into(), json!(connection_count));
    }
    if let Ok(ctx) = references::get_active_context(conn) {
        if ctx.board_id.as_deref() == Some(board_id.as_str()) && !ctx.selected_card_ids.is_empty() {
            data_map.insert("selectedCardIds".into(), json!(ctx.selected_card_ids));
        }
    }
    data_map.insert("legend".into(), json!(legend));
    Ok(ToolResponse::WithImage {
        image,
        data: Value::Object(data_map),
    })
}

fn tool_get_card(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let card_id = required_str(args, "card_id")?;
    let doc = load_doc(conn, &board_id)?;
    find_card(&doc, card_id)
        .cloned()
        .ok_or_else(|| format!("card not found: {card_id}"))
}

fn tool_get_card_image(
    conn: &Connection,
    assets_dir: &Path,
    args: &Value,
) -> Result<ToolResponse, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let card_id = required_str(args, "card_id")?;
    let max_px = args
        .get("max_px")
        .and_then(Value::as_u64)
        .unwrap_or(1024)
        .clamp(64, 2048) as u32;
    let doc = load_doc(conn, &board_id)?;
    let card = find_card(&doc, card_id).ok_or_else(|| format!("card not found: {card_id}"))?;
    let src = card
        .get("src")
        .or_else(|| card.get("headerImage"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "this card does not contain an image".to_string())?;

    let decoded = if src.starts_with("http://") || src.starts_with("https://") {
        let client = references::build_http_client(12)?;
        let (bytes, _) = references::fetch_remote_image_bytes(&client, src, 20 * 1024 * 1024)?;
        vision::decode_image_bytes(&bytes)?
    } else {
        let folders = references::list_reference_folders(conn).unwrap_or_default();
        let mut allowed: Vec<PathBuf> = vec![assets_dir.to_path_buf()];
        for folder in folders {
            allowed.push(PathBuf::from(folder));
        }
        let root_refs: Vec<&Path> = allowed.iter().map(PathBuf::as_path).collect();
        vision::load_image_source(src, &root_refs)?
    };
    let analysis = vision::analyze_dynamic_image(&decoded);
    let image = vision::encode_image_for_mcp(&decoded, max_px)?;
    let data = json!({
        "boardId": board_id,
        "cardId": card_id,
        "type": card.get("type"),
        "caption": card.get("caption"),
        "title": card.get("title"),
        "tags": card.get("tags").cloned().unwrap_or_else(|| json!([])),
        "sourceUrl": card.get("sourceUrl"),
        "arenaBlockId": card.get("arenaBlockId"),
        "arenaChannelSlug": card.get("arenaChannelSlug"),
        "dimensions": { "width": analysis.width, "height": analysis.height, "aspect": analysis.aspect },
        "palette": analysis.palette,
        "dominantHsl": analysis.dominant_hsl,
        "moodTags": analysis.mood_tags,
    });
    Ok(ToolResponse::WithImage { image, data })
}

fn build_image_card_from_imported(
    doc: &Value,
    args: &Value,
    imported: &references::ImportedImage,
) -> Value {
    let width = args
        .get("width")
        .and_then(Value::as_f64)
        .unwrap_or(280.0)
        .clamp(120.0, 1600.0);
    let aspect = imported.analysis.aspect.max(0.15);
    let caption = optional_str(args, "caption").unwrap_or_default();
    let caption_extra = if caption.trim().is_empty() { 0.0 } else { 24.0 };
    let height = (width / aspect).round().max(70.0) + caption_extra;

    let (x, y) = if args.get("x").and_then(Value::as_f64).is_some()
        || args.get("y").and_then(Value::as_f64).is_some()
    {
        (
            args.get("x").and_then(Value::as_f64).unwrap_or(120.0),
            args.get("y").and_then(Value::as_f64).unwrap_or(120.0),
        )
    } else if let Some(near_id) = args.get("near_card_id").and_then(Value::as_str) {
        free_spot_near(doc, Some(near_id), width, height)
    } else {
        free_spot_near(doc, None, width, height)
    };

    let parent = optional_str(args, "parent_id");
    let cards_ref = doc.get("cards").and_then(Value::as_array);
    let max_z = cards_ref
        .map(|cards| {
            cards
                .iter()
                .filter_map(|card| card.get("z").and_then(Value::as_f64))
                .fold(0.0, f64::max)
        })
        .unwrap_or(0.0);
    let order = parent
        .as_deref()
        .map(|pid| {
            cards_ref
                .map(|cards| {
                    cards
                        .iter()
                        .filter(|c| c.get("parentId").and_then(Value::as_str) == Some(pid))
                        .count()
                })
                .unwrap_or(0)
        })
        .unwrap_or(0);

    let mut card = json!({
        "id": format!("image_{}", uuid::Uuid::new_v4().simple()),
        "type": "image",
        "x": x.round(),
        "y": y.round(),
        "w": width.round(),
        "h": height.round(),
        "z": max_z + 1.0,
        "parentId": parent,
        "order": order,
        "src": imported.path,
        "aspect": imported.analysis.aspect,
        "caption": caption,
        "palette": imported.analysis.palette,
        "moodTags": imported.analysis.mood_tags,
    });
    if let Some(obj) = card.as_object_mut() {
        if let Some(tags) = args.get("tags").and_then(Value::as_array) {
            let clean: Vec<Value> = tags
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| json!(s))
                .collect();
            if !clean.is_empty() {
                obj.insert("tags".into(), json!(clean));
            }
        }
        if let Some(source_url) = optional_str(args, "source_url") {
            if !source_url.trim().is_empty() {
                obj.insert("sourceUrl".into(), json!(source_url.trim()));
            }
        }
        if let Some(block_id) = args.get("arena_block_id").and_then(Value::as_u64) {
            obj.insert("arenaBlockId".into(), json!(block_id));
        }
        if let Some(slug) = optional_str(args, "arena_channel_slug") {
            if !slug.trim().is_empty() {
                obj.insert("arenaChannelSlug".into(), json!(slug.trim()));
            }
        }
    }
    card
}

fn build_image_card_value(
    conn: &Connection,
    assets_dir: &Path,
    doc: &Value,
    args: &Value,
) -> Result<(Value, references::ImportedImage), String> {
    let source = required_str(args, "source")?;
    let source_type = infer_source_type(source, args.get("source_type").and_then(Value::as_str));
    let filename = optional_str(args, "filename");

    let imported = references::import_image_to_assets(
        conn,
        assets_dir,
        source_type,
        source,
        filename.as_deref(),
    )?;
    let card = build_image_card_from_imported(doc, args, &imported);
    Ok((card, imported))
}

fn tool_add_image_card(
    conn: &Connection,
    assets_dir: &Path,
    args: &Value,
) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let mut doc = load_doc(conn, &board_id)?;
    let (card, imported) = build_image_card_value(conn, assets_dir, &doc, args)?;
    let cards = doc
        .get_mut("cards")
        .and_then(Value::as_array_mut)
        .ok_or("board has no cards array")?;
    cards.push(card.clone());
    save_doc(conn, &mut doc)?;

    Ok(json!({
        "board_id": board_id,
        "card": card,
        "analysis": {
            "width": imported.analysis.width,
            "height": imported.analysis.height,
            "aspect": imported.analysis.aspect,
            "palette": imported.analysis.palette,
            "moodTags": imported.analysis.mood_tags,
        }
    }))
}

fn default_reference_source(conn: &Connection, has_visual_seed: bool) -> Option<String> {
    let cfg = references::get_arette_config(conn);
    if cfg.token_configured || cfg.url != "http://127.0.0.1:8790" {
        return Some("arette".to_string());
    }
    has_visual_seed.then(|| "similar".to_string())
}

fn build_reference_query(
    conn: &Connection,
    args: &Value,
    default_limit: usize,
) -> references::ReferenceQuery {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(default_limit as u64)
        .clamp(1, 24) as usize;
    let seed_card_ids: Vec<String> = args
        .get("similar_to_card_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let seed_board_id = optional_board_id(conn, args, "similar_to_board_id");
    let has_visual_seed = seed_board_id.is_some()
        || args.get("similar_to_card_id").is_some()
        || !seed_card_ids.is_empty()
        || args.get("arena_block_id").is_some();

    references::ReferenceQuery {
        query: optional_str(args, "query"),
        source: optional_str(args, "source")
            .or_else(|| default_reference_source(conn, has_visual_seed)),
        seed_board_id,
        seed_card_id: optional_str(args, "similar_to_card_id"),
        seed_card_ids,
        arena_block_id: args.get("arena_block_id").and_then(Value::as_u64),
        arena_channel_slug: optional_str(args, "arena_channel_slug"),
        kind: optional_str(args, "kind"),
        colours: args
            .get("colours")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default(),
        avoid: optional_str(args, "avoid"),
        look: args.get("look").and_then(Value::as_f64).map(|v| v as f32),
        variety: args
            .get("variety")
            .and_then(Value::as_f64)
            .map(|v| v as f32),
        blend: args.get("blend").and_then(Value::as_f64).map(|v| v as f32),
        exclude: args
            .get("exclude")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default(),
        wait: args.get("wait").and_then(Value::as_u64).map(|v| v as u32),
        limit: Some(limit),
        ..Default::default()
    }
}

fn compact_reference_item(
    index: usize,
    item: &references::ReferenceItem,
    group: Option<&str>,
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("index".into(), json!(index));
    if let Some(g) = group.filter(|s| !s.is_empty()) {
        map.insert("group".into(), json!(g));
    }
    map.insert("id".into(), json!(item.id));
    map.insert("source".into(), json!(item.source));
    if !item.title.trim().is_empty() {
        map.insert("title".into(), json!(item.title));
    }
    // For Arette items, `id` ("arette:...") imports full-res directly; omit redundant URL to save tokens.
    if item.source != "arette" && !item.image_url.trim().is_empty() {
        map.insert("imageUrl".into(), json!(item.image_url));
    }
    if let Some(ref url) = item.source_url {
        if !url.trim().is_empty() {
            map.insert("sourceUrl".into(), json!(url));
        }
    }
    if let Some(ref creator) = item.creator {
        if !creator.trim().is_empty() {
            map.insert("creator".into(), json!(creator));
        }
    }
    if let Some(w) = item.width {
        map.insert("width".into(), json!(w));
    }
    if let Some(h) = item.height {
        map.insert("height".into(), json!(h));
    }
    if let Some(aspect) = item.aspect {
        map.insert("aspect".into(), json!(aspect));
    }
    if let Some(sim) = item.similarity {
        map.insert("similarity".into(), json!(sim));
    }
    if let Some(bid) = item.arena_block_id {
        map.insert("arenaBlockId".into(), json!(bid));
    }
    if let Some(ref slug) = item.arena_channel_slug {
        map.insert("arenaChannelSlug".into(), json!(slug));
    }
    if let Some(ref ch) = item.arena_channel_title {
        map.insert("arenaChannelTitle".into(), json!(ch));
    }
    if !item.tags.is_empty() {
        map.insert("tags".into(), json!(item.tags));
    }
    if let Some(ref acc) = item.accent_color {
        map.insert("accentColor".into(), json!(acc));
    }
    if !item.colours.is_empty() {
        map.insert("colours".into(), json!(item.colours));
    }
    if let Some(ref lp) = item.local_path {
        map.insert("localPath".into(), json!(lp));
    }
    Value::Object(map)
}

type SheetTile = (usize, Option<image::DynamicImage>, Option<String>);

fn load_thumbs_parallel(
    items: &[references::ReferenceItem],
    assets_dir: &Path,
    ref_folders: &[String],
) -> Result<Vec<SheetTile>, String> {
    let client = references::build_http_client(8)?;
    let mut allowed_roots = vec![assets_dir.to_path_buf()];
    for folder in ref_folders {
        allowed_roots.push(PathBuf::from(folder));
    }
    let workers = items.len().clamp(1, 6);
    let chunk_size = items.len().div_ceil(workers);
    let mut indexed_results: Vec<(usize, Option<image::DynamicImage>, Option<String>)> =
        Vec::with_capacity(items.len());
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (chunk_idx, chunk) in items.chunks(chunk_size).enumerate() {
            let start = chunk_idx * chunk_size;
            let client_ref = &client;
            let roots_ref = &allowed_roots;
            handles.push(scope.spawn(move || {
                chunk
                    .iter()
                    .enumerate()
                    .map(|(offset, item)| {
                        let thumb =
                            references::load_reference_thumbnail(client_ref, item, roots_ref);
                        (start + offset + 1, thumb, item.accent_color.clone())
                    })
                    .collect::<Vec<_>>()
            }));
        }
        for handle in handles {
            if let Ok(mut part) = handle.join() {
                indexed_results.append(&mut part);
            }
        }
    });
    indexed_results.sort_by_key(|(idx, _, _)| *idx);
    Ok(indexed_results)
}

fn tool_search_references(
    conn: &Connection,
    root: &Path,
    assets_dir: &Path,
    args: &Value,
) -> Result<ToolResponse, String> {
    let include_sheet = args
        .get("include_contact_sheet")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    // Batched multi-query path: run up to 6 searches in parallel and return ONE combined sheet.
    if let Some(searches) = args.get("searches").and_then(Value::as_array) {
        if searches.is_empty() {
            return Err("searches array must not be empty".into());
        }
        if searches.len() > 6 {
            return Err("search_references supports at most 6 batched searches per call".into());
        }
        let default_sub_limit = (24 / searches.len()).clamp(4, 8);
        let prepared: Vec<(String, references::ReferenceQuery)> = searches
            .iter()
            .enumerate()
            .map(|(idx, entry)| {
                let label = entry
                    .get("label")
                    .and_then(Value::as_str)
                    .or_else(|| entry.get("query").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| format!("group_{}", idx + 1));
                (label, build_reference_query(conn, entry, default_sub_limit))
            })
            .collect();

        let sub_results: Vec<(String, Result<references::ReferenceSearchResult, String>)> =
            std::thread::scope(|scope| {
                let handles: Vec<_> = prepared
                    .into_iter()
                    .map(|(label, req)| {
                        scope.spawn(move || {
                            let res = open_worker_conn(root).and_then(|worker_conn| {
                                references::search_references(&worker_conn, assets_dir, &req)
                            });
                            (label, res)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| {
                            ("error".into(), Err("search worker panicked".into()))
                        })
                    })
                    .collect()
            });

        let mut all_items: Vec<references::ReferenceItem> = Vec::new();
        let mut numbered: Vec<Value> = Vec::new();
        let mut groups: Vec<Value> = Vec::new();
        for (label, res) in sub_results {
            match res {
                Ok(found) => {
                    let start_index = numbered.len() + 1;
                    let count = found.items.len();
                    for item in found.items {
                        let idx = numbered.len() + 1;
                        numbered.push(compact_reference_item(idx, &item, Some(&label)));
                        all_items.push(item);
                    }
                    let mut g = serde_json::Map::new();
                    g.insert("label".into(), json!(label));
                    if !found.effective_query.is_empty() {
                        g.insert("query".into(), json!(found.effective_query));
                    }
                    g.insert("count".into(), json!(count));
                    if count > 0 {
                        g.insert("startIndex".into(), json!(start_index));
                        g.insert("endIndex".into(), json!(start_index + count - 1));
                    }
                    if !found.warnings.is_empty() {
                        g.insert("warnings".into(), json!(found.warnings));
                    }
                    groups.push(Value::Object(g));
                }
                Err(err) => {
                    groups.push(json!({ "label": label, "count": 0, "error": err }));
                }
            }
        }

        let payload = json!({
            "groups": groups,
            "count": numbered.len(),
            "items": numbered,
        });
        if include_sheet && !all_items.is_empty() {
            let folders = references::list_reference_folders(conn).unwrap_or_default();
            let tiles = load_thumbs_parallel(&all_items, assets_dir, &folders)?;
            let sheet = vision::render_reference_contact_sheet(&tiles, 1200)?;
            return Ok(ToolResponse::WithImage {
                image: sheet,
                data: payload,
            });
        }
        return Ok(ToolResponse::Json(payload));
    }

    let req = build_reference_query(conn, args, 12);
    let result = references::search_references(conn, assets_dir, &req)?;
    let numbered: Vec<Value> = result
        .items
        .iter()
        .enumerate()
        .map(|(i, item)| compact_reference_item(i + 1, item, None))
        .collect();

    let mut payload_map = serde_json::Map::new();
    payload_map.insert("effectiveQuery".into(), json!(result.effective_query));
    payload_map.insert("sourcesUsed".into(), json!(result.sources_used));
    if !result.warnings.is_empty() {
        payload_map.insert("warnings".into(), json!(result.warnings));
    }
    payload_map.insert("seedCount".into(), json!(result.seed_count));
    if let Some(ref analysis) = result.seed_analysis {
        if !analysis.palette.is_empty() {
            payload_map.insert("seedPalette".into(), json!(analysis.palette));
        }
        if !analysis.mood_tags.is_empty() {
            payload_map.insert("seedMoodTags".into(), json!(analysis.mood_tags));
        }
    }
    payload_map.insert("count".into(), json!(numbered.len()));
    payload_map.insert("items".into(), Value::Array(numbered));
    let payload = Value::Object(payload_map);

    if include_sheet && !result.items.is_empty() {
        let folders = references::list_reference_folders(conn).unwrap_or_default();
        let tiles = load_thumbs_parallel(&result.items, assets_dir, &folders)?;
        let sheet = vision::render_reference_contact_sheet(&tiles, 1080)?;
        return Ok(ToolResponse::WithImage {
            image: sheet,
            data: payload,
        });
    }

    Ok(ToolResponse::Json(payload))
}

fn tool_create_board(conn: &Connection, args: &Value) -> Result<Value, String> {
    let title = optional_str(args, "title").unwrap_or_else(|| "Untitled project".to_string());
    let parent = optional_str(args, "parent_id");
    let link_on_parent = args
        .get("link_on_parent")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(parent_id) = parent.as_deref() {
        let _parent_doc = load_doc(conn, parent_id)?;
    }
    let doc = json!({
        "id": board_id(),
        "title": title,
        "parentId": parent,
        "createdAt": now_ms(),
        "updatedAt": now_ms(),
        "view": { "x": 0, "y": 0, "zoom": 1 },
        "grid": 24,
        "showGrid": true,
        "cards": [],
        "connections": [],
    });
    write_doc(conn, &doc)?;
    let id = doc
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut parent_card_id = None;
    if link_on_parent {
        if let Some(parent_id) = parent.as_deref() {
            let mut parent_doc = load_doc(conn, parent_id)?;
            let (x, y) = free_spot_near(&parent_doc, None, 260.0, 180.0);
            let card_args = json!({
                "x": x,
                "y": y,
                "title": doc.get("title"),
                "target_board_id": &id,
            });
            let card = new_card(&parent_doc, "board", &card_args)?;
            parent_card_id = card.get("id").and_then(Value::as_str).map(String::from);
            if let Some(cards) = parent_doc.get_mut("cards").and_then(Value::as_array_mut) {
                cards.push(card);
            }
            save_doc(conn, &mut parent_doc)?;
        }
    }

    Ok(json!({
        "board_id": id,
        "title": doc.get("title"),
        "parentId": doc.get("parentId"),
        "parentCardId": parent_card_id,
    }))
}

fn tool_update_board(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = required_str(args, "board_id")?;
    let mut doc = load_doc(conn, board_id)?;
    let base_updated_at = doc.get("updatedAt").and_then(Value::as_i64);
    {
        let object = doc
            .as_object_mut()
            .ok_or("board document is not an object")?;
        if let Some(title) = args.get("title").and_then(Value::as_str) {
            object.insert("title".into(), json!(title));
        }
        if let Some(grid) = args.get("grid").and_then(Value::as_i64) {
            object.insert("grid".into(), json!(grid));
        }
        if let Some(show) = args.get("show_grid").and_then(Value::as_bool) {
            object.insert("showGrid".into(), json!(show));
        }
        if let Some(archived) = args.get("archived").and_then(Value::as_bool) {
            object.insert(
                "archivedAt".into(),
                if archived {
                    json!(now_ms())
                } else {
                    Value::Null
                },
            );
        }
        if let Some(trashed) = args.get("trashed").and_then(Value::as_bool) {
            object.insert(
                "trashedAt".into(),
                if trashed {
                    json!(now_ms())
                } else {
                    Value::Null
                },
            );
        }
        object.insert("updatedAt".into(), json!(now_ms()));
    }
    write_doc_checked(conn, &doc, base_updated_at)?;
    Ok(json!({ "board_id": board_id, "updated": true }))
}

fn tool_delete_board(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = required_str(args, "board_id")?;
    delete_board_tree(conn, board_id)?;
    Ok(json!({ "board_id": board_id, "deleted": true }))
}

fn tool_create_card(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let card_type = required_str(args, "type")?;
    if !CARD_TYPES.contains(&card_type) {
        return Err(format!("unsupported card type: {card_type}"));
    }
    let mut doc = load_doc(conn, &board_id)?;
    let mut card = new_card(&doc, card_type, args)?;
    if let Some(fields) = args.get("fields").and_then(Value::as_object) {
        for (key, value) in fields {
            if key == "id" || key == "type" {
                continue;
            }
            card[key] = value.clone();
        }
    }
    let cards = doc
        .get_mut("cards")
        .and_then(Value::as_array_mut)
        .ok_or("board has no cards array")?;
    cards.push(card.clone());
    save_doc(conn, &mut doc)?;
    Ok(json!({ "board_id": board_id, "card": card }))
}

fn tool_update_card(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let card_id = required_str(args, "card_id")?;
    let fields = args
        .get("fields")
        .and_then(Value::as_object)
        .ok_or("fields object required")?;
    let mut doc = load_doc(conn, &board_id)?;
    let card =
        find_card_mut(&mut doc, card_id).ok_or_else(|| format!("card not found: {card_id}"))?;
    for (key, value) in fields {
        if key == "id" || key == "type" {
            continue;
        }
        card[key] = value.clone();
    }
    let updated = card.clone();
    save_doc(conn, &mut doc)?;
    Ok(json!({ "board_id": board_id, "card": updated }))
}

fn delete_card_in_doc(doc: &mut Value, card_id: &str) -> Result<(), String> {
    let mut remove: HashSet<String> = HashSet::new();
    remove.insert(card_id.to_string());
    {
        let cards = doc
            .get_mut("cards")
            .and_then(Value::as_array_mut)
            .ok_or("board has no cards array")?;
        loop {
            let mut added = false;
            for card in cards.iter() {
                let id = card.get("id").and_then(Value::as_str).unwrap_or("");
                let parent = card.get("parentId").and_then(Value::as_str).unwrap_or("");
                if !id.is_empty() && remove.contains(parent) && !remove.contains(id) {
                    remove.insert(id.to_string());
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
        let before = cards.len();
        cards.retain(|card| {
            let id = card.get("id").and_then(Value::as_str).unwrap_or("");
            !remove.contains(id)
        });
        if cards.len() == before {
            return Err(format!("card not found: {card_id}"));
        }
    }
    if let Some(connections) = doc.get_mut("connections").and_then(Value::as_array_mut) {
        connections.retain(|connection| {
            let from = connection.get("from").and_then(Value::as_str).unwrap_or("");
            let to = connection.get("to").and_then(Value::as_str).unwrap_or("");
            !remove.contains(from) && !remove.contains(to)
        });
    }
    Ok(())
}

fn tool_delete_card(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let card_id = required_str(args, "card_id")?;
    let mut doc = load_doc(conn, &board_id)?;
    delete_card_in_doc(&mut doc, card_id)?;
    save_doc(conn, &mut doc)?;
    Ok(json!({ "board_id": board_id, "card_id": card_id, "deleted": true }))
}

struct ArrangeOutcome {
    arranged: usize,
    bounds: Value,
    section_id: Option<String>,
}

fn apply_arrange_cards_in_doc(
    doc: &mut Value,
    args: &Value,
    explicit_ids: Option<Vec<String>>,
    ref_map: Option<&HashMap<String, String>>,
    created_so_far: Option<&[String]>,
) -> Result<ArrangeOutcome, String> {
    let layout = required_str(args, "layout")?;
    let gap = args
        .get("gap")
        .and_then(Value::as_f64)
        .unwrap_or(20.0)
        .clamp(0.0, 200.0);

    let target_ids: Vec<String> = if let Some(ids) = explicit_ids {
        ids
    } else if let Some(arr) = args.get("card_ids").and_then(Value::as_array) {
        let mut out = Vec::new();
        for raw in arr.iter().filter_map(Value::as_str) {
            if raw == "$created" {
                if let Some(created) = created_so_far {
                    for cid in created {
                        let is_section = find_card(doc, cid)
                            .and_then(|c| c.get("type"))
                            .and_then(Value::as_str)
                            == Some("section");
                        if !is_section && !out.contains(cid) {
                            out.push(cid.clone());
                        }
                    }
                }
            } else {
                let resolved = ref_map
                    .and_then(|m| m.get(raw))
                    .cloned()
                    .unwrap_or_else(|| raw.to_string());
                if !out.contains(&resolved) {
                    out.push(resolved);
                }
            }
        }
        out
    } else {
        doc.get("cards")
            .and_then(Value::as_array)
            .map(|cards| {
                cards
                    .iter()
                    .filter(|c| {
                        let t = c.get("type").and_then(Value::as_str).unwrap_or("");
                        let has_parent = c
                            .get("parentId")
                            .and_then(Value::as_str)
                            .map(|s| !s.is_empty())
                            .unwrap_or(false);
                        t != "section" && !has_parent
                    })
                    .filter_map(|c| c.get("id").and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };

    if target_ids.is_empty() {
        return Err("no cards to arrange".into());
    }

    let mut metrics: Vec<(String, f64, f64, f64, f64)> = Vec::new();
    for id in &target_ids {
        let card = find_card(doc, id).ok_or_else(|| format!("card not found: {id}"))?;
        let x = card.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let y = card.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        let w = card
            .get("w")
            .and_then(Value::as_f64)
            .unwrap_or(260.0)
            .max(80.0);
        let h = card
            .get("h")
            .and_then(Value::as_f64)
            .unwrap_or(180.0)
            .max(44.0);
        metrics.push((id.clone(), x, y, w, h));
    }

    let origin_x = args
        .get("origin_x")
        .and_then(Value::as_f64)
        .unwrap_or_else(|| metrics.iter().map(|m| m.1).fold(f64::INFINITY, f64::min));
    let origin_y = args
        .get("origin_y")
        .and_then(Value::as_f64)
        .unwrap_or_else(|| metrics.iter().map(|m| m.2).fold(f64::INFINITY, f64::min));

    let cols = args
        .get("columns")
        .and_then(Value::as_u64)
        .unwrap_or(match metrics.len() {
            1..=2 => metrics.len() as u64,
            3..=6 => 3,
            _ => 4,
        })
        .clamp(1, 12) as usize;

    let mut placements: Vec<(String, f64, f64, f64, f64)> = Vec::with_capacity(metrics.len());
    match layout {
        "masonry" => {
            let col_w = metrics
                .iter()
                .map(|m| m.3)
                .fold(0.0f64, f64::max)
                .max(160.0);
            let mut col_y = vec![origin_y; cols];
            for (id, _, _, w, h) in &metrics {
                let (best_col, &y) = col_y
                    .iter()
                    .enumerate()
                    .min_by(|a, b| a.1.total_cmp(b.1))
                    .unwrap_or((0, &origin_y));
                let x = origin_x + (best_col as f64) * (col_w + gap);
                placements.push((id.clone(), x.round(), y.round(), *w, *h));
                col_y[best_col] = y + h + gap;
            }
        }
        "grid" => {
            let col_w = metrics
                .iter()
                .map(|m| m.3)
                .fold(0.0f64, f64::max)
                .max(160.0);
            let mut row_y = origin_y;
            for chunk in metrics.chunks(cols) {
                let row_h = chunk.iter().map(|m| m.4).fold(0.0f64, f64::max);
                for (col_idx, (id, _, _, w, h)) in chunk.iter().enumerate() {
                    let x = origin_x + (col_idx as f64) * (col_w + gap);
                    placements.push((id.clone(), x.round(), row_y.round(), *w, *h));
                }
                row_y += row_h + gap;
            }
        }
        "row" => {
            let mut cursor_x = origin_x;
            for (id, _, _, w, h) in &metrics {
                placements.push((id.clone(), cursor_x.round(), origin_y.round(), *w, *h));
                cursor_x += w + gap;
            }
        }
        "column" => {
            let mut cursor_y = origin_y;
            for (id, _, _, w, h) in &metrics {
                placements.push((id.clone(), origin_x.round(), cursor_y.round(), *w, *h));
                cursor_y += h + gap;
            }
        }
        other => return Err(format!("unsupported layout: {other}")),
    }

    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (id, x, y, w, h) in &placements {
        if let Some(card) = find_card_mut(doc, id) {
            card["x"] = json!(*x);
            card["y"] = json!(*y);
            card["parentId"] = Value::Null;
        }
        min_x = min_x.min(*x);
        min_y = min_y.min(*y);
        max_x = max_x.max(*x + *w);
        max_y = max_y.max(*y + *h);
    }

    let mut section_id = None;
    if let Some(wrap) = args.get("wrap_section").and_then(Value::as_object) {
        let pad = 24.0;
        let header = 48.0;
        let title = wrap
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Section");
        let color = wrap
            .get("color")
            .and_then(Value::as_str)
            .unwrap_or("#DDEBF7");
        let sec = json!({
            "id": format!("section_{}", uuid::Uuid::new_v4().simple()),
            "type": "section",
            "x": (min_x - pad).round(),
            "y": (min_y - header).round(),
            "w": ((max_x - min_x) + pad * 2.0).max(260.0).round(),
            "h": ((max_y - min_y) + header + pad).max(160.0).round(),
            "z": 1.0,
            "parentId": Value::Null,
            "order": 0,
            "title": title,
            "sectionColor": color,
        });
        section_id = sec.get("id").and_then(Value::as_str).map(String::from);
        if let Some(cards) = doc.get_mut("cards").and_then(Value::as_array_mut) {
            cards.push(sec);
        }
    }

    Ok(ArrangeOutcome {
        arranged: placements.len(),
        bounds: json!({ "x": min_x, "y": min_y, "w": max_x - min_x, "h": max_y - min_y }),
        section_id,
    })
}

fn tool_batch_edit(
    conn: &Connection,
    root: &Path,
    assets_dir: &Path,
    args: &Value,
) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let operations = args
        .get("operations")
        .and_then(Value::as_array)
        .ok_or("operations array required")?;
    if operations.is_empty() {
        return Err("operations array must not be empty".into());
    }
    if operations.len() > 500 {
        return Err("batch_edit supports at most 500 operations per call".into());
    }

    let mut doc = load_doc(conn, &board_id)?;
    let mut ref_map: HashMap<String, String> = HashMap::new();
    let mut created_ids: Vec<String> = Vec::new();
    let mut updated_ids: Vec<String> = Vec::new();
    let mut deleted_ids: Vec<String> = Vec::new();
    let mut section_ids: Vec<String> = Vec::new();
    let mut connections_added = 0usize;

    let resolve_id = |raw: &str, map: &HashMap<String, String>| -> String {
        map.get(raw).cloned().unwrap_or_else(|| raw.to_string())
    };

    for (idx, op) in operations.iter().enumerate() {
        let kind = op
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("operation #{idx} missing 'op'"))?;
        match kind {
            "add_image_card" => {
                let mut resolved_op = op.clone();
                if let Some(pid) = op.get("parent_id").and_then(Value::as_str) {
                    resolved_op["parent_id"] = json!(resolve_id(pid, &ref_map));
                }
                if let Some(near) = op.get("near_card_id").and_then(Value::as_str) {
                    resolved_op["near_card_id"] = json!(resolve_id(near, &ref_map));
                }
                let (card, _imported) =
                    build_image_card_value(conn, assets_dir, &doc, &resolved_op)
                        .map_err(|e| format!("operation #{idx}: {e}"))?;
                let new_id = card
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(alias) = op.get("ref").and_then(Value::as_str) {
                    ref_map.insert(alias.to_string(), new_id.clone());
                }
                let cards = doc
                    .get_mut("cards")
                    .and_then(Value::as_array_mut)
                    .ok_or("board has no cards array")?;
                cards.push(card);
                created_ids.push(new_id);
            }
            "add_images" => {
                let sources = op.get("sources").and_then(Value::as_array).ok_or_else(|| {
                    format!("operation #{idx}: add_images requires 'sources' array")
                })?;
                if sources.is_empty() {
                    return Err(format!("operation #{idx}: sources array must not be empty"));
                }
                if sources.len() > 60 {
                    return Err(format!(
                        "operation #{idx}: add_images supports at most 60 sources per op"
                    ));
                }
                let default_width = op.get("width").and_then(Value::as_f64);
                let default_tags = op.get("tags").cloned();
                let default_parent = op
                    .get("parent_id")
                    .and_then(Value::as_str)
                    .map(|p| resolve_id(p, &ref_map));
                let default_near = op
                    .get("near_card_id")
                    .and_then(Value::as_str)
                    .map(|n| resolve_id(n, &ref_map));

                // Prepare normalized specs so network/disk imports can run in parallel.
                let mut specs: Vec<(usize, String, String, Option<String>, Value)> =
                    Vec::with_capacity(sources.len());
                for (s_idx, entry) in sources.iter().enumerate() {
                    let mut item_args = if let Some(s) = entry.as_str() {
                        json!({ "source": s })
                    } else if entry.is_object() {
                        entry.clone()
                    } else {
                        return Err(format!(
                            "operation #{idx} source #{s_idx}: expected string or object"
                        ));
                    };
                    let src = item_args
                        .get("source")
                        .and_then(Value::as_str)
                        .ok_or_else(|| format!("operation #{idx} source #{s_idx}: missing source"))?
                        .to_string();
                    let st = infer_source_type(
                        &src,
                        item_args.get("source_type").and_then(Value::as_str),
                    )
                    .to_string();
                    let fname = optional_str(&item_args, "filename");
                    if item_args.get("width").is_none() {
                        if let Some(w) = default_width {
                            item_args["width"] = json!(w);
                        }
                    }
                    if item_args.get("tags").is_none() {
                        if let Some(ref tags) = default_tags {
                            item_args["tags"] = tags.clone();
                        }
                    }
                    if item_args.get("parent_id").is_none() {
                        if let Some(ref pid) = default_parent {
                            item_args["parent_id"] = json!(pid);
                        }
                    } else if let Some(pid) = item_args.get("parent_id").and_then(Value::as_str) {
                        item_args["parent_id"] = json!(resolve_id(pid, &ref_map));
                    }
                    if item_args.get("near_card_id").is_none() {
                        if let Some(ref nid) = default_near {
                            item_args["near_card_id"] = json!(nid);
                        }
                    }
                    specs.push((s_idx, st, src, fname, item_args));
                }

                // Import images concurrently across up to 6 worker threads.
                let workers = specs.len().clamp(1, 6);
                let chunk_size = specs.len().div_ceil(workers);
                let mut imported_list: Vec<(
                    usize,
                    Result<references::ImportedImage, String>,
                    Value,
                )> = Vec::with_capacity(specs.len());
                std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    for chunk in specs.chunks(chunk_size) {
                        let owned_chunk = chunk.to_vec();
                        handles.push(scope.spawn(move || {
                            let worker_conn = open_worker_conn(root);
                            owned_chunk
                                .into_iter()
                                .map(|(s_idx, st, src, fname, item_args)| {
                                    let res = match &worker_conn {
                                        Ok(c) => references::import_image_to_assets(
                                            c,
                                            assets_dir,
                                            &st,
                                            &src,
                                            fname.as_deref(),
                                        ),
                                        Err(e) => Err(e.clone()),
                                    };
                                    (s_idx, res, item_args)
                                })
                                .collect::<Vec<_>>()
                        }));
                    }
                    for handle in handles {
                        if let Ok(mut part) = handle.join() {
                            imported_list.append(&mut part);
                        }
                    }
                });
                imported_list.sort_by_key(|(s_idx, _, _)| *s_idx);

                // Compute a non-overlapping block origin before adding these images if layout is requested.
                let want_layout = op.get("layout").and_then(Value::as_str).is_some();
                let auto_origin = if want_layout
                    && op.get("origin_x").and_then(Value::as_f64).is_none()
                    && op.get("origin_y").and_then(Value::as_f64).is_none()
                {
                    let (fx, fy) = free_spot_near(
                        &doc,
                        default_near.as_deref(),
                        default_width.unwrap_or(280.0),
                        240.0,
                    );
                    Some((fx, fy))
                } else {
                    None
                };

                let mut batch_img_ids: Vec<String> = Vec::with_capacity(imported_list.len());
                for (s_idx, res, item_args) in imported_list {
                    let imported =
                        res.map_err(|e| format!("operation #{idx} source #{s_idx}: {e}"))?;
                    let card = build_image_card_from_imported(&doc, &item_args, &imported);
                    let new_id = card
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if let Some(alias) = item_args.get("ref").and_then(Value::as_str) {
                        ref_map.insert(alias.to_string(), new_id.clone());
                    }
                    let cards = doc
                        .get_mut("cards")
                        .and_then(Value::as_array_mut)
                        .ok_or("board has no cards array")?;
                    cards.push(card);
                    created_ids.push(new_id.clone());
                    batch_img_ids.push(new_id);
                }

                if want_layout {
                    let mut arrange_args = op.clone();
                    if let Some((ox, oy)) = auto_origin {
                        arrange_args["origin_x"] = json!(ox);
                        arrange_args["origin_y"] = json!(oy);
                    }
                    let outcome = apply_arrange_cards_in_doc(
                        &mut doc,
                        &arrange_args,
                        Some(batch_img_ids),
                        Some(&ref_map),
                        Some(&created_ids),
                    )
                    .map_err(|e| format!("operation #{idx}: {e}"))?;
                    if let Some(sec_id) = outcome.section_id {
                        if let Some(alias) = op.get("ref").and_then(Value::as_str) {
                            ref_map.insert(alias.to_string(), sec_id.clone());
                        }
                        section_ids.push(sec_id);
                    }
                }
            }
            "create_card" => {
                let card_type = op
                    .get("type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("operation #{idx}: missing card type"))?;
                if !CARD_TYPES.contains(&card_type) {
                    return Err(format!(
                        "operation #{idx}: unsupported card type {card_type}"
                    ));
                }
                let mut resolved_op = op.clone();
                if let Some(pid) = op.get("parent_id").and_then(Value::as_str) {
                    resolved_op["parent_id"] = json!(resolve_id(pid, &ref_map));
                }
                let mut card = new_card(&doc, card_type, &resolved_op)?;
                if let Some(fields) = op.get("fields").and_then(Value::as_object) {
                    for (key, value) in fields {
                        if key == "id" || key == "type" {
                            continue;
                        }
                        card[key] = value.clone();
                    }
                }
                let new_id = card
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(alias) = op.get("ref").and_then(Value::as_str) {
                    ref_map.insert(alias.to_string(), new_id.clone());
                }
                let cards = doc
                    .get_mut("cards")
                    .and_then(Value::as_array_mut)
                    .ok_or("board has no cards array")?;
                cards.push(card);
                created_ids.push(new_id);
            }
            "update_card" => {
                let raw_id = op
                    .get("card_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("operation #{idx}: missing card_id"))?;
                let card_id = resolve_id(raw_id, &ref_map);
                let fields = op
                    .get("fields")
                    .and_then(Value::as_object)
                    .ok_or_else(|| format!("operation #{idx}: missing fields object"))?;
                let card = find_card_mut(&mut doc, &card_id)
                    .ok_or_else(|| format!("operation #{idx}: card not found: {card_id}"))?;
                for (key, value) in fields {
                    if key == "id" || key == "type" {
                        continue;
                    }
                    card[key] = value.clone();
                }
                updated_ids.push(card_id);
            }
            "delete_card" => {
                let raw_id = op
                    .get("card_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("operation #{idx}: missing card_id"))?;
                let card_id = resolve_id(raw_id, &ref_map);
                delete_card_in_doc(&mut doc, &card_id)?;
                deleted_ids.push(card_id);
            }
            "connect_cards" => {
                let raw_from = op
                    .get("from_card_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("operation #{idx}: missing from_card_id"))?;
                let raw_to = op
                    .get("to_card_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("operation #{idx}: missing to_card_id"))?;
                let from = resolve_id(raw_from, &ref_map);
                let to = resolve_id(raw_to, &ref_map);
                if find_card(&doc, &from).is_none() || find_card(&doc, &to).is_none() {
                    return Err(format!("operation #{idx}: both cards must exist"));
                }
                if !doc.get("connections").map(Value::is_array).unwrap_or(false) {
                    doc["connections"] = json!([]);
                }
                if let Some(conns) = doc.get_mut("connections").and_then(Value::as_array_mut) {
                    conns.push(json!({
                        "id": format!("conn_{}", uuid::Uuid::new_v4().simple()),
                        "from": from,
                        "to": to,
                    }));
                    connections_added += 1;
                }
            }
            "arrange_cards" => {
                let outcome = apply_arrange_cards_in_doc(
                    &mut doc,
                    op,
                    None,
                    Some(&ref_map),
                    Some(&created_ids),
                )
                .map_err(|e| format!("operation #{idx}: {e}"))?;
                if let Some(sec_id) = outcome.section_id {
                    if let Some(alias) = op.get("ref").and_then(Value::as_str) {
                        ref_map.insert(alias.to_string(), sec_id.clone());
                    }
                    section_ids.push(sec_id);
                }
            }
            other => return Err(format!("operation #{idx}: unsupported op '{other}'")),
        }
    }

    save_doc(conn, &mut doc)?;
    let mut out = serde_json::Map::new();
    out.insert("boardId".into(), json!(board_id));
    out.insert("applied".into(), json!(operations.len()));
    out.insert("createdIds".into(), json!(created_ids));
    if !updated_ids.is_empty() {
        out.insert("updatedIds".into(), json!(updated_ids));
    }
    if !deleted_ids.is_empty() {
        out.insert("deletedIds".into(), json!(deleted_ids));
    }
    if !section_ids.is_empty() {
        out.insert("sectionIds".into(), json!(section_ids));
    }
    out.insert("connectionsAdded".into(), json!(connections_added));
    Ok(Value::Object(out))
}

fn tool_arrange_cards(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let layout = required_str(args, "layout")?;
    let mut doc = load_doc(conn, &board_id)?;
    let outcome = apply_arrange_cards_in_doc(&mut doc, args, None, None, None)?;
    save_doc(conn, &mut doc)?;
    Ok(json!({
        "boardId": board_id,
        "layout": layout,
        "arranged": outcome.arranged,
        "bounds": outcome.bounds,
        "sectionId": outcome.section_id,
    }))
}

fn tool_add_comment(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let card_id = required_str(args, "card_id")?;
    let text = required_str(args, "text")?;
    let author = optional_str(args, "author").unwrap_or_else(|| "You".to_string());
    let mut doc = load_doc(conn, &board_id)?;
    let card =
        find_card_mut(&mut doc, card_id).ok_or_else(|| format!("card not found: {card_id}"))?;
    if card.get("type").and_then(Value::as_str) != Some("comment") {
        return Err("add_comment only works on comment cards".into());
    }
    let message = json!({
        "id": format!("m_{}", uuid::Uuid::new_v4().simple()),
        "author": author,
        "text": text,
        "done": false,
        "ts": now_ms(),
    });
    if !card.get("messages").map(Value::is_array).unwrap_or(false) {
        card["messages"] = json!([]);
    }
    if let Some(messages) = card.get_mut("messages").and_then(Value::as_array_mut) {
        messages.push(message.clone());
    }
    save_doc(conn, &mut doc)?;
    Ok(json!({ "board_id": board_id, "card_id": card_id, "message": message }))
}

fn tool_connect_cards(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let from = required_str(args, "from_card_id")?;
    let to = required_str(args, "to_card_id")?;
    let mut doc = load_doc(conn, &board_id)?;
    if find_card(&doc, from).is_none() || find_card(&doc, to).is_none() {
        return Err("both cards must exist on the board".into());
    }
    let connection = json!({
        "id": format!("conn_{}", uuid::Uuid::new_v4().simple()),
        "from": from,
        "to": to,
    });
    if !doc.get("connections").map(Value::is_array).unwrap_or(false) {
        doc["connections"] = json!([]);
    }
    if let Some(connections) = doc.get_mut("connections").and_then(Value::as_array_mut) {
        connections.push(connection.clone());
    }
    save_doc(conn, &mut doc)?;
    Ok(json!({ "board_id": board_id, "connection": connection }))
}

fn tool_search(conn: &Connection, args: &Value) -> Result<Value, String> {
    let query = required_str(args, "query")?.to_lowercase();
    let board_filter = optional_str(args, "board_id");
    let limit = args
        .get("limit")
        .and_then(Value::as_i64)
        .unwrap_or(20)
        .clamp(1, 100) as usize;
    let metas = list_board_meta(conn)?;
    let mut results: Vec<Value> = Vec::new();
    for meta in &metas {
        if let Some(board_id) = board_filter.as_deref() {
            if meta.id != board_id {
                continue;
            }
        }
        if results.len() >= limit {
            break;
        }
        let doc = match load_doc(conn, &meta.id) {
            Ok(doc) => doc,
            Err(_) => continue,
        };
        if meta.title.to_lowercase().contains(&query) {
            results.push(json!({
                "kind": "board",
                "boardId": meta.id,
                "boardTitle": meta.title,
                "snippet": meta.title,
            }));
        }
        if let Some(cards) = doc.get("cards").and_then(Value::as_array) {
            for card in cards {
                if results.len() >= limit {
                    break;
                }
                for text in card_texts(card) {
                    if text.to_lowercase().contains(&query) {
                        results.push(json!({
                            "kind": "card",
                            "boardId": meta.id,
                            "boardTitle": meta.title,
                            "cardId": card.get("id"),
                            "type": card.get("type"),
                            "snippet": snippet(&text, &query),
                        }));
                        break;
                    }
                }
            }
        }
    }
    Ok(json!({ "query": query, "results": results }))
}

fn tool_list_comments(conn: &Connection, args: &Value) -> Result<Value, String> {
    let board_id = resolve_board_id(conn, args, "board_id")?;
    let include_nested = args
        .get("include_nested")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let metas = list_board_meta(conn)?;
    let mut board_ids = vec![board_id.clone()];
    if include_nested {
        let mut index = 0;
        while index < board_ids.len() {
            let current = board_ids[index].clone();
            for meta in &metas {
                if meta.parent_id.as_deref() == Some(current.as_str())
                    && !board_ids.contains(&meta.id)
                {
                    board_ids.push(meta.id.clone());
                }
            }
            index += 1;
        }
    }
    let mut comments: Vec<Value> = Vec::new();
    for id in &board_ids {
        let meta = metas.iter().find(|meta| &meta.id == id);
        let doc = match load_doc(conn, id) {
            Ok(doc) => doc,
            Err(_) => continue,
        };
        if let Some(cards) = doc.get("cards").and_then(Value::as_array) {
            for card in cards {
                if card.get("type").and_then(Value::as_str) != Some("comment") {
                    continue;
                }
                if let Some(messages) = card.get("messages").and_then(Value::as_array) {
                    for message in messages {
                        comments.push(json!({
                            "boardId": id,
                            "boardTitle": meta.map(|meta| meta.title.clone()).unwrap_or_default(),
                            "cardId": card.get("id"),
                            "author": message.get("author").cloned().unwrap_or_else(|| json!("You")),
                            "text": message.get("text"),
                            "ts": message.get("ts"),
                        }));
                    }
                }
            }
        }
    }
    comments.sort_by_key(|comment| -(comment.get("ts").and_then(Value::as_i64).unwrap_or(0)));
    Ok(json!({ "boardId": board_id, "comments": comments }))
}

// ------------------------------------------------------------------ helpers

fn free_spot_near(doc: &Value, near_card_id: Option<&str>, w: f64, h: f64) -> (f64, f64) {
    let cards = doc
        .get("cards")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let pad = 20.0;
    let overlaps = |x: f64, y: f64| -> bool {
        cards.iter().any(|card| {
            if card.get("type").and_then(Value::as_str) == Some("section") {
                return false;
            }
            let cx = card.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let cy = card.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let cw = card.get("w").and_then(Value::as_f64).unwrap_or(260.0);
            let ch = card.get("h").and_then(Value::as_f64).unwrap_or(120.0);
            x < cx + cw + pad && x + w + pad > cx && y < cy + ch + pad && y + h + pad > cy
        })
    };

    let (base_x, base_y) = near_card_id
        .and_then(|id| find_card(doc, id))
        .map(|card| {
            let cx = card.get("x").and_then(Value::as_f64).unwrap_or(120.0);
            let cy = card.get("y").and_then(Value::as_f64).unwrap_or(120.0);
            let cw = card.get("w").and_then(Value::as_f64).unwrap_or(260.0);
            (cx + cw + 24.0, cy)
        })
        .unwrap_or_else(|| {
            if cards.is_empty() {
                (120.0, 120.0)
            } else {
                let max_x = cards
                    .iter()
                    .filter(|c| c.get("type").and_then(Value::as_str) != Some("section"))
                    .map(|c| {
                        c.get("x").and_then(Value::as_f64).unwrap_or(0.0)
                            + c.get("w").and_then(Value::as_f64).unwrap_or(260.0)
                    })
                    .fold(120.0, f64::max);
                let min_y = cards
                    .iter()
                    .filter(|c| c.get("type").and_then(Value::as_str) != Some("section"))
                    .map(|c| c.get("y").and_then(Value::as_f64).unwrap_or(120.0))
                    .fold(f64::INFINITY, f64::min);
                (max_x + 28.0, if min_y.is_finite() { min_y } else { 120.0 })
            }
        });

    if !overlaps(base_x, base_y) {
        return (base_x, base_y);
    }
    let step_x = w + 24.0;
    let step_y = h + 24.0;
    for ring in 1..=8 {
        let r = ring as f64;
        for (dx, dy) in [
            (r, 0.0),
            (0.0, r),
            (r, r),
            (-r, 0.0),
            (0.0, -r),
            (-r, r),
            (r, -r),
        ] {
            let cx = base_x + dx * step_x;
            let cy = base_y + dy * step_y;
            if !overlaps(cx, cy) {
                return (cx, cy);
            }
        }
    }
    (base_x + 32.0, base_y + 32.0)
}

fn data_root() -> PathBuf {
    if let Ok(dir) = std::env::var("TONOBOARD_DB_DIR") {
        return PathBuf::from(dir);
    }
    if let Ok(dir) = std::env::var("KHAOYU_BOARD_DB_DIR") {
        return PathBuf::from(dir);
    }
    // Match the platform app-data directory Tauri uses for the desktop app, so the MCP server opens
    // the same database on every OS.
    if cfg!(target_os = "windows") {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("com.tonoboard.desktop");
        }
    }
    if cfg!(target_os = "macos") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join("Library/Application Support/com.tonoboard.desktop");
        }
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("com.tonoboard.desktop");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local/share/com.tonoboard.desktop");
    }
    PathBuf::from(".").join("com.tonoboard.desktop")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn board_id() -> String {
    format!("b_{}", uuid::Uuid::new_v4().simple())
}

fn open_worker_conn(root: &Path) -> Result<Connection, String> {
    let conn = Connection::open(root.join(DB_FILE)).map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    Ok(conn)
}

fn resolve_board_id(conn: &Connection, args: &Value, key: &str) -> Result<String, String> {
    if let Some(raw) = args.get(key).and_then(Value::as_str).map(str::trim) {
        if !raw.is_empty() && !raw.eq_ignore_ascii_case("active") {
            return Ok(raw.to_string());
        }
    }
    references::get_active_context(conn)?
        .board_id
        .ok_or_else(|| "no active board; pass board_id or call list_boards".into())
}

fn optional_board_id(conn: &Connection, args: &Value, key: &str) -> Option<String> {
    let raw = args.get(key).and_then(Value::as_str).map(str::trim)?;
    if raw.is_empty() {
        return None;
    }
    if raw.eq_ignore_ascii_case("active") {
        return references::get_active_context(conn).ok()?.board_id;
    }
    Some(raw.to_string())
}

fn infer_source_type<'a>(source: &str, explicit: Option<&'a str>) -> &'a str {
    if let Some(s) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return s;
    }
    let trimmed = source.trim();
    if trimmed.starts_with("arette:") {
        "arette"
    } else if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        "url"
    } else if trimmed.starts_with("data:") {
        "base64"
    } else {
        "path"
    }
}

fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing required string parameter: {key}"))
}

fn optional_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(|value| value.to_string())
}

fn load_doc(conn: &Connection, board_id: &str) -> Result<Value, String> {
    match read_doc(conn, board_id)? {
        Some(raw) => {
            serde_json::from_str(&raw).map_err(|error| format!("invalid board JSON: {error}"))
        }
        None => Err(format!("board not found: {board_id}")),
    }
}

fn save_doc(conn: &Connection, doc: &mut Value) -> Result<(), String> {
    let base_updated_at = doc.get("updatedAt").and_then(Value::as_i64);
    if let Some(object) = doc.as_object_mut() {
        object.insert("updatedAt".into(), json!(now_ms()));
    }
    write_doc_checked(conn, &*doc, base_updated_at).map(|_| ())
}

fn find_card<'a>(doc: &'a Value, card_id: &str) -> Option<&'a Value> {
    doc.get("cards")
        .and_then(Value::as_array)
        .and_then(|cards| {
            cards
                .iter()
                .find(|card| card.get("id").and_then(Value::as_str) == Some(card_id))
        })
}

fn find_card_mut<'a>(doc: &'a mut Value, card_id: &str) -> Option<&'a mut Value> {
    doc.get_mut("cards")
        .and_then(Value::as_array_mut)
        .and_then(|cards| {
            cards
                .iter_mut()
                .find(|card| card.get("id").and_then(Value::as_str) == Some(card_id))
        })
}

fn card_size(card_type: &str) -> (f64, f64) {
    match card_type {
        "note" => (260.0, 70.0),
        "heading" => (300.0, 70.0),
        "link" => (260.0, 70.0),
        "todo" => (260.0, 70.0),
        "document" => (260.0, 70.0),
        "comment" => (280.0, 70.0),
        "table" => (340.0, 70.0),
        "color" => (260.0, 224.0),
        "sketch" => (260.0, 190.0),
        "image" => (260.0, 210.0),
        "audio" => (280.0, 70.0),
        "video" => (300.0, 190.0),
        "map" => (280.0, 170.0),
        "file" => (260.0, 70.0),
        "board" => (260.0, 70.0),
        "column" => (280.0, 220.0),
        "section" => (620.0, 420.0),
        _ => (260.0, 70.0),
    }
}

fn card_defaults(card_type: &str) -> Value {
    match card_type {
        "note" => json!({ "text": "" }),
        "heading" => json!({ "text": "Heading" }),
        "link" => json!({ "url": "", "title": "" }),
        "todo" => json!({ "title": "", "items": [] }),
        "document" => json!({ "title": "Document", "text": "" }),
        "comment" => json!({ "messages": [] }),
        "table" => json!({ "cells": [["", "", ""], ["", "", ""], ["", "", ""]] }),
        "color" => json!({ "color": "#B262C0", "name": "Amethyst" }),
        "sketch" => json!({ "strokes": [] }),
        "image" => json!({ "src": "", "caption": "" }),
        "audio" => json!({ "url": "", "name": "" }),
        "video" => json!({ "url": "" }),
        "map" => json!({ "query": "" }),
        "file" => json!({ "name": "", "path": "" }),
        "board" => json!({ "boardId": "", "title": "Board" }),
        "column" => json!({ "title": "Column" }),
        "section" => json!({ "title": "Section", "sectionColor": "#F8D7DA" }),
        _ => json!({}),
    }
}

fn new_card(doc: &Value, card_type: &str, args: &Value) -> Result<Value, String> {
    let (default_w, default_h) = card_size(card_type);
    let cards = doc.get("cards").and_then(Value::as_array);
    let count = cards.map(|cards| cards.len()).unwrap_or(0);
    let offset = (count % 8) as f64 * 24.0;
    let x = args
        .get("x")
        .and_then(Value::as_f64)
        .unwrap_or(80.0 + offset);
    let y = args
        .get("y")
        .and_then(Value::as_f64)
        .unwrap_or(120.0 + offset);
    let w = args
        .get("width")
        .and_then(Value::as_f64)
        .unwrap_or(default_w);
    let h = args
        .get("height")
        .and_then(Value::as_f64)
        .unwrap_or(default_h);
    let parent = optional_str(args, "parent_id");
    let order = parent
        .as_deref()
        .map(|parent_id| {
            cards
                .map(|cards| {
                    cards
                        .iter()
                        .filter(|card| {
                            card.get("parentId").and_then(Value::as_str) == Some(parent_id)
                        })
                        .count()
                })
                .unwrap_or(0)
        })
        .unwrap_or(0);
    let max_z = cards
        .map(|cards| {
            cards
                .iter()
                .filter_map(|card| card.get("z").and_then(Value::as_f64))
                .fold(0.0, f64::max)
        })
        .unwrap_or(0.0);
    let card_id = format!("{}_{}", card_type, uuid::Uuid::new_v4().simple());

    let mut card = json!({
        "id": card_id,
        "type": card_type,
        "x": x,
        "y": y,
        "w": w,
        "h": h,
        "z": if card_type == "section" { 1.0 } else { max_z + 1.0 },
        "parentId": parent,
        "order": order,
    });
    if let Some(object) = card.as_object_mut() {
        if let Some(defaults) = card_defaults(card_type).as_object() {
            for (key, value) in defaults {
                object.insert(key.clone(), value.clone());
            }
        }
        for key in ["text", "title", "url", "caption", "color", "query"] {
            if let Some(value) = args.get(key).and_then(Value::as_str) {
                if key == "title"
                    && card_type != "link"
                    && card_type != "todo"
                    && card_type != "document"
                    && card_type != "board"
                    && card_type != "column"
                    && card_type != "section"
                {
                    continue;
                }
                object.insert(key.into(), json!(value));
            }
        }
        if let Some(sec_color) = args
            .get("section_color")
            .or_else(|| args.get("sectionColor"))
            .and_then(Value::as_str)
        {
            object.insert("sectionColor".into(), json!(sec_color));
        }
        if let Some(tags) = args.get("tags").and_then(Value::as_array) {
            let clean: Vec<Value> = tags
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| json!(s))
                .collect();
            if !clean.is_empty() {
                object.insert("tags".into(), json!(clean));
            }
        }
        if let Some(target) = args.get("target_board_id").and_then(Value::as_str) {
            object.insert("boardId".into(), json!(target));
        }
        if let Some(items) = args.get("items").and_then(Value::as_array) {
            let items: Vec<Value> = items
                .iter()
                .filter_map(Value::as_str)
                .map(|text| {
                    json!({
                        "id": format!("i_{}", uuid::Uuid::new_v4().simple()),
                        "text": text,
                        "done": false,
                    })
                })
                .collect();
            object.insert("items".into(), json!(items));
        }
        if let Some(messages) = args.get("messages").and_then(Value::as_array) {
            let messages: Vec<Value> = messages
                .iter()
                .filter_map(Value::as_str)
                .map(|text| {
                    json!({
                        "id": format!("m_{}", uuid::Uuid::new_v4().simple()),
                        "author": "MCP",
                        "text": text,
                        "done": false,
                        "ts": now_ms(),
                    })
                })
                .collect();
            object.insert("messages".into(), json!(messages));
        }
    }
    Ok(card)
}

fn card_summary(card: &Value) -> String {
    let card_type = card.get("type").and_then(Value::as_str).unwrap_or("");
    let text_of = |key: &str| card.get(key).and_then(Value::as_str).unwrap_or("");
    match card_type {
        "note" | "heading" | "document" => truncate(text_of("text"), 140),
        "link" => format!("{} {}", text_of("title"), text_of("url"))
            .trim()
            .to_string(),
        "todo" => {
            let items = card.get("items").and_then(Value::as_array);
            let total = items.map(|items| items.len()).unwrap_or(0);
            let done = items
                .map(|items| {
                    items
                        .iter()
                        .filter(|item| item.get("done").and_then(Value::as_bool).unwrap_or(false))
                        .count()
                })
                .unwrap_or(0);
            let first = items
                .and_then(|items| items.first())
                .and_then(|item| item.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            format!(
                "{} ({done}/{total} done){}{}",
                text_of("title"),
                if first.is_empty() { "" } else { ": " },
                truncate(first, 80)
            )
        }
        "comment" => {
            let count = card
                .get("messages")
                .and_then(Value::as_array)
                .map(|m| m.len())
                .unwrap_or(0);
            let last = card
                .get("messages")
                .and_then(Value::as_array)
                .and_then(|messages| messages.last())
                .and_then(|message| message.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            format!(
                "{count} message(s){}",
                if last.is_empty() {
                    String::new()
                } else {
                    format!(": {}", truncate(last, 100))
                }
            )
        }
        "table" => {
            let rows = card
                .get("cells")
                .and_then(Value::as_array)
                .map(|r| r.len())
                .unwrap_or(0);
            let cols = card
                .get("cells")
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .and_then(Value::as_array)
                .map(|cols| cols.len())
                .unwrap_or(0);
            format!("{rows}x{cols} table")
        }
        "color" => format!("{} {}", text_of("color"), text_of("name"))
            .trim()
            .to_string(),
        "sketch" => format!(
            "{} stroke(s)",
            card.get("strokes")
                .and_then(Value::as_array)
                .map(|s| s.len())
                .unwrap_or(0)
        ),
        "image" => format!("{} {}", text_of("caption"), text_of("src"))
            .trim()
            .to_string(),
        "board" => format!("board {} ({})", text_of("title"), text_of("boardId"))
            .trim()
            .to_string(),
        "column" => format!("column {}", text_of("title")).trim().to_string(),
        "section" => format!("section {} {}", text_of("title"), text_of("sectionColor"))
            .trim()
            .to_string(),
        "file" => format!("file {}", text_of("name")).trim().to_string(),
        _ => format!("{} {}", card_type, text_of("title"))
            .trim()
            .to_string(),
    }
}

fn card_texts(card: &Value) -> Vec<String> {
    let mut texts: Vec<String> = Vec::new();
    for key in ["text", "title", "url", "caption", "name", "query"] {
        if let Some(value) = card.get(key).and_then(Value::as_str) {
            if !value.is_empty() {
                texts.push(value.to_string());
            }
        }
    }
    if let Some(tags) = card.get("tags").and_then(Value::as_array) {
        for tag in tags {
            if let Some(text) = tag.as_str() {
                if !text.is_empty() {
                    texts.push(text.to_string());
                }
            }
        }
    }
    if let Some(items) = card.get("items").and_then(Value::as_array) {
        for item in items {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                texts.push(text.to_string());
            }
        }
    }
    if let Some(messages) = card.get("messages").and_then(Value::as_array) {
        for message in messages {
            if let Some(text) = message.get("text").and_then(Value::as_str) {
                texts.push(text.to_string());
            }
        }
    }
    if let Some(cells) = card.get("cells").and_then(Value::as_array) {
        for row in cells {
            if let Some(row) = row.as_array() {
                for cell in row {
                    if let Some(text) = cell.as_str() {
                        if !text.is_empty() {
                            texts.push(text.to_string());
                        }
                    }
                }
            }
        }
    }
    texts
}

fn truncate(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        text.to_string()
    } else {
        format!("{}\u{2026}", chars[..max].iter().collect::<String>())
    }
}

fn snippet(text: &str, query: &str) -> String {
    let lower = text.to_lowercase();
    if let Some(index) = lower.find(query) {
        let chars: Vec<char> = text.chars().collect();
        let before = lower[..index].chars().count();
        let start = before.saturating_sub(40);
        let end = (before + query.chars().count() + 60).min(chars.len());
        let slice: String = chars[start..end].iter().collect();
        format!("\u{2026}{slice}\u{2026}")
    } else {
        truncate(text, 120)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_keep_unicode_and_never_emit_mojibake() {
        let text = "Important note: résumé project and 日本語テキスト";
        let result = snippet(text, "résumé");
        assert!(
            result.contains("résumé"),
            "snippet lost the match: {result}"
        );
        assert!(!result.contains('â'), "snippet contains mojibake: {result}");
        assert!(result.starts_with('\u{2026}') && result.ends_with('\u{2026}'));
    }

    #[test]
    fn truncate_counts_characters_not_bytes() {
        let result = truncate("日本語テキスト", 3);
        assert!(result.starts_with("日本語"));
        assert!(result.ends_with('\u{2026}'));
    }
}
