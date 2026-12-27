// Shared visual reference discovery, local library indexing and safe image import.
// Used by both the desktop Tauri Inspiration Plaque and the khaoyu-board-mcp server.

use crate::vision::{self, ImageAnalysis};
use crate::{blocked_preview_host, now_ms, read_doc, validate_asset_name, MAX_ASSET_BYTES};
use base64::Engine;
use image::DynamicImage;
use reqwest::blocking::Client;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const REF_USER_AGENT: &str = concat!("KhaoyuBoard/", env!("CARGO_PKG_VERSION"), " reference-discovery");
const MAX_REMOTE_IMAGE_BYTES: usize = 25 * 1024 * 1024;
const MAX_THUMB_BYTES: usize = 4 * 1024 * 1024;
const MAX_LOCAL_FILES_PER_FOLDER: usize = 600;
const MAX_FRESH_ANALYSES_PER_CALL: usize = 80;
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp"];

pub const META_REF_FOLDERS: &str = "ref_folders";
pub const META_ACTIVE_CONTEXT: &str = "active_context";
pub const META_ARENA_TOKEN: &str = "arena_token";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceItem {
    pub id: String,
    pub source: String,
    pub title: String,
    pub thumb_url: String,
    pub image_url: String,
    pub source_url: Option<String>,
    pub creator: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub aspect: Option<f64>,
    pub similarity: Option<f32>,
    pub arena_block_id: Option<u64>,
    pub arena_channel_slug: Option<String>,
    pub arena_channel_title: Option<String>,
    pub tags: Vec<String>,
    pub accent_color: Option<String>,
    pub local_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceQuery {
    pub query: Option<String>,
    pub source: Option<String>,
    pub seed_path: Option<String>,
    pub seed_board_id: Option<String>,
    pub seed_card_id: Option<String>,
    #[serde(default)]
    pub seed_card_ids: Vec<String>,
    pub arena_block_id: Option<u64>,
    pub arena_channel_slug: Option<String>,
    pub dominant_hsl: Option<[u16; 3]>,
    pub aspect: Option<f64>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceSearchResult {
    pub items: Vec<ReferenceItem>,
    pub seed_analysis: Option<ImageAnalysis>,
    pub seed_count: usize,
    pub effective_query: String,
    pub sources_used: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveContext {
    pub board_id: Option<String>,
    pub selected_card_ids: Vec<String>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedImage {
    pub path: String,
    pub analysis: ImageAnalysis,
}

/// Ensure the lightweight signature cache table exists (safe on existing databases).
pub fn ensure_reference_tables(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS image_signatures (
            path TEXT PRIMARY KEY,
            mtime INTEGER NOT NULL,
            width INTEGER NOT NULL,
            height INTEGER NOT NULL,
            analysis TEXT NOT NULL
        );",
    )
    .map_err(|error| error.to_string())
}

pub fn get_meta_value(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        params![key],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(|error| error.to_string())
}

pub fn set_meta_value(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub fn list_reference_folders(conn: &Connection) -> Result<Vec<String>, String> {
    let raw = get_meta_value(conn, META_REF_FOLDERS)?;
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let parsed: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
    Ok(parsed
        .into_iter()
        .filter(|path| !path.trim().is_empty())
        .collect())
}

pub fn add_reference_folder(conn: &Connection, folder: &str) -> Result<Vec<String>, String> {
    let trimmed = folder.trim();
    if trimmed.is_empty() {
        return Err("folder path is empty".into());
    }
    let canonical = fs::canonicalize(trimmed)
        .map_err(|error| format!("cannot access reference folder: {error}"))?;
    if !canonical.is_dir() {
        return Err("reference path must be a directory".into());
    }
    let normalized = canonical.to_string_lossy().to_string();
    let mut folders = list_reference_folders(conn)?;
    if !folders.iter().any(|entry| entry.eq_ignore_ascii_case(&normalized)) {
        folders.push(normalized);
        let serialized = serde_json::to_string(&folders).map_err(|e| e.to_string())?;
        set_meta_value(conn, META_REF_FOLDERS, &serialized)?;
    }
    Ok(folders)
}

pub fn remove_reference_folder(conn: &Connection, folder: &str) -> Result<Vec<String>, String> {
    let trimmed = folder.trim();
    let mut folders = list_reference_folders(conn)?;
    folders.retain(|entry| !entry.eq_ignore_ascii_case(trimmed));
    let serialized = serde_json::to_string(&folders).map_err(|e| e.to_string())?;
    set_meta_value(conn, META_REF_FOLDERS, &serialized)?;
    Ok(folders)
}

pub fn get_active_context(conn: &Connection) -> Result<ActiveContext, String> {
    let raw = get_meta_value(conn, META_ACTIVE_CONTEXT)?;
    if let Some(raw) = raw {
        if let Ok(ctx) = serde_json::from_str::<ActiveContext>(&raw) {
            return Ok(ctx);
        }
    }
    Ok(ActiveContext {
        board_id: None,
        selected_card_ids: Vec::new(),
        updated_at: 0,
    })
}

pub fn set_active_context(
    conn: &Connection,
    board_id: Option<String>,
    selected_card_ids: Vec<String>,
) -> Result<(), String> {
    let ctx = ActiveContext {
        board_id,
        selected_card_ids,
        updated_at: now_ms(),
    };
    let serialized = serde_json::to_string(&ctx).map_err(|e| e.to_string())?;
    set_meta_value(conn, META_ACTIVE_CONTEXT, &serialized)
}

pub fn get_arena_token(conn: &Connection) -> Option<String> {
    get_meta_value(conn, META_ARENA_TOKEN)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn set_arena_token(conn: &Connection, token: &str) -> Result<(), String> {
    set_meta_value(conn, META_ARENA_TOKEN, token.trim())
}

fn file_mtime_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Analyze a local image file with SQLite caching keyed by canonical path + mtime.
pub fn analyze_cached(conn: &Connection, path: &Path) -> Result<ImageAnalysis, String> {
    ensure_reference_tables(conn)?;
    let canonical = fs::canonicalize(path).map_err(|error| format!("cannot access image: {error}"))?;
    let key = canonical.to_string_lossy().to_string();
    let mtime = file_mtime_ms(&canonical);

    if let Ok(Some((cached_mtime, cached_json))) = conn
        .query_row(
            "SELECT mtime, analysis FROM image_signatures WHERE path = ?1",
            params![&key],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
    {
        if cached_mtime == mtime {
            if let Ok(analysis) = serde_json::from_str::<ImageAnalysis>(&cached_json) {
                if analysis.signature.len() == vision::SIGNATURE_LEN {
                    return Ok(analysis);
                }
            }
        }
    }

    let analysis = vision::analyze_image_path(&canonical)?;
    if let Ok(serialized) = serde_json::to_string(&analysis) {
        let _ = conn.execute(
            "INSERT INTO image_signatures (path, mtime, width, height, analysis)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET
               mtime = excluded.mtime,
               width = excluded.width,
               height = excluded.height,
               analysis = excluded.analysis",
            params![
                &key,
                mtime,
                analysis.width as i64,
                analysis.height as i64,
                serialized
            ],
        );
    }
    Ok(analysis)
}

/// Build an HTTP client with sensible timeouts and redirect cap for reference APIs.
pub fn build_http_client(timeout_secs: u64) -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(REF_USER_AGENT)
        .build()
        .map_err(|error| format!("could not initialize HTTP client: {error}"))
}

/// Download a remote image safely (http/https only, blocks private/loopback hosts, enforces size cap).
pub fn fetch_remote_image_bytes(
    client: &Client,
    raw_url: &str,
    max_bytes: usize,
) -> Result<(Vec<u8>, Option<String>), String> {
    let parsed = reqwest::Url::parse(raw_url.trim()).map_err(|_| "invalid image URL")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("only http and https image URLs are allowed".into());
    }
    if parsed.host_str().map(blocked_preview_host).unwrap_or(true) {
        return Err("that host cannot be fetched".into());
    }
    let response = client
        .get(parsed)
        .send()
        .map_err(|error| format!("could not fetch image: {error}"))?;
    if response
        .url()
        .host_str()
        .map(blocked_preview_host)
        .unwrap_or(true)
    {
        return Err("redirected to a blocked host".into());
    }
    if !response.status().is_success() {
        return Err(format!("image server returned HTTP {}", response.status()));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
    let bytes = response
        .bytes()
        .map_err(|error| format!("could not read image body: {error}"))?;
    if bytes.is_empty() {
        return Err("downloaded image was empty".into());
    }
    if bytes.len() > max_bytes {
        return Err(format!(
            "image exceeds the {} MB limit",
            max_bytes / (1024 * 1024)
        ));
    }
    Ok((bytes.to_vec(), content_type))
}

/// Import an image from a local file path, remote URL, or base64 payload into `assets/`,
/// register it in SQLite `assets`, analyze & cache its visual DNA, and return the stored path.
pub fn import_image_to_assets(
    conn: &Connection,
    assets_dir: &Path,
    source_type: &str,
    source: &str,
    suggested_name: Option<&str>,
) -> Result<ImportedImage, String> {
    fs::create_dir_all(assets_dir).map_err(|error| error.to_string())?;
    let (bytes, inferred_name) = match source_type {
        "url" => {
            let client = build_http_client(15)?;
            let (bytes, content_type) =
                fetch_remote_image_bytes(&client, source, MAX_REMOTE_IMAGE_BYTES)?;
            let ext = match content_type.as_deref() {
                Some("image/jpeg") | Some("image/jpg") => "jpg",
                Some("image/webp") => "webp",
                Some("image/gif") => "gif",
                Some("image/bmp") => "bmp",
                _ => "png",
            };
            let name = suggested_name
                .filter(|s| !s.trim().is_empty())
                .map(|s| ensure_extension(s, ext))
                .unwrap_or_else(|| format!("reference.{ext}"));
            (bytes, name)
        }
        "path" => {
            let src = PathBuf::from(source.trim());
            if !src.is_file() {
                return Err(format!("image file not found: {}", src.display()));
            }
            let meta = fs::metadata(&src).map_err(|error| error.to_string())?;
            if meta.len() > MAX_ASSET_BYTES {
                return Err("image file exceeds the 100 MB limit".into());
            }
            let name = suggested_name
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
                .or_else(|| src.file_name().and_then(|v| v.to_str()).map(String::from))
                .unwrap_or_else(|| "image.png".into());
            let bytes = fs::read(&src).map_err(|error| error.to_string())?;
            (bytes, name)
        }
        "base64" => {
            let payload = source
                .trim()
                .split_once(",")
                .map(|(_, rest)| rest)
                .unwrap_or(source.trim());
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(payload.as_bytes())
                .map_err(|error| format!("invalid base64 image: {error}"))?;
            if bytes.len() as u64 > MAX_ASSET_BYTES {
                return Err("image exceeds the 100 MB limit".into());
            }
            let name = suggested_name
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
                .unwrap_or_else(|| "image.png".into());
            (bytes, name)
        }
        other => return Err(format!("unsupported source_type: {other}")),
    };

    // Verify the payload actually decodes as a real raster image before writing to disk.
    let decoded = vision::decode_image_bytes(&bytes)?;
    let analysis = vision::analyze_dynamic_image(&decoded);

    validate_asset_name(&inferred_name)?;
    let safe_name: String = inferred_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let file_name = format!("{}-{}", uuid::Uuid::new_v4(), safe_name);
    let dest = assets_dir.join(&file_name);
    fs::write(&dest, &bytes).map_err(|error| error.to_string())?;
    let stored_path = dest.to_string_lossy().to_string();

    let _ = conn.execute(
        "INSERT INTO assets (id, name, path, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![
            uuid::Uuid::new_v4().to_string(),
            &inferred_name,
            &stored_path,
            now_ms()
        ],
    );
    let _ = ensure_reference_tables(conn);
    if let Ok(canonical) = fs::canonicalize(&dest) {
        if let Ok(serialized) = serde_json::to_string(&analysis) {
            let _ = conn.execute(
                "INSERT INTO image_signatures (path, mtime, width, height, analysis)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(path) DO UPDATE SET
                   mtime = excluded.mtime,
                   width = excluded.width,
                   height = excluded.height,
                   analysis = excluded.analysis",
                params![
                    canonical.to_string_lossy().to_string(),
                    file_mtime_ms(&canonical),
                    analysis.width as i64,
                    analysis.height as i64,
                    serialized
                ],
            );
        }
    }

    Ok(ImportedImage {
        path: stored_path,
        analysis,
    })
}

fn ensure_extension(name: &str, ext: &str) -> String {
    let trimmed = name.trim();
    if let Some(existing) = Path::new(trimmed).extension().and_then(|e| e.to_str()) {
        if IMAGE_EXTENSIONS.contains(&existing.to_ascii_lowercase().as_str()) {
            return trimmed.to_string();
        }
    }
    format!("{trimmed}.{ext}")
}

/// Download a reference thumbnail for MCP contact sheets (non-fatal on failure).
pub fn load_reference_thumbnail(
    client: &Client,
    item: &ReferenceItem,
    allowed_roots: &[PathBuf],
) -> Option<DynamicImage> {
    if let Some(local_path) = item.local_path.as_deref() {
        let root_refs: Vec<&Path> = allowed_roots.iter().map(PathBuf::as_path).collect();
        return vision::load_image_source(local_path, &root_refs).ok();
    }
    let url = if !item.thumb_url.is_empty() {
        &item.thumb_url
    } else {
        &item.image_url
    };
    let (bytes, _) = fetch_remote_image_bytes(client, url, MAX_THUMB_BYTES).ok()?;
    vision::decode_image_bytes(&bytes).ok()
}

/// Unified reference search / "More like this" discovery across local folders + boards, Are.na v3
/// (channel graph & search), Art Institute of Chicago (HSL color + style) and Openverse.
pub fn search_references(
    conn: &Connection,
    assets_dir: &Path,
    req: &ReferenceQuery,
) -> Result<ReferenceSearchResult, String> {
    ensure_reference_tables(conn)?;
    let limit = req.limit.unwrap_or(18).clamp(1, 40);
    let source = req
        .source
        .as_deref()
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase();

    // Resolve single-card, few-image, or whole-board visual seeds.
    let mut seed_paths: Vec<String> = req.seed_path.iter().cloned().collect();
    let mut seed_tags = req.tags.clone();
    let mut seed_captions: Vec<String> = Vec::new();
    let mut arena_block_ids: Vec<u64> = req.arena_block_id.into_iter().collect();
    let mut arena_channel_slug = req.arena_channel_slug.clone();
    let mut seed_aspect = req.aspect;

    if let Some(board_id) = req.seed_board_id.as_deref() {
        if let Ok(Some(raw)) = read_doc(conn, board_id) {
            if let Ok(doc) = serde_json::from_str::<Value>(&raw) {
                if let Some(cards) = doc.get("cards").and_then(Value::as_array) {
                    let mut wanted_ids: Vec<&str> = Vec::new();
                    if let Some(single) = req.seed_card_id.as_deref() {
                        wanted_ids.push(single);
                    }
                    for id in &req.seed_card_ids {
                        if !wanted_ids.contains(&id.as_str()) {
                            wanted_ids.push(id.as_str());
                        }
                    }

                    let chosen_cards: Vec<&Value> = if !wanted_ids.is_empty() {
                        wanted_ids
                            .into_iter()
                            .take(12)
                            .filter_map(|id| {
                                cards
                                    .iter()
                                    .find(|c| c.get("id").and_then(Value::as_str) == Some(id))
                            })
                            .collect()
                    } else {
                        // Whole-board vibe mode: sample up to 8 visual cards evenly across the board.
                        let visual: Vec<&Value> = cards
                            .iter()
                            .filter(|c| {
                                let src = c
                                    .get("src")
                                    .or_else(|| c.get("headerImage"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                !src.is_empty()
                            })
                            .collect();
                        if visual.len() <= 8 {
                            visual
                        } else {
                            let step = visual.len() as f64 / 8.0;
                            (0..8)
                                .map(|i| visual[((i as f64) * step).floor() as usize])
                                .collect()
                        }
                    };

                    let mut tag_freq: HashMap<String, usize> = HashMap::new();
                    for card in &chosen_cards {
                        if let Some(src) = card
                            .get("src")
                            .or_else(|| card.get("headerImage"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty() && !s.starts_with("http"))
                        {
                            if !seed_paths.iter().any(|p| p == src) {
                                seed_paths.push(src.to_string());
                            }
                        }
                        if let Some(cap) = card
                            .get("caption")
                            .or_else(|| card.get("title"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if !seed_captions.iter().any(|c| c.eq_ignore_ascii_case(cap)) {
                                seed_captions.push(cap.to_string());
                            }
                        }
                        if let Some(arr) = card.get("tags").and_then(Value::as_array) {
                            for tag in arr.iter().filter_map(Value::as_str).map(str::trim) {
                                if !tag.is_empty() {
                                    *tag_freq.entry(tag.to_string()).or_insert(0) += 1;
                                }
                            }
                        }
                        if let Some(bid) = card.get("arenaBlockId").and_then(Value::as_u64) {
                            if !arena_block_ids.contains(&bid) {
                                arena_block_ids.push(bid);
                            }
                        }
                        if arena_channel_slug.is_none() {
                            arena_channel_slug = card
                                .get("arenaChannelSlug")
                                .and_then(Value::as_str)
                                .map(String::from);
                        }
                        if seed_aspect.is_none() && chosen_cards.len() == 1 {
                            seed_aspect = card.get("aspect").and_then(Value::as_f64);
                        }
                    }

                    if seed_tags.is_empty() && !tag_freq.is_empty() {
                        let mut ranked_tags: Vec<(String, usize)> = tag_freq.into_iter().collect();
                        ranked_tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                        seed_tags = ranked_tags.into_iter().take(6).map(|(t, _)| t).collect();
                    }
                }
            }
        }
    }

    // Check if the user pasted an Are.na channel URL in the query box.
    let raw_query = req.query.as_deref().unwrap_or("").trim().to_string();
    if arena_channel_slug.is_none() {
        if let Some(slug) = parse_arena_channel_slug(&raw_query) {
            arena_channel_slug = Some(slug);
        }
    }

    // Analyze all seed images (cached in SQLite) and blend them when 2+ images are seeded.
    let ref_folders = list_reference_folders(conn).unwrap_or_default();
    let analyses: Vec<ImageAnalysis> = seed_paths
        .iter()
        .take(12)
        .filter_map(|path_str| {
            if path_str.starts_with("data:") {
                let roots: Vec<&Path> = Vec::new();
                return vision::load_image_source(path_str, &roots)
                    .ok()
                    .map(|img| vision::analyze_dynamic_image(&img));
            }
            let path = Path::new(path_str);
            if !path_inside_allowed(path, assets_dir, &ref_folders) {
                return None;
            }
            analyze_cached(conn, path).ok()
        })
        .collect();
    let seed_count = analyses.len();
    let seed_analysis = vision::blend_analyses(&analyses);
    if seed_aspect.is_none() && seed_count == 1 {
        seed_aspect = seed_analysis.as_ref().map(|a| a.aspect);
    }
    let dominant_hsl = req
        .dominant_hsl
        .or_else(|| seed_analysis.as_ref().map(|a| a.dominant_hsl));
    let seed_caption = seed_captions.first().cloned().unwrap_or_default();

    // Build an effective search query from explicit input, tags/caption, or derived pixel mood.
    let effective_query = if !raw_query.is_empty() && parse_arena_channel_slug(&raw_query).is_none()
    {
        raw_query.clone()
    } else {
        let mut parts: Vec<String> = Vec::new();
        for tag in seed_tags.iter().take(4) {
            if !tag.trim().is_empty() {
                parts.push(tag.trim().to_string());
            }
        }
        if !seed_caption.is_empty() && parts.len() < 3 {
            parts.push(seed_caption.clone());
        }
        if parts.is_empty() {
            if let Some(analysis) = seed_analysis.as_ref() {
                parts.push(mood_query_from_hsl(analysis.dominant_hsl, Some(analysis)));
            }
        }
        parts.join(" ")
    };

    let mut warnings: Vec<String> = Vec::new();
    let mut sources_used: Vec<String> = Vec::new();
    let mut buckets: Vec<Vec<ReferenceItem>> = Vec::new();

    let want = |name: &str| {
        source == name
            || source == "all"
            || (name == "museum" && source == "artic")
            || (source == "similar" && matches!(name, "local" | "arena" | "museum" | "openverse"))
    };

    // 1. Local visual similarity (folders + other Khaoyu boards) — instant, 100% offline.
    if want("local") {
        let local_limit = if source == "local" { limit } else { (limit / 2).max(4) };
        match search_local_library(
            conn,
            assets_dir,
            &ref_folders,
            req.seed_board_id.as_deref(),
            &seed_paths,
            seed_analysis.as_ref(),
            &effective_query,
            local_limit,
        ) {
            Ok(items) => {
                if !items.is_empty() {
                    sources_used.push("local".into());
                    buckets.push(items);
                }
            }
            Err(err) => warnings.push(format!("local: {err}")),
        }
    }

    let needs_http = want("arena") || want("museum") || want("openverse");
    if needs_http {
        let client = build_http_client(10)?;
        let arena_token = get_arena_token(conn);

        // 2. Are.na v3 (human-curated moodboard graph + channels, supporting multi-block overlap!).
        if want("arena")
            && (!arena_block_ids.is_empty()
                || arena_channel_slug.is_some()
                || !effective_query.is_empty())
        {
            let arena_limit = if source == "arena" {
                limit
            } else if !arena_block_ids.is_empty() {
                (limit * 2 / 3).max(8)
            } else {
                (limit / 2).max(6)
            };
            match search_arena_v3(
                &client,
                arena_token.as_deref(),
                &effective_query,
                &arena_block_ids,
                arena_channel_slug.as_deref(),
                arena_limit,
            ) {
                Ok(items) => {
                    if !items.is_empty() {
                        sources_used.push("arena".into());
                        buckets.push(items);
                    }
                }
                Err(err) => warnings.push(format!("arena: {err}")),
            }
        }

        // 3. Cleveland Museum of Art Open Access (CC0 fine art, paintings, photography & architecture).
        if want("museum") && (dominant_hsl.is_some() || !effective_query.is_empty()) {
            let art_limit = if source == "museum" || source == "artic" {
                limit
            } else {
                (limit / 2).max(5)
            };
            let art_query = if !raw_query.is_empty() && parse_arena_channel_slug(&raw_query).is_none()
            {
                raw_query.clone()
            } else if !seed_tags.is_empty() || !seed_caption.is_empty() {
                effective_query.clone()
            } else if let Some(hsl) = dominant_hsl {
                mood_query_from_hsl(hsl, seed_analysis.as_ref())
            } else {
                effective_query.clone()
            };
            match search_cleveland_art(&client, &art_query, art_limit) {
                Ok(items) => {
                    if !items.is_empty() {
                        sources_used.push("museum".into());
                        buckets.push(items);
                    }
                }
                Err(err) => warnings.push(format!("museum: {err}")),
            }
        }

        // 4. Openverse (Creative Commons photography & visual media).
        if want("openverse") && !effective_query.is_empty() {
            let ov_limit = if source == "openverse" {
                limit
            } else {
                (limit / 2).max(5)
            };
            match search_openverse(&client, &effective_query, seed_aspect, ov_limit) {
                Ok(items) => {
                    if !items.is_empty() {
                        sources_used.push("openverse".into());
                        buckets.push(items);
                    }
                }
                Err(err) => warnings.push(format!("openverse: {err}")),
            }
        }
    }

    // Interleave buckets cleanly while deduplicating by image URL and id.
    let mut items = Vec::with_capacity(limit);
    let mut seen_urls = HashSet::new();
    let mut seen_ids = HashSet::new();
    let max_bucket = buckets.iter().map(Vec::len).max().unwrap_or(0);
    for row in 0..max_bucket {
        for bucket in &buckets {
            if items.len() >= limit {
                break;
            }
            if let Some(item) = bucket.get(row) {
                if seen_ids.insert(item.id.clone()) && seen_urls.insert(item.image_url.clone()) {
                    items.push(item.clone());
                }
            }
        }
        if items.len() >= limit {
            break;
        }
    }

    Ok(ReferenceSearchResult {
        items,
        seed_analysis,
        seed_count,
        effective_query,
        sources_used,
        warnings,
    })
}

fn path_inside_allowed(path: &Path, assets_dir: &Path, ref_folders: &[String]) -> bool {
    let Ok(canonical) = fs::canonicalize(path) else {
        return false;
    };
    if let Ok(canon_assets) = fs::canonicalize(assets_dir) {
        if canonical.starts_with(&canon_assets) {
            return true;
        }
    }
    ref_folders.iter().any(|folder| {
        fs::canonicalize(folder)
            .map(|canon_folder| canonical.starts_with(&canon_folder))
            .unwrap_or(false)
    })
}

fn parse_arena_channel_slug(input: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "are.na" && host != "www.are.na" {
        return None;
    }
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() >= 2 && segments[0] != "block" {
        return Some(segments[1].to_string());
    }
    None
}

// ------------------------------------------------------------------ Local library

#[allow(clippy::too_many_arguments)]
fn search_local_library(
    conn: &Connection,
    assets_dir: &Path,
    ref_folders: &[String],
    exclude_board_id: Option<&str>,
    seed_paths: &[String],
    seed_analysis: Option<&ImageAnalysis>,
    query: &str,
    limit: usize,
) -> Result<Vec<ReferenceItem>, String> {
    let mut candidates: Vec<(PathBuf, String, Vec<String>)> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();
    for p in seed_paths {
        if let Ok(sc) = fs::canonicalize(p) {
            seen_paths.insert(sc);
        }
    }

    // 1. Scan configured local reference folders.
    for folder in ref_folders {
        let root = Path::new(folder);
        if !root.is_dir() {
            continue;
        }
        let mut found = Vec::new();
        collect_folder_images(root, 0, 4, MAX_LOCAL_FILES_PER_FOLDER, &mut found);
        for path in found {
            if let Ok(canon) = fs::canonicalize(&path) {
                if seen_paths.insert(canon.clone()) {
                    let title = canon
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Reference")
                        .replace(['_', '-'], " ");
                    candidates.push((canon, title, Vec::new()));
                }
            }
        }
    }

    // 2. Include existing image cards from OTHER local Khaoyu boards (skipping the currently open
    //    seed board so "More like this" surfaces fresh discoveries instead of cards already on screen).
    if let Ok(mut stmt) = conn.prepare(
        "SELECT c.data, b.title, c.board_id FROM cards c
         JOIN boards b ON b.id = c.board_id
         WHERE c.type = 'image' AND b.trashed_at IS NULL",
    ) {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        }) {
            for row in rows.flatten() {
                if exclude_board_id == Some(row.2.as_str()) {
                    continue;
                }
                if let Ok(card) = serde_json::from_str::<Value>(&row.0) {
                    if let Some(src) = card.get("src").and_then(Value::as_str) {
                        if !src.is_empty() && !src.starts_with("http") && !src.starts_with("data:") {
                            if let Ok(canon) = fs::canonicalize(src) {
                                if assets_dir.exists() && seen_paths.insert(canon.clone()) {
                                    let caption = card
                                        .get("caption")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(String::from)
                                        .unwrap_or_else(|| format!("From {}", row.1));
                                    let tags: Vec<String> = card
                                        .get("tags")
                                        .and_then(Value::as_array)
                                        .map(|arr| {
                                            arr.iter()
                                                .filter_map(Value::as_str)
                                                .map(String::from)
                                                .collect()
                                        })
                                        .unwrap_or_default();
                                    candidates.push((canon, caption, tags));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let query_terms: Vec<String> = query
        .to_ascii_lowercase()
        .split_whitespace()
        .filter(|w| w.len() >= 2)
        .map(String::from)
        .collect();

    let mut fresh_decodes = 0usize;
    let mut scored: Vec<(f32, ReferenceItem)> = Vec::new();

    for (path, title, tags) in candidates {
        let key = path.to_string_lossy().to_string();
        let mtime = file_mtime_ms(&path);
        // Check cache first so we don't stall on massive unindexed folders.
        let cached: Option<ImageAnalysis> = conn
            .query_row(
                "SELECT mtime, analysis FROM image_signatures WHERE path = ?1",
                params![&key],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|(cm, cj)| {
                if cm == mtime {
                    serde_json::from_str::<ImageAnalysis>(&cj).ok()
                } else {
                    None
                }
            });

        let analysis = match cached {
            Some(a) => Some(a),
            None if fresh_decodes < MAX_FRESH_ANALYSES_PER_CALL => {
                fresh_decodes += 1;
                analyze_cached(conn, &path).ok()
            }
            None => None,
        };

        let mut score = 0.0f32;
        let mut visual_sim: Option<f32> = None;
        if let (Some(seed), Some(cand)) = (seed_analysis, analysis.as_ref()) {
            let sim = vision::visual_similarity(&seed.signature, &cand.signature);
            visual_sim = Some((sim * 100.0).round() / 100.0);
            score += sim;
        }
        if !query_terms.is_empty() {
            let haystack = format!(
                "{} {} {} {}",
                title.to_ascii_lowercase(),
                key.to_ascii_lowercase(),
                tags.join(" ").to_ascii_lowercase(),
                analysis
                    .as_ref()
                    .map(|a| a.mood_tags.join(" "))
                    .unwrap_or_default()
            );
            let hits = query_terms
                .iter()
                .filter(|term| haystack.contains(term.as_str()))
                .count();
            if hits > 0 {
                score += 0.35 * (hits as f32 / query_terms.len() as f32);
            } else if seed_analysis.is_none() {
                continue;
            }
        } else if seed_analysis.is_none() {
            score = 0.5;
        }

        let hash = simple_hash(&key);
        let thumb_url = ensure_local_thumbnail(assets_dir, &path, &hash, mtime).unwrap_or_else(|| key.clone());
        let item = ReferenceItem {
            id: format!("local:{hash}"),
            source: "local".into(),
            title,
            thumb_url,
            image_url: key.clone(),
            source_url: None,
            creator: path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .map(String::from),
            width: analysis.as_ref().map(|a| a.width),
            height: analysis.as_ref().map(|a| a.height),
            aspect: analysis.as_ref().map(|a| a.aspect),
            similarity: visual_sim,
            arena_block_id: None,
            arena_channel_slug: None,
            arena_channel_title: None,
            tags: if !tags.is_empty() {
                tags
            } else {
                analysis
                    .as_ref()
                    .map(|a| a.mood_tags.clone())
                    .unwrap_or_default()
            },
            accent_color: analysis.as_ref().and_then(|a| a.palette.first().cloned()),
            local_path: Some(key),
        };
        scored.push((score, item));
    }

    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(scored.into_iter().take(limit).map(|(_, item)| item).collect())
}

fn collect_folder_images(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    cap: usize,
    out: &mut Vec<PathBuf>,
) {
    if depth > max_depth || out.len() >= cap {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= cap {
            break;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_folder_images(&path, depth + 1, max_depth, cap, out);
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
                out.push(path);
            }
        }
    }
}

fn simple_hash(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in input.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Generate and cache a lightweight 320px JPEG thumbnail inside `<data_root>/ref-thumbs/` for
/// images living outside `assets/` (user reference folders). Keeps Tauri's `$APPDATA/**` asset
/// scope intact while keeping masonry scrolling fast even on large source PNGs.
fn ensure_local_thumbnail(assets_dir: &Path, source: &Path, hash: &str, mtime: i64) -> Option<String> {
    if let Ok(canon_assets) = fs::canonicalize(assets_dir) {
        if source.starts_with(&canon_assets) {
            return Some(source.to_string_lossy().to_string());
        }
    }
    let root = assets_dir.parent()?;
    let thumb_dir = root.join("ref-thumbs");
    fs::create_dir_all(&thumb_dir).ok()?;
    let dest = thumb_dir.join(format!("{hash}-{mtime}.jpg"));
    if dest.is_file() {
        return Some(dest.to_string_lossy().to_string());
    }
    let bytes = fs::read(source).ok()?;
    let decoded = vision::decode_image_bytes(&bytes).ok()?;
    let resized = decoded.resize(360, 360, image::imageops::FilterType::Triangle).to_rgb8();
    let (rw, rh) = resized.dimensions();
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82);
    encoder
        .encode(&resized, rw, rh, image::ExtendedColorType::Rgb8)
        .ok()?;
    fs::write(&dest, out).ok()?;
    Some(dest.to_string_lossy().to_string())
}

// ------------------------------------------------------------------ Are.na v3

fn arena_get_json(client: &Client, url: &str, token: Option<&str>) -> Result<Value, String> {
    let mut req = client.get(url);
    if let Some(tok) = token {
        if !tok.is_empty() {
            req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {tok}"));
        }
    }
    let resp = req.send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().map_err(|e| e.to_string())?;
    serde_json::from_slice::<Value>(&bytes).map_err(|e| e.to_string())
}

fn parse_arena_v3_image_block(
    block: &Value,
    channel_slug: Option<&str>,
    channel_title: Option<&str>,
    similarity: Option<f32>,
) -> Option<ReferenceItem> {
    let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
    if block_type != "Image" {
        return None;
    }
    let id = block.get("id").and_then(Value::as_u64)?;
    let image = block.get("image")?;
    let thumb_url = image
        .get("small")
        .and_then(|s| s.get("src"))
        .and_then(Value::as_str)
        .or_else(|| image.get("medium").and_then(|m| m.get("src")).and_then(Value::as_str))
        .or_else(|| image.get("src").and_then(Value::as_str))?
        .to_string();
    let image_url = image
        .get("medium")
        .and_then(|m| m.get("src"))
        .and_then(Value::as_str)
        .or_else(|| image.get("large").and_then(|l| l.get("src")).and_then(Value::as_str))
        .or_else(|| image.get("src").and_then(Value::as_str))
        .unwrap_or(&thumb_url)
        .to_string();
    let title = block
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(channel_title)
        .unwrap_or("Are.na reference")
        .to_string();
    let source_url = block
        .get("source")
        .and_then(|s| s.get("url"))
        .and_then(Value::as_str)
        .filter(|s| s.starts_with("http"))
        .map(String::from)
        .or_else(|| Some(format!("https://www.are.na/block/{id}")));
    let creator = block
        .get("user")
        .and_then(|u| u.get("name"))
        .and_then(Value::as_str)
        .map(String::from);
    let width = image.get("width").and_then(Value::as_u64).map(|v| v as u32);
    let height = image.get("height").and_then(Value::as_u64).map(|v| v as u32);
    let aspect = image.get("aspect_ratio").and_then(Value::as_f64).or_else(|| {
        match (width, height) {
            (Some(w), Some(h)) if h > 0 => Some(w as f64 / h as f64),
            _ => None,
        }
    });

    Some(ReferenceItem {
        id: format!("arena:{id}"),
        source: "arena".into(),
        title,
        thumb_url,
        image_url,
        source_url,
        creator,
        width,
        height,
        aspect,
        similarity,
        arena_block_id: Some(id),
        arena_channel_slug: channel_slug.map(String::from),
        arena_channel_title: channel_title.map(String::from),
        tags: channel_title.map(|t| vec![t.to_string()]).unwrap_or_default(),
        accent_color: None,
        local_path: None,
    })
}

fn fetch_arena_v3_channel_images(
    client: &Client,
    token: Option<&str>,
    slug: &str,
    channel_title: Option<&str>,
    per: usize,
) -> Result<Vec<ReferenceItem>, String> {
    let url = format!(
        "https://api.are.na/v3/channels/{}/contents?per={}",
        urlencoding_segment(slug),
        per.clamp(4, 32)
    );
    let body = arena_get_json(client, &url, token)?;
    let items = body
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|block| parse_arena_v3_image_block(block, Some(slug), channel_title, None))
                .collect()
        })
        .unwrap_or_default();
    Ok(items)
}

fn search_arena_v3(
    client: &Client,
    token: Option<&str>,
    query: &str,
    arena_block_ids: &[u64],
    arena_channel_slug: Option<&str>,
    limit: usize,
) -> Result<Vec<ReferenceItem>, String> {
    // Mode 1: Pinterest-style "More like this" collaborative graph via v3 /blocks/{id}/connections.
    // When multiple Are.na blocks are seeded, co-occurrence across all their connected channels
    // naturally surfaces references that sit at the intersection of those selected images!
    if !arena_block_ids.is_empty() {
        let seed_set: HashSet<u64> = arena_block_ids.iter().copied().collect();
        let mut channel_freq: HashMap<String, (usize, String)> = HashMap::new();
        for &block_id in arena_block_ids.iter().take(3) {
            let conn_url = format!("https://api.are.na/v3/blocks/{block_id}/connections?per=8");
            if let Ok(body) = arena_get_json(client, &conn_url, token) {
                if let Some(arr) = body.get("data").and_then(Value::as_array) {
                    for c in arr {
                        if c.get("type").and_then(Value::as_str) != Some("Channel") {
                            continue;
                        }
                        if let Some(slug) = c.get("slug").and_then(Value::as_str) {
                            let title = c
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or(slug)
                                .to_string();
                            channel_freq
                                .entry(slug.to_string())
                                .and_modify(|(count, _)| *count += 1)
                                .or_insert((1, title));
                        }
                    }
                }
            }
        }
        let mut channels: Vec<(String, usize, String)> = channel_freq
            .into_iter()
            .map(|(slug, (count, title))| (slug, count, title))
            .collect();
        channels.sort_by(|a, b| {
            let a_same = arena_channel_slug == Some(a.0.as_str());
            let b_same = arena_channel_slug == Some(b.0.as_str());
            b.1.cmp(&a.1).then_with(|| a_same.cmp(&b_same))
        });

        let mut counts: HashMap<u64, (usize, ReferenceItem)> = HashMap::new();
        for (slug, ch_weight, title) in channels.into_iter().take(5) {
            if let Ok(blocks) =
                fetch_arena_v3_channel_images(client, token, &slug, Some(&title), 14)
            {
                for item in blocks {
                    let Some(id) = item.arena_block_id else {
                        continue;
                    };
                    if seed_set.contains(&id) {
                        continue;
                    }
                    counts
                        .entry(id)
                        .and_modify(|(count, _)| *count += ch_weight)
                        .or_insert((ch_weight, item));
                }
            }
        }
        if !counts.is_empty() {
            let mut ranked: Vec<(usize, ReferenceItem)> = counts.into_values().collect();
            let max_co = ranked.iter().map(|(c, _)| *c).max().unwrap_or(1).max(1) as f32;
            ranked.sort_by_key(|a| std::cmp::Reverse(a.0));
            return Ok(ranked
                .into_iter()
                .take(limit)
                .map(|(co, mut item)| {
                    item.similarity =
                        Some(((0.68 + 0.30 * (co as f32 / max_co)) * 100.0).round() / 100.0);
                    item
                })
                .collect());
        }
    }

    // Mode 2: Browse a specific Are.na v3 channel directly (e.g. from pasted channel URL).
    if let Some(slug) = arena_channel_slug {
        let items = fetch_arena_v3_channel_images(client, token, slug, None, limit)?;
        if !items.is_empty() {
            return Ok(items);
        }
    }

    // Mode 3: Authenticated Are.na v3 native search when a Personal Access Token is configured.
    if let Some(tok) = token {
        if !tok.is_empty() && !query.trim().is_empty() {
            let mut url = reqwest::Url::parse("https://api.are.na/v3/search")
                .map_err(|e| e.to_string())?;
            url.query_pairs_mut()
                .append_pair("query", query)
                .append_pair("type", "Image")
                .append_pair("per", &limit.clamp(4, 30).to_string());
            if let Ok(body) = arena_get_json(client, url.as_str(), Some(tok)) {
                let items: Vec<ReferenceItem> = body
                    .get("data")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|block| parse_arena_v3_image_block(block, None, None, None))
                            .collect()
                    })
                    .unwrap_or_default();
                if !items.is_empty() {
                    return Ok(items);
                }
            }
        }
    }

    // Mode 4: Public channel discovery -> load every channel's images natively via Are.na v3.
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut query_candidates = vec![query.trim().to_string()];
    let words: Vec<&str> = query.split_whitespace().collect();
    if words.len() > 1 {
        query_candidates.push(words[0].to_string());
        if let Some(last) = words.last() {
            if *last != words[0] {
                query_candidates.push((*last).to_string());
            }
        }
    }

    let mut channels: Vec<(String, String)> = Vec::new();
    for candidate_q in query_candidates {
        let mut search_url = reqwest::Url::parse("https://api.are.na/v2/search/channels")
            .map_err(|e| e.to_string())?;
        search_url
            .query_pairs_mut()
            .append_pair("q", &candidate_q)
            .append_pair("per", "8");
        let Ok(search_body) = arena_get_json(client, search_url.as_str(), token) else {
            continue;
        };
        channels = search_body
            .get("channels")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|c| c.get("length").and_then(Value::as_u64).unwrap_or(0) >= 3)
                    .filter_map(|c| {
                        let slug = c.get("slug").and_then(Value::as_str)?.to_string();
                        let title = c
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or(&slug)
                            .to_string();
                        Some((slug, title))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !channels.is_empty() {
            break;
        }
    }

    let mut per_channel: Vec<Vec<ReferenceItem>> = Vec::new();
    for (slug, title) in channels.into_iter().take(3) {
        if let Ok(items) = fetch_arena_v3_channel_images(client, token, &slug, Some(&title), 12) {
            if !items.is_empty() {
                per_channel.push(items);
            }
        }
    }
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    let max_len = per_channel.iter().map(Vec::len).max().unwrap_or(0);
    for i in 0..max_len {
        for list in &per_channel {
            if merged.len() >= limit {
                break;
            }
            if let Some(item) = list.get(i) {
                if seen.insert(item.id.clone()) {
                    merged.push(item.clone());
                }
            }
        }
    }
    Ok(merged)
}

fn urlencoding_segment(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

// ------------------------------------------------------------------ Cleveland Museum of Art (CC0)

fn mood_query_from_hsl(hsl: [u16; 3], analysis: Option<&ImageAnalysis>) -> String {
    let [h, s, l] = hsl;
    let luma = analysis.map(|a| a.avg_luma).unwrap_or(l as f32 / 100.0);
    if s < 15 {
        if luma < 0.35 {
            return "nocturne shadow".into();
        }
        if luma > 0.68 {
            return "minimalist light".into();
        }
        return "misty overcast landscape".into();
    }
    let hue_term = match h {
        0..=22 | 336..=360 => if luma < 0.4 { "crimson dusk" } else { "warm sunset" },
        23..=55 => if luma < 0.45 { "amber dusk" } else { "golden light" },
        56..=155 => if luma < 0.45 { "deep forest" } else { "botanical nature" },
        156..=205 => if luma < 0.45 { "twilight sea" } else { "coastal mist" },
        206..=255 => if luma < 0.45 { "blue twilight" } else { "overcast sky" },
        256..=335 => if luma < 0.45 { "violet night" } else { "pastel dusk" },
        _ => "landscape",
    };
    hue_term.into()
}

fn search_cleveland_art(
    client: &Client,
    query: &str,
    limit: usize,
) -> Result<Vec<ReferenceItem>, String> {
    let mut url = reqwest::Url::parse("https://openaccess-api.clevelandart.org/api/artworks/")
        .map_err(|e| e.to_string())?;
    {
        let mut pairs = url.query_pairs_mut();
        if !query.trim().is_empty() {
            pairs.append_pair("q", query.trim());
        }
        pairs.append_pair("has_image", "1");
        pairs.append_pair("cc0", "1");
        pairs.append_pair("limit", &limit.clamp(1, 30).to_string());
    }
    let resp = client.get(url).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let resp_bytes = resp.bytes().map_err(|e| e.to_string())?;
    let json_body: Value = serde_json::from_slice(&resp_bytes).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    if let Some(data) = json_body.get("data").and_then(Value::as_array) {
        for art in data {
            let Some(id) = art.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let web_img = art.get("images").and_then(|imgs| imgs.get("web"));
            let Some(image_url) = web_img.and_then(|w| w.get("url")).and_then(Value::as_str) else {
                continue;
            };
            if image_url.is_empty() {
                continue;
            }
            let width = web_img
                .and_then(|w| w.get("width"))
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .map(|v| v as u32);
            let height = web_img
                .and_then(|w| w.get("height"))
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .map(|v| v as u32);
            let aspect = match (width, height) {
                (Some(w), Some(h)) if h > 0 => Some((w as f64 / h as f64 * 1000.0).round() / 1000.0),
                _ => None,
            };
            let title = art
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Artwork")
                .to_string();
            let creator = art
                .get("creators")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|c| c.get("description"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let mut tags = Vec::new();
            for field in ["type", "department", "technique"] {
                if let Some(val) = art.get(field).and_then(Value::as_str) {
                    let short = val.split(',').next().unwrap_or(val).trim();
                    if !short.is_empty()
                        && short.len() <= 32
                        && !tags.iter().any(|t: &String| t.eq_ignore_ascii_case(short))
                    {
                        tags.push(short.to_string());
                    }
                }
            }
            items.push(ReferenceItem {
                id: format!("museum:{id}"),
                source: "museum".into(),
                title,
                thumb_url: image_url.to_string(),
                image_url: image_url.to_string(),
                source_url: art
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|s| s.starts_with("http"))
                    .map(String::from),
                creator,
                width,
                height,
                aspect,
                similarity: None,
                arena_block_id: None,
                arena_channel_slug: None,
                arena_channel_title: None,
                tags,
                accent_color: None,
                local_path: None,
            });
        }
    }
    Ok(items)
}

#[allow(dead_code)]
fn hsl_to_hex(h: f32, s: f32, l: f32) -> String {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = l - c / 2.0;
    let (r1, g1, b1) = match h as u32 {
        0..=59 => (c, x, 0.0),
        60..=119 => (x, c, 0.0),
        120..=179 => (0.0, c, x),
        180..=239 => (0.0, x, c),
        240..=299 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let r = ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    format!("#{r:02X}{g:02X}{b:02X}")
}

// ------------------------------------------------------------------ Openverse

fn search_openverse(
    client: &Client,
    query: &str,
    aspect: Option<f64>,
    limit: usize,
) -> Result<Vec<ReferenceItem>, String> {
    let mut url = reqwest::Url::parse("https://api.openverse.org/v1/images/")
        .map_err(|e| e.to_string())?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("q", query);
        pairs.append_pair("page_size", &limit.clamp(1, 30).to_string());
        if let Some(a) = aspect {
            if a > 1.35 {
                pairs.append_pair("aspect_ratio", "wide");
            } else if a < 0.78 {
                pairs.append_pair("aspect_ratio", "tall");
            }
        }
    }
    let resp = client.get(url).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let resp_bytes = resp.bytes().map_err(|e| e.to_string())?;
    let body: Value = serde_json::from_slice(&resp_bytes).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    if let Some(results) = body.get("results").and_then(Value::as_array) {
        for entry in results {
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(image_url) = entry.get("url").and_then(Value::as_str) else {
                continue;
            };
            let thumb_url = entry
                .get("thumbnail")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(image_url)
                .to_string();
            let width = entry.get("width").and_then(Value::as_u64).map(|v| v as u32);
            let height = entry.get("height").and_then(Value::as_u64).map(|v| v as u32);
            let item_aspect = match (width, height) {
                (Some(w), Some(h)) if h > 0 => Some((w as f64 / h as f64 * 1000.0).round() / 1000.0),
                _ => None,
            };
            let tags = entry
                .get("tags")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|t| t.get("name").and_then(Value::as_str))
                        .take(5)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            items.push(ReferenceItem {
                id: format!("openverse:{id}"),
                source: "openverse".into(),
                title: entry
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Openverse image")
                    .to_string(),
                thumb_url,
                image_url: image_url.to_string(),
                source_url: entry
                    .get("foreign_landing_url")
                    .and_then(Value::as_str)
                    .map(String::from),
                creator: entry
                    .get("creator")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                width,
                height,
                aspect: item_aspect,
                similarity: None,
                arena_block_id: None,
                arena_channel_slug: None,
                arena_channel_title: None,
                tags,
                accent_color: None,
                local_path: None,
            });
        }
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arena_channel_urls() {
        assert_eq!(
            parse_arena_channel_slug("https://www.are.na/claire/gothic-architecture-123"),
            Some("gothic-architecture-123".to_string())
        );
        assert_eq!(
            parse_arena_channel_slug("https://www.are.na/block/13829396"),
            None
        );
        assert_eq!(parse_arena_channel_slug("dark misty castle"), None);
    }

    #[test]
    fn converts_hsl_to_hex() {
        assert_eq!(hsl_to_hex(0.0, 1.0, 0.5), "#FF0000");
        assert_eq!(hsl_to_hex(120.0, 1.0, 0.5), "#00FF00");
        assert_eq!(hsl_to_hex(240.0, 1.0, 0.5), "#0000FF");
    }
}
