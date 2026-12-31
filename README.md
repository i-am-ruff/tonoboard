# Tonoboard

A local-first visual moodboard, reference, and notes workspace for desktop and local web. Tonoboard
runs as a native Tauri v2 + Rust desktop app (or local Node browser host), stores every board and
asset in a local SQLite database, integrates with the **Arette** visual similarity engine, and
ships a 21-tool MCP server (`tonoboard-mcp`) for AI agents.

*Tonoboard is an independent fork based on [Khaoyu Board](https://github.com/dezuhan/khaoyu-board),
licensed under `AGPL-3.0-only`. See [ATTRIBUTION.md](ATTRIBUTION.md).*

## Downloads

Version 0.1.1 all-in-one installers (available on the [GitHub Releases](https://github.com/i-am-ruff/tonoboard/releases/latest) page — every installer includes **both Tonoboard and `tonoboard-mcp`**):

- **Windows (recommended):** `Tonoboard_0.1.1_x64-setup.exe` (NSIS) or `Tonoboard_0.1.1_x64_en-US.msi`
- **macOS (universal):** `Tonoboard_0.1.1_universal.dmg`
- **Linux:** `Tonoboard_0.1.1_amd64.AppImage`, `Tonoboard_0.1.1_amd64.deb`, `Tonoboard-0.1.1-1.x86_64.rpm`, or `Tonoboard_0.1.1_amd64.flatpak`
- **Verification:** `SHA256SUMS.txt` is attached to every release.

![Tonoboard workspace in dark mode](shots/board-dark.png)

## Highlights

- **Pro creative workspace** — unified 46 px header with cascading `[Logo ▾]` menu, Photoshop/AE-style
  1-col/2-col left tool dock with click-and-hold/right-click sub-tool flyouts, lifted dark charcoal
  surface (`#131417`), and softened dot grid.
- **Direct manipulation** — 4-corner resize handles, floating contextual action bar above selected
  cards (`Replace`, `Crop`, `Similar`, rich-text formatting, lock/duplicate/delete), and clickable
  zoom presets (`50%`–`200%`, `Shift+1` Fit, `Shift+2` Zoom to selection).
- **Functional color swatches** — monospace `HEX`/`RGB`/`CMYK` one-click copy, drag a swatch onto
  any Note or Section to tint it live, and automatic WCAG contrast ratio when selecting two swatches.
- **Visual sub-board previews** — nested board cards render normalized miniature previews of images,
  swatches, and layouts inside each sub-board.
- **Inspiration panel & Arette integration** — select one or more images (or match the whole board)
  to find visually and aesthetically similar references from an Arette server, local reference
  folders, or web fallback sources; press `Space` for full-resolution preview and drag directly onto
  the canvas.
- **21-tool MCP server (`tonoboard-mcp`)** — stdio MCP server sharing the SQLite WAL database with
  native visual board/card inspection (`view_board`, `view_card`), Arette/local reference search,
  atomic `batch_edit`, and live spatial UI sync (pulse + undoable toast when an agent edits your
  board).
- **Local-first & offline capable** — boards and assets live in SQLite on your machine. If you have
  an existing Khaoyu Board data folder, Tonoboard copies it non-destructively on first launch.

## MCP server

`tonoboard-mcp` exposes your local boards to Claude Desktop, Cursor, or any MCP client over stdio:

```json
{
  "mcpServers": {
    "tonoboard": {
      "command": "/absolute/path/to/tonoboard-mcp.exe"
    }
  }
}
```

Open **Settings > MCP** inside Tonoboard to view the resolved binary path and copy a ready-to-paste
client snippet.

Database directory:

- Windows: `%APPDATA%\com.tonoboard.desktop`
- macOS: `~/Library/Application Support/com.tonoboard.desktop`
- Linux: `$XDG_DATA_HOME/com.tonoboard.desktop` (usually `~/.local/share/com.tonoboard.desktop`)

Set `TONOBOARD_DB_DIR` to override the database location.

## Building from source

Requires Node.js 24+ and Rust 1.90+:

```bash
cd app
npm install
npm run build

cd src-tauri
cargo build --release --bin tonoboard-mcp
```

Or run the local browser host backed by the same SQLite database:

```bash
npm install
npm run web
```

## License & attribution

Licensed under **GNU Affero General Public License v3.0 only (`AGPL-3.0-only`)**. See [LICENSE](LICENSE)
and [ATTRIBUTION.md](ATTRIBUTION.md).
