// Shared visual reference discovery, local library indexing and safe image import.
// Used by both the desktop Tauri Inspiration panel and the tonoboard-mcp server.

use crate::vision::{self, ImageAnalysis};
use crate::{blocked_preview_host, now_ms, read_doc, validate_asset_name, MAX_ASSET_BYTES};
use base64::Engine;
use image::DynamicImage;
use reqwest::blocking::Client;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};

const REF_USER_AGENT: &str = concat!(
    "Tonoboard/",
    env!("CARGO_PKG_VERSION"),
    " reference-discovery"
);
const MAX_REMOTE_IMAGE_BYTES: usize = 25 * 1024 * 1024;
const MAX_THUMB_BYTES: usize = 2 * 1024 * 1024;
const MAX_LOCAL_FILES_PER_FOLDER: usize = 600;
const MAX_FRESH_ANALYSES_PER_CALL: usize = 80;
const MAX_REMOTE_RERANK_CANDIDATES: usize = 44;
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp"];

pub const META_REF_FOLDERS: &str = "ref_folders";
pub const META_ACTIVE_CONTEXT: &str = "active_context";
pub const META_ARENA_TOKEN: &str = "arena_token";
pub const META_PEXELS_KEY: &str = "pexels_key";
pub const META_ARETTE_URL: &str = "arette_url";
pub const META_ARETTE_HELPER_URL: &str = "arette_helper_url";
pub const META_ARETTE_TOKEN: &str = "arette_token";
pub const DEFAULT_ARETTE_URL: &str = "http://127.0.0.1:8790";

type ScoredReference = (f32, Option<Vec<f32>>, ReferenceItem);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AretteConfig {
    pub url: String,
    pub helper_url: String,
    pub token_configured: bool,
}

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
    #[serde(default)]
    pub colours: Vec<String>,
    pub local_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceQuery {
    pub query: Option<String>,
    pub source: Option<String>,
    pub seed_path: Option<String>,
    pub seed_url: Option<String>,
    pub seed_arette_id: Option<String>,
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
    pub kind: Option<String>,
    #[serde(default)]
    pub colours: Vec<String>,
    pub avoid: Option<String>,
    pub look: Option<f32>,
    pub variety: Option<f32>,
    pub blend: Option<f32>,
    #[serde(default)]
    pub exclude: Vec<String>,
    pub wait: Option<u32>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arette_estimated: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arette_themes: Option<Vec<Vec<usize>>>,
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

/// Ensure the lightweight signature and Arette fingerprint cache tables exist (safe on existing DBs).
pub fn ensure_reference_tables(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS image_signatures (
            path TEXT PRIMARY KEY,
            mtime INTEGER NOT NULL,
            width INTEGER NOT NULL,
            height INTEGER NOT NULL,
            analysis TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS arette_fingerprints (
            path TEXT NOT NULL,
            mtime INTEGER NOT NULL,
            server TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            exact INTEGER NOT NULL,
            PRIMARY KEY (path, server)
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
    if !folders
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(&normalized))
    {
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

pub fn get_pexels_key(conn: &Connection) -> Option<String> {
    get_meta_value(conn, META_PEXELS_KEY)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn set_pexels_key(conn: &Connection, key: &str) -> Result<(), String> {
    set_meta_value(conn, META_PEXELS_KEY, key.trim())
}

pub fn normalize_arette_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(DEFAULT_ARETTE_URL.to_string());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| "invalid Arette server URL")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("Arette URL must start with http:// or https://".into());
    }
    Ok(trimmed.to_string())
}

pub fn normalize_optional_arette_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| "invalid Arette helper URL")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("Arette helper URL must start with http:// or https://".into());
    }
    Ok(trimmed.to_string())
}

pub fn get_arette_url(conn: &Connection) -> String {
    get_meta_value(conn, META_ARETTE_URL)
        .ok()
        .flatten()
        .and_then(|raw| normalize_arette_url(&raw).ok())
        .unwrap_or_else(|| DEFAULT_ARETTE_URL.to_string())
}

pub fn get_arette_helper_url(conn: &Connection) -> String {
    get_meta_value(conn, META_ARETTE_HELPER_URL)
        .ok()
        .flatten()
        .and_then(|raw| normalize_optional_arette_url(&raw).ok())
        .unwrap_or_default()
}

pub fn get_arette_token(conn: &Connection) -> Option<String> {
    get_meta_value(conn, META_ARETTE_TOKEN)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn get_arette_config(conn: &Connection) -> AretteConfig {
    AretteConfig {
        url: get_arette_url(conn),
        helper_url: get_arette_helper_url(conn),
        token_configured: get_arette_token(conn).is_some(),
    }
}

pub fn set_arette_config(
    conn: &Connection,
    url: &str,
    token: Option<&str>,
    helper_url: Option<&str>,
) -> Result<AretteConfig, String> {
    let normalized = normalize_arette_url(url)?;
    set_meta_value(conn, META_ARETTE_URL, &normalized)?;
    if let Some(tok) = token {
        set_meta_value(conn, META_ARETTE_TOKEN, tok.trim())?;
    }
    if let Some(helper) = helper_url {
        let norm_helper = normalize_optional_arette_url(helper)?;
        set_meta_value(conn, META_ARETTE_HELPER_URL, &norm_helper)?;
    }
    Ok(get_arette_config(conn))
}

pub fn arette_status(conn: &Connection) -> Result<Value, String> {
    let base_url = get_arette_url(conn);
    let token = get_arette_token(conn);
    match arette_get_json(&base_url, token.as_deref(), "/v1/status", 5) {
        Ok(mut val) => {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("online".into(), json!(true));
                obj.insert("authRequired".into(), json!(false));
            }
            Ok(val)
        }
        Err(err) => {
            // /health works without a secret on Arette 1.1+, letting the UI distinguish
            // "online, needs key" from "offline / unreachable".
            if err.contains("API key") || err.contains("401") || err.contains("Bearer") {
                if let Ok(health) = arette_get_json(&base_url, None, "/health", 4) {
                    if health.get("ok").and_then(Value::as_bool) == Some(true) {
                        return Ok(json!({
                            "online": true,
                            "authRequired": true,
                            "ok": true,
                        }));
                    }
                }
            }
            Err(err)
        }
    }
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
    let canonical =
        fs::canonicalize(path).map_err(|error| format!("cannot access image: {error}"))?;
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
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        });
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
        "arette" => {
            let base_url = get_arette_url(conn);
            let token = get_arette_token(conn);
            let (bytes, content_type) = arette_fetch_file(&base_url, token.as_deref(), source)?;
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
                .unwrap_or_else(|| format!("arette.{ext}"));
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
    if url.starts_with("data:") {
        return vision::load_image_source(url, &[]).ok();
    }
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

                    let max_wanted = if source == "arette" { 40 } else { 12 };
                    let max_board_sample = if source == "arette" { 24 } else { 8 };
                    let chosen_cards: Vec<&Value> = if !wanted_ids.is_empty() {
                        wanted_ids
                            .into_iter()
                            .take(max_wanted)
                            .filter_map(|id| {
                                cards
                                    .iter()
                                    .find(|c| c.get("id").and_then(Value::as_str) == Some(id))
                            })
                            .collect()
                    } else {
                        // Whole-board vibe mode: sample evenly across the board's visual cards.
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
                        if visual.len() <= max_board_sample {
                            visual
                        } else {
                            let step = visual.len() as f64 / max_board_sample as f64;
                            (0..max_board_sample)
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
    // When pivoting on a remote reference tile, analyze its remote thumbnail as the visual seed.
    let ref_folders = list_reference_folders(conn).unwrap_or_default();
    let mut analyses: Vec<ImageAnalysis> = seed_paths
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
    if analyses.is_empty() {
        if let Some(seed_url) = req
            .seed_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if seed_url.starts_with("data:") {
                if let Ok(img) = vision::load_image_source(seed_url, &[]) {
                    analyses.push(vision::analyze_dynamic_image(&img));
                }
            } else if let Ok(seed_client) = build_http_client(6) {
                if let Ok((bytes, _)) =
                    fetch_remote_image_bytes(&seed_client, seed_url, MAX_THUMB_BYTES)
                {
                    if let Ok(img) = vision::decode_image_bytes(&bytes) {
                        analyses.push(vision::analyze_dynamic_image(&img));
                    }
                }
            }
        }
    }
    let seed_count = analyses.len();
    let seed_analysis = vision::blend_analyses(&analyses);
    if seed_aspect.is_none() && seed_count == 1 {
        seed_aspect = seed_analysis.as_ref().map(|a| a.aspect);
    }
    let dominant_hsl = req
        .dominant_hsl
        .or_else(|| seed_analysis.as_ref().map(|a| a.dominant_hsl));
    let seed_caption = seed_captions.first().cloned().unwrap_or_default();

    let explicit_query = !raw_query.is_empty() && parse_arena_channel_slug(&raw_query).is_none();
    let has_semantic_text = explicit_query || !seed_tags.is_empty() || !seed_caption.is_empty();

    // Build an effective search query from explicit input, tags/caption, or derived pixel mood.
    let effective_query = if explicit_query {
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
    let mut local_scored: Vec<ScoredReference> = Vec::new();
    let mut remote_pool: Vec<ReferenceItem> = Vec::new();

    // Dedicated neural visual-search path for Arette (local or remote HTTPS server). Results are
    // already ranked by Arette's content + style + mood engine and thumbnails arrive inline as data: URIs.
    if source == "arette" {
        let base_url = get_arette_url(conn);
        let helper_url = get_arette_helper_url(conn);
        let token = get_arette_token(conn);
        let text = if explicit_query {
            raw_query.as_str()
        } else {
            ""
        };
        let arette_res = search_arette(
            conn,
            &base_url,
            token.as_deref(),
            &helper_url,
            assets_dir,
            &ref_folders,
            text,
            &seed_paths,
            req,
            limit,
        )?;
        return Ok(ReferenceSearchResult {
            items: arette_res.items,
            seed_analysis,
            seed_count,
            effective_query,
            sources_used: vec!["arette".into()],
            warnings,
            arette_estimated: arette_res.estimated,
            arette_themes: arette_res.themes,
        });
    }

    let is_blended = matches!(source.as_str(), "similar" | "all");
    let pexels_key = get_pexels_key(conn);
    let arena_token = get_arena_token(conn);

    let want_local = source == "local" || is_blended;
    let want_pexels = pexels_key.is_some()
        && (source == "pexels" || source == "openverse" || source == "photos" || is_blended);
    let want_wallhaven =
        source == "wallhaven" || source == "openverse" || source == "photos" || is_blended;
    // In blended "More like this", only query Are.na when we have an actual Are.na block/channel
    // or user-supplied semantic text/tags (never feed a guessed 2-word HSL label into Are.na
    // channel title search, which causes off-vibe keyword collisions).
    let want_arena = source == "arena"
        || (is_blended
            && (!arena_block_ids.is_empty() || arena_channel_slug.is_some() || has_semantic_text));
    let want_museum = source == "museum" || source == "artic" || is_blended;
    let want_openverse = source == "openverse"
        || source == "photos"
        || (is_blended && has_semantic_text && pexels_key.is_none());

    // 1. Local visual similarity (folders + other Khaoyu boards) — instant, 100% offline.
    if want_local {
        let local_limit = if source == "local" {
            limit
        } else {
            (limit / 2).max(6)
        };
        match search_local_library(
            conn,
            assets_dir,
            &ref_folders,
            req.seed_board_id.as_deref(),
            &seed_paths,
            seed_analysis.as_ref(),
            if has_semantic_text {
                &effective_query
            } else {
                ""
            },
            local_limit,
        ) {
            Ok(found) => {
                if !found.is_empty() {
                    sources_used.push("local".into());
                    let items_only: Vec<ReferenceItem> =
                        found.iter().map(|(_, _, item)| item.clone()).collect();
                    buckets.push(items_only);
                    local_scored.extend(found);
                }
            }
            Err(err) => warnings.push(format!("local: {err}")),
        }
    }

    let needs_http = want_pexels || want_wallhaven || want_arena || want_museum || want_openverse;
    if needs_http {
        let client = build_http_client(9)?;

        // 2. Pexels curated editorial photography (optional free key, native hex color filter).
        if want_pexels {
            if let Some(key) = pexels_key.as_deref() {
                let pexels_limit = if matches!(source.as_str(), "pexels" | "openverse" | "photos") {
                    24
                } else {
                    18
                };
                let pexels_query = if has_semantic_text {
                    effective_query.clone()
                } else {
                    seed_analysis
                        .as_ref()
                        .map(|a| photo_mood_query(a.dominant_hsl, a))
                        .unwrap_or_else(|| "atmospheric photography".into())
                };
                let color_hex = seed_analysis
                    .as_ref()
                    .filter(|a| a.avg_sat >= 0.12)
                    .and_then(|a| a.palette.first())
                    .map(String::as_str);
                match search_pexels(
                    &client,
                    key,
                    &pexels_query,
                    color_hex,
                    seed_aspect,
                    pexels_limit,
                ) {
                    Ok(items) => {
                        if !items.is_empty() {
                            sources_used.push("pexels".into());
                            buckets.push(items.clone());
                            remote_pool.extend(items);
                        }
                    }
                    Err(err) => warnings.push(format!("pexels: {err}")),
                }
            }
        }

        // 3. Wallhaven v1 SFW color-matched visual photography (keyless, native palette filtering).
        if want_wallhaven && (seed_analysis.is_some() || !effective_query.is_empty()) {
            let wh_limit = if matches!(source.as_str(), "wallhaven" | "openverse" | "photos") {
                28
            } else if pexels_key.is_some() {
                18
            } else {
                26
            };
            let wh_query = if has_semantic_text {
                Some(effective_query.as_str())
            } else {
                None
            };
            match search_wallhaven(
                &client,
                wh_query,
                seed_analysis.as_ref(),
                seed_aspect,
                wh_limit,
            ) {
                Ok(items) => {
                    if !items.is_empty() {
                        sources_used.push("wallhaven".into());
                        buckets.push(items.clone());
                        remote_pool.extend(items);
                    }
                }
                Err(err) => warnings.push(format!("wallhaven: {err}")),
            }
        }

        // 4. Are.na v3 (human-curated moodboard graph + channels, supporting multi-block overlap).
        if want_arena
            && (!arena_block_ids.is_empty()
                || arena_channel_slug.is_some()
                || !effective_query.is_empty())
        {
            let arena_limit = if source == "arena" {
                limit.max(20)
            } else if !arena_block_ids.is_empty() {
                18
            } else {
                12
            };
            let max_per_ch = if source == "arena" { 3 } else { 2 };
            match search_arena_v3(
                &client,
                arena_token.as_deref(),
                &effective_query,
                &arena_block_ids,
                arena_channel_slug.as_deref(),
                arena_limit,
                max_per_ch,
            ) {
                Ok(items) => {
                    if !items.is_empty() {
                        sources_used.push("arena".into());
                        buckets.push(items.clone());
                        remote_pool.extend(items);
                    }
                }
                Err(err) => warnings.push(format!("arena: {err}")),
            }
        }

        // 5. Cleveland Museum of Art Open Access (CC0 fine art, paintings & photography).
        if want_museum && (dominant_hsl.is_some() || !effective_query.is_empty()) {
            let art_limit = if matches!(source.as_str(), "museum" | "artic") {
                24
            } else {
                10
            };
            let art_query = if has_semantic_text {
                effective_query.clone()
            } else if let Some(hsl) = dominant_hsl {
                museum_keyword_from_hsl(hsl, seed_analysis.as_ref()).to_string()
            } else {
                effective_query.clone()
            };
            match search_cleveland_art(&client, &art_query, art_limit) {
                Ok(items) => {
                    if !items.is_empty() {
                        sources_used.push("museum".into());
                        buckets.push(items.clone());
                        remote_pool.extend(items);
                    }
                }
                Err(err) => warnings.push(format!("museum: {err}")),
            }
        }

        // 6. Openverse (Creative Commons photographs — photography-filtered, graceful on 429).
        if want_openverse && !effective_query.is_empty() {
            let ov_limit = if matches!(source.as_str(), "openverse" | "photos") {
                16
            } else {
                10
            };
            match search_openverse(&client, &effective_query, seed_aspect, ov_limit) {
                Ok(items) => {
                    if !items.is_empty() {
                        sources_used.push("openverse".into());
                        buckets.push(items.clone());
                        remote_pool.extend(items);
                    }
                }
                Err(err) => {
                    // Openverse enforces a very low anonymous rate limit; only surface 429 when
                    // no other photo source produced results.
                    if !err.contains("429") || remote_pool.is_empty() {
                        warnings.push(format!("openverse: {err}"));
                    }
                }
            }
        }
    }

    // When we have a visual seed image, download remote thumbnails in parallel, verify they decode,
    // score every candidate against the seed's actual pixels, suppress visual near-duplicates,
    // cap per-channel repetition, and return the best visual matches.
    let items = if let Some(seed) = seed_analysis.as_ref() {
        let remote_scored = rerank_remote_candidates(seed, remote_pool);
        let mut combined: Vec<ScoredReference> =
            Vec::with_capacity(local_scored.len() + remote_scored.len());
        combined.extend(local_scored);
        combined.extend(remote_scored);
        combined.sort_by(|a, b| b.0.total_cmp(&a.0));

        let max_per_channel = if source == "arena" { 3 } else { 2 };
        let quality_floor = if is_blended && !explicit_query {
            0.50f32
        } else {
            0.0f32
        };
        select_diverse_matches(combined, limit, max_per_channel, quality_floor)
    } else {
        // Pure text search (no visual seed): interleave buckets cleanly while deduplicating.
        let mut merged = Vec::with_capacity(limit);
        let mut seen_urls = HashSet::new();
        let mut seen_ids = HashSet::new();
        let mut channel_counts: HashMap<String, usize> = HashMap::new();
        let max_per_channel = if source == "arena" { 3 } else { 2 };
        let max_bucket = buckets.iter().map(Vec::len).max().unwrap_or(0);
        for row in 0..max_bucket {
            for bucket in &buckets {
                if merged.len() >= limit {
                    break;
                }
                if let Some(item) = bucket.get(row) {
                    if let Some(slug) = item.arena_channel_slug.as_deref() {
                        let c = channel_counts.entry(slug.to_string()).or_insert(0);
                        if *c >= max_per_channel {
                            continue;
                        }
                        *c += 1;
                    }
                    if seen_ids.insert(item.id.clone()) && seen_urls.insert(item.image_url.clone())
                    {
                        merged.push(item.clone());
                    }
                }
            }
            if merged.len() >= limit {
                break;
            }
        }
        merged
    };

    // Reflect the actual sources present in the final curated feed.
    let present_sources: HashSet<&str> = items.iter().map(|i| i.source.as_str()).collect();
    if !present_sources.is_empty() {
        let mut ordered = Vec::new();
        for name in [
            "local",
            "pexels",
            "wallhaven",
            "arena",
            "museum",
            "openverse",
        ] {
            if present_sources.contains(name) {
                ordered.push(name.to_string());
            }
        }
        sources_used = ordered;
    }

    Ok(ReferenceSearchResult {
        items,
        seed_analysis,
        seed_count,
        effective_query,
        sources_used,
        warnings,
        arette_estimated: None,
        arette_themes: None,
    })
}

/// Download remote candidate thumbnails in parallel, decode & analyze their actual pixels, drop
/// broken/undecodable thumbnails, and rank every candidate against the seed image's visual DNA.
fn rerank_remote_candidates(
    seed: &ImageAnalysis,
    candidates: Vec<ReferenceItem>,
) -> Vec<ScoredReference> {
    if candidates.is_empty() {
        return Vec::new();
    }
    // Deduplicate before downloading thumbnails and bound total thumbnail fetches for fast UX.
    let mut unique: Vec<ReferenceItem> = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_urls = HashSet::new();
    for item in candidates {
        if unique.len() >= MAX_REMOTE_RERANK_CANDIDATES {
            break;
        }
        if seen_ids.insert(item.id.clone()) && seen_urls.insert(item.image_url.clone()) {
            unique.push(item);
        }
    }

    let Ok(thumb_client) = build_http_client(4) else {
        return unique
            .into_iter()
            .map(|item| (item.similarity.unwrap_or(0.5), None, item))
            .collect();
    };

    let queue: Mutex<VecDeque<ReferenceItem>> = Mutex::new(unique.into_iter().collect());
    let results: Mutex<Vec<ScoredReference>> = Mutex::new(Vec::new());
    let worker_count = 10usize;

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| loop {
                let next_item = {
                    let Ok(mut guard) = queue.lock() else {
                        break;
                    };
                    guard.pop_front()
                };
                let Some(mut item) = next_item else {
                    break;
                };
                let url = if !item.thumb_url.is_empty() {
                    item.thumb_url.as_str()
                } else {
                    item.image_url.as_str()
                };
                let Ok((bytes, _)) = fetch_remote_image_bytes(&thumb_client, url, MAX_THUMB_BYTES)
                else {
                    // Drop broken/unreachable thumbnails so blank gray tiles never appear.
                    continue;
                };
                let Ok(img) = vision::decode_image_bytes(&bytes) else {
                    continue;
                };
                let cand_analysis = vision::analyze_dynamic_image(&img);
                let pixel_score = vision::visual_match_score(seed, &cand_analysis);
                // If an Are.na block-connection graph already provided a curation score, blend
                // human curation with actual pixel similarity.
                let final_score = if item.source == "arena" && item.similarity.is_some() {
                    let graph = item.similarity.unwrap_or(0.5);
                    (0.58 * pixel_score + 0.42 * graph).clamp(0.0, 1.0)
                } else {
                    pixel_score
                };
                item.similarity = Some((final_score * 100.0).round() / 100.0);
                if item.accent_color.is_none() {
                    item.accent_color = cand_analysis.palette.first().cloned();
                }
                if item.colours.is_empty() {
                    item.colours = cand_analysis.palette.clone();
                }
                if item.aspect.is_none() && cand_analysis.aspect > 0.0 {
                    item.aspect = Some(cand_analysis.aspect);
                }
                if let Ok(mut out) = results.lock() {
                    out.push((final_score, Some(cand_analysis.signature), item));
                }
            });
        }
    });

    results.into_inner().unwrap_or_default()
}

fn select_diverse_matches(
    ranked: Vec<ScoredReference>,
    limit: usize,
    max_per_channel: usize,
    quality_floor: f32,
) -> Vec<ReferenceItem> {
    let mut kept: Vec<ReferenceItem> = Vec::with_capacity(limit);
    let mut kept_sigs: Vec<Vec<f32>> = Vec::with_capacity(limit);
    let mut seen_ids = HashSet::new();
    let mut seen_urls = HashSet::new();
    let mut channel_counts: HashMap<String, usize> = HashMap::new();
    let mut fallback: Vec<ScoredReference> = Vec::new();

    for (score, sig, item) in ranked {
        if kept.len() >= limit {
            break;
        }
        if quality_floor > 0.0 && score < quality_floor {
            fallback.push((score, sig, item));
            continue;
        }
        if let Some(slug) = item.arena_channel_slug.as_deref() {
            let count = channel_counts.get(slug).copied().unwrap_or(0);
            if count >= max_per_channel {
                continue;
            }
        }
        if let Some(cand_sig) = sig.as_ref() {
            if kept_sigs
                .iter()
                .any(|existing| vision::signature_near_duplicate(existing, cand_sig))
            {
                continue;
            }
        }
        if !seen_ids.insert(item.id.clone()) || !seen_urls.insert(item.image_url.clone()) {
            continue;
        }
        if let Some(slug) = item.arena_channel_slug.as_deref() {
            *channel_counts.entry(slug.to_string()).or_insert(0) += 1;
        }
        if let Some(cand_sig) = sig {
            kept_sigs.push(cand_sig);
        }
        kept.push(item);
    }

    // If strict quality floor left fewer than 6 results, top up gracefully up to 6 from next-best.
    let min_fill = limit.min(6);
    if kept.len() < min_fill {
        for (_score, sig, item) in fallback {
            if kept.len() >= min_fill {
                break;
            }
            if let Some(slug) = item.arena_channel_slug.as_deref() {
                if channel_counts.get(slug).copied().unwrap_or(0) >= max_per_channel {
                    continue;
                }
            }
            if let Some(cand_sig) = sig.as_ref() {
                if kept_sigs
                    .iter()
                    .any(|existing| vision::signature_near_duplicate(existing, cand_sig))
                {
                    continue;
                }
            }
            if !seen_ids.insert(item.id.clone()) || !seen_urls.insert(item.image_url.clone()) {
                continue;
            }
            if let Some(slug) = item.arena_channel_slug.as_deref() {
                *channel_counts.entry(slug.to_string()).or_insert(0) += 1;
            }
            if let Some(cand_sig) = sig {
                kept_sigs.push(cand_sig);
            }
            kept.push(item);
        }
    }

    kept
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
    let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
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
) -> Result<Vec<ScoredReference>, String> {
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
                        if !src.is_empty() && !src.starts_with("http") && !src.starts_with("data:")
                        {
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
    let mut scored: Vec<ScoredReference> = Vec::new();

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
            let sim = vision::visual_match_score(seed, cand);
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
        let thumb_url =
            ensure_local_thumbnail(assets_dir, &path, &hash, mtime).unwrap_or_else(|| key.clone());
        let sig = analysis.as_ref().map(|a| a.signature.clone());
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
            colours: analysis
                .as_ref()
                .map(|a| a.palette.clone())
                .unwrap_or_default(),
            local_path: Some(key),
        };
        scored.push((score, sig, item));
    }

    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(scored.into_iter().take(limit).collect())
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
fn ensure_local_thumbnail(
    assets_dir: &Path,
    source: &Path,
    hash: &str,
    mtime: i64,
) -> Option<String> {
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
    let resized = decoded
        .resize(360, 360, image::imageops::FilterType::Triangle)
        .to_rgb8();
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
        .or_else(|| {
            image
                .get("medium")
                .and_then(|m| m.get("src"))
                .and_then(Value::as_str)
        })
        .or_else(|| image.get("src").and_then(Value::as_str))?
        .to_string();
    let image_url = image
        .get("medium")
        .and_then(|m| m.get("src"))
        .and_then(Value::as_str)
        .or_else(|| {
            image
                .get("large")
                .and_then(|l| l.get("src"))
                .and_then(Value::as_str)
        })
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
    let height = image
        .get("height")
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let aspect = image
        .get("aspect_ratio")
        .and_then(Value::as_f64)
        .or_else(|| match (width, height) {
            (Some(w), Some(h)) if h > 0 => Some(w as f64 / h as f64),
            _ => None,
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
        tags: channel_title
            .map(|t| vec![t.to_string()])
            .unwrap_or_default(),
        accent_color: None,
        colours: Vec::new(),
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
                .filter_map(|block| {
                    parse_arena_v3_image_block(block, Some(slug), channel_title, None)
                })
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
    max_per_channel: usize,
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
            let mut url =
                reqwest::Url::parse("https://api.are.na/v3/search").map_err(|e| e.to_string())?;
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
    // Never split multi-word queries into single generic words (e.g. "twilight sea" -> "sea"),
    // which creates off-vibe keyword collisions on channel titles.
    let trimmed_q = query.trim();
    if trimmed_q.is_empty() {
        return Ok(Vec::new());
    }

    let mut search_url =
        reqwest::Url::parse("https://api.are.na/v2/search/channels").map_err(|e| e.to_string())?;
    search_url
        .query_pairs_mut()
        .append_pair("q", trimmed_q)
        .append_pair("per", "10");
    let search_body = arena_get_json(client, search_url.as_str(), token)?;
    let channels: Vec<(String, String)> = search_body
        .get("channels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|c| c.get("length").and_then(Value::as_u64).unwrap_or(0) >= 4)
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

    let mut per_channel: Vec<Vec<ReferenceItem>> = Vec::new();
    let per_ch_fetch = (max_per_channel * 2).clamp(4, 10);
    for (slug, title) in channels.into_iter().take(5) {
        if let Ok(items) =
            fetch_arena_v3_channel_images(client, token, &slug, Some(&title), per_ch_fetch)
        {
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

// ------------------------------------------------------------------ Wallhaven v1 (Color-matched SFW)

const WALLHAVEN_PALETTE: &[(&str, (u8, u8, u8))] = &[
    ("660000", (0x66, 0x00, 0x00)),
    ("990000", (0x99, 0x00, 0x00)),
    ("cc0000", (0xcc, 0x00, 0x00)),
    ("cc3333", (0xcc, 0x33, 0x33)),
    ("ea4c88", (0xea, 0x4c, 0x88)),
    ("993399", (0x99, 0x33, 0x99)),
    ("663399", (0x66, 0x33, 0x99)),
    ("333399", (0x33, 0x33, 0x99)),
    ("0066cc", (0x00, 0x66, 0xcc)),
    ("0099cc", (0x00, 0x99, 0xcc)),
    ("66cccc", (0x66, 0xcc, 0xcc)),
    ("77cc33", (0x77, 0xcc, 0x33)),
    ("669900", (0x66, 0x99, 0x00)),
    ("336600", (0x33, 0x66, 0x00)),
    ("666600", (0x66, 0x66, 0x00)),
    ("999900", (0x99, 0x99, 0x00)),
    ("cccc33", (0xcc, 0xcc, 0x33)),
    ("ffff00", (0xff, 0xff, 0x00)),
    ("ffcc33", (0xff, 0xcc, 0x33)),
    ("ff9900", (0xff, 0x99, 0x00)),
    ("ff6600", (0xff, 0x66, 0x00)),
    ("cc6633", (0xcc, 0x66, 0x33)),
    ("996633", (0x99, 0x66, 0x33)),
    ("663300", (0x66, 0x33, 0x00)),
    ("000000", (0x00, 0x00, 0x00)),
    ("999999", (0x99, 0x99, 0x99)),
    ("cccccc", (0xcc, 0xcc, 0xcc)),
    ("ffffff", (0xff, 0xff, 0xff)),
    ("424153", (0x42, 0x41, 0x53)),
];

fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some((r, g, b))
}

fn nearest_wallhaven_hex(rgb: (u8, u8, u8)) -> &'static str {
    WALLHAVEN_PALETTE
        .iter()
        .min_by(|a, b| {
            vision::perceptual_rgb_distance(rgb, a.1)
                .total_cmp(&vision::perceptual_rgb_distance(rgb, b.1))
        })
        .map(|(code, _)| *code)
        .unwrap_or("424153")
}

fn wallhaven_colors_for_seed(analysis: &ImageAnalysis) -> Vec<&'static str> {
    let mut picked: Vec<&'static str> = Vec::new();
    for hex in &analysis.palette {
        if let Some(rgb) = parse_hex_rgb(hex) {
            let code = nearest_wallhaven_hex(rgb);
            // Skip pure black/white as primary color filter when the image has richer tones.
            if (code == "000000" || code == "ffffff")
                && analysis.avg_sat > 0.12
                && picked.is_empty()
            {
                continue;
            }
            if !picked.contains(&code) {
                picked.push(code);
            }
            if picked.len() >= 2 {
                break;
            }
        }
    }
    if picked.is_empty() {
        if let Some(hex) = analysis.palette.first() {
            if let Some(rgb) = parse_hex_rgb(hex) {
                picked.push(nearest_wallhaven_hex(rgb));
            }
        }
    }
    picked
}

fn query_wants_illustration(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    [
        "anime",
        "illustration",
        "painting",
        "watercolor",
        "drawing",
        "sketch",
        "concept art",
        "digital",
        "poster",
        "graphic",
        "art",
        "fantasy",
        "cyberpunk",
        "3d",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn wallhaven_subject_from_hsl(analysis: &ImageAnalysis) -> &'static str {
    let [h, s, _] = analysis.dominant_hsl;
    let luma = analysis.avg_luma;
    if s < 14 {
        return if luma < 0.45 { "fog" } else { "minimalism" };
    }
    match h {
        0..=22 | 336..=360 => "sunset",
        23..=55 => "landscape",
        56..=154 => "forest",
        155..=210 => {
            if luma < 0.50 {
                "sea"
            } else {
                "ocean"
            }
        }
        211..=255 => {
            if luma < 0.45 {
                "night"
            } else {
                "sky"
            }
        }
        256..=335 => "night",
        _ => "landscape",
    }
}

fn fetch_wallhaven_query(
    client: &Client,
    q: Option<&str>,
    color: Option<&str>,
    ratio: Option<&str>,
    sorting: &str,
) -> Result<Vec<ReferenceItem>, String> {
    let mut url =
        reqwest::Url::parse("https://wallhaven.cc/api/v1/search").map_err(|e| e.to_string())?;
    {
        let mut pairs = url.query_pairs_mut();
        if let Some(q_val) = q.map(str::trim).filter(|s| !s.is_empty()) {
            pairs.append_pair("q", q_val);
        }
        if let Some(c_val) = color.filter(|s| !s.is_empty()) {
            pairs.append_pair("colors", c_val);
        }
        if let Some(r_val) = ratio.filter(|s| !s.is_empty()) {
            pairs.append_pair("ratios", r_val);
        }
        pairs.append_pair("categories", "100");
        pairs.append_pair("purity", "100");
        pairs.append_pair("sorting", sorting);
    }
    let resp = client.get(url).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().map_err(|e| e.to_string())?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    if let Some(data) = body.get("data").and_then(Value::as_array) {
        for entry in data {
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(image_url) = entry.get("path").and_then(Value::as_str) else {
                continue;
            };
            let thumb_url = entry
                .get("thumbs")
                .and_then(|t| t.get("small").or_else(|| t.get("large")))
                .and_then(Value::as_str)
                .unwrap_or(image_url)
                .to_string();
            let width = entry
                .get("dimension_x")
                .and_then(Value::as_u64)
                .map(|v| v as u32);
            let height = entry
                .get("dimension_y")
                .and_then(Value::as_u64)
                .map(|v| v as u32);
            let aspect = match (width, height) {
                (Some(w), Some(h)) if h > 0 => {
                    Some((w as f64 / h as f64 * 1000.0).round() / 1000.0)
                }
                _ => entry
                    .get("ratio")
                    .and_then(Value::as_str)
                    .and_then(|r| r.parse::<f64>().ok()),
            };
            let accent_color = entry
                .get("colors")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(String::from);
            let res_label = match (width, height) {
                (Some(w), Some(h)) => format!("Visual study · {w}×{h}"),
                _ => "Visual reference".into(),
            };
            items.push(ReferenceItem {
                id: format!("wallhaven:{id}"),
                source: "wallhaven".into(),
                title: res_label,
                thumb_url,
                image_url: image_url.to_string(),
                source_url: entry.get("url").and_then(Value::as_str).map(String::from),
                creator: Some("Wallhaven".into()),
                width,
                height,
                aspect,
                similarity: None,
                arena_block_id: None,
                arena_channel_slug: None,
                arena_channel_title: None,
                tags: Vec::new(),
                accent_color,
                colours: entry
                    .get("colors")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .take(5)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default(),
                local_path: None,
            });
        }
    }
    Ok(items)
}

fn search_wallhaven(
    client: &Client,
    semantic_query: Option<&str>,
    seed_analysis: Option<&ImageAnalysis>,
    seed_aspect: Option<f64>,
    limit: usize,
) -> Result<Vec<ReferenceItem>, String> {
    let mut collected = Vec::new();
    let mut seen = HashSet::new();
    let portrait_ratio = seed_aspect.filter(|a| *a < 0.78).map(|_| "portrait");

    if let Some(q) = semantic_query.map(str::trim).filter(|s| !s.is_empty()) {
        let filtered_q = if query_wants_illustration(q) {
            q.to_string()
        } else {
            format!("{q} -anime -digital -illustration")
        };
        let color_opt = seed_analysis.and_then(|a| wallhaven_colors_for_seed(a).into_iter().next());
        let first = fetch_wallhaven_query(client, Some(&filtered_q), color_opt, None, "relevance")?;
        for item in first {
            if seen.insert(item.id.clone()) {
                collected.push(item);
            }
        }
        // If color + query was too narrow, broaden by dropping color filter while keeping query.
        if collected.len() < 8 && color_opt.is_some() {
            if let Ok(broader) =
                fetch_wallhaven_query(client, Some(&filtered_q), None, None, "relevance")
            {
                for item in broader {
                    if seen.insert(item.id.clone()) {
                        collected.push(item);
                    }
                }
            }
        }
    } else if let Some(analysis) = seed_analysis {
        let colors = wallhaven_colors_for_seed(analysis);
        let primary = colors.first().copied();
        let subject = wallhaven_subject_from_hsl(analysis);
        let q1 = "photography -anime -digital -illustration";
        let q2 = format!("{subject} -anime -digital -illustration");

        if let Ok(batch1) =
            fetch_wallhaven_query(client, Some(q1), primary, portrait_ratio, "favorites")
        {
            for item in batch1 {
                if seen.insert(item.id.clone()) {
                    collected.push(item);
                }
            }
        }
        if let Ok(batch2) = fetch_wallhaven_query(client, Some(&q2), primary, None, "favorites") {
            for item in batch2 {
                if seen.insert(item.id.clone()) {
                    collected.push(item);
                }
            }
        }
        if collected.len() < 12 {
            if let Some(secondary) = colors.get(1).copied() {
                if let Ok(batch3) =
                    fetch_wallhaven_query(client, Some(q1), Some(secondary), None, "favorites")
                {
                    for item in batch3 {
                        if seen.insert(item.id.clone()) {
                            collected.push(item);
                        }
                    }
                }
            }
        }
    }

    collected.truncate(limit);
    Ok(collected)
}

// ------------------------------------------------------------------ Pexels (Optional free key)

fn photo_mood_query(hsl: [u16; 3], analysis: &ImageAnalysis) -> String {
    let [h, s, _] = hsl;
    let luma = analysis.avg_luma;
    if s < 14 {
        return if luma < 0.40 {
            "dark foggy landscape".into()
        } else {
            "minimalist overcast photography".into()
        };
    }
    match h {
        0..=22 | 336..=360 => {
            if luma < 0.45 {
                "moody crimson sunset"
            } else {
                "warm sunset silhouette"
            }
        }
        23..=55 => {
            if luma < 0.48 {
                "golden field overcast"
            } else {
                "golden hour landscape"
            }
        }
        56..=154 => {
            if luma < 0.45 {
                "dark misty forest"
            } else {
                "atmospheric nature"
            }
        }
        155..=210 => {
            if luma < 0.48 {
                "moody ocean twilight"
            } else {
                "coastal mist"
            }
        }
        211..=255 => {
            if luma < 0.45 {
                "blue hour twilight"
            } else {
                "overcast horizon"
            }
        }
        256..=335 => "twilight dusk sky",
        _ => "atmospheric landscape",
    }
    .into()
}

fn search_pexels(
    client: &Client,
    api_key: &str,
    query: &str,
    color_hex: Option<&str>,
    aspect: Option<f64>,
    limit: usize,
) -> Result<Vec<ReferenceItem>, String> {
    let mut url =
        reqwest::Url::parse("https://api.pexels.com/v1/search").map_err(|e| e.to_string())?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("query", query.trim());
        pairs.append_pair("per_page", &limit.clamp(1, 30).to_string());
        if let Some(hex) = color_hex {
            if parse_hex_rgb(hex).is_some() {
                pairs.append_pair("color", hex);
            }
        }
        if let Some(a) = aspect {
            if a > 1.25 {
                pairs.append_pair("orientation", "landscape");
            } else if a < 0.80 {
                pairs.append_pair("orientation", "portrait");
            } else {
                pairs.append_pair("orientation", "square");
            }
        }
    }
    let resp = client
        .get(url)
        .header(reqwest::header::AUTHORIZATION, api_key)
        .send()
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().map_err(|e| e.to_string())?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    if let Some(photos) = body.get("photos").and_then(Value::as_array) {
        for entry in photos {
            let Some(id) = entry.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let Some(src) = entry.get("src") else {
                continue;
            };
            let Some(thumb_url) = src
                .get("medium")
                .or_else(|| src.get("small"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let image_url = src
                .get("large2x")
                .or_else(|| src.get("large"))
                .or_else(|| src.get("original"))
                .and_then(Value::as_str)
                .unwrap_or(thumb_url);
            let width = entry.get("width").and_then(Value::as_u64).map(|v| v as u32);
            let height = entry
                .get("height")
                .and_then(Value::as_u64)
                .map(|v| v as u32);
            let item_aspect = match (width, height) {
                (Some(w), Some(h)) if h > 0 => {
                    Some((w as f64 / h as f64 * 1000.0).round() / 1000.0)
                }
                _ => None,
            };
            let title = entry
                .get("alt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Pexels photograph")
                .to_string();
            items.push(ReferenceItem {
                id: format!("pexels:{id}"),
                source: "pexels".into(),
                title,
                thumb_url: thumb_url.to_string(),
                image_url: image_url.to_string(),
                source_url: entry.get("url").and_then(Value::as_str).map(String::from),
                creator: entry
                    .get("photographer")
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
                tags: Vec::new(),
                accent_color: entry
                    .get("avg_color")
                    .and_then(Value::as_str)
                    .map(String::from),
                colours: entry
                    .get("avg_color")
                    .and_then(Value::as_str)
                    .map(|c| vec![c.to_string()])
                    .unwrap_or_default(),
                local_path: None,
            });
        }
    }
    Ok(items)
}

fn urlencoding_segment(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

// ------------------------------------------------------------------ Cleveland Museum of Art (CC0)

fn museum_keyword_from_hsl(hsl: [u16; 3], analysis: Option<&ImageAnalysis>) -> &'static str {
    let [h, s, l] = hsl;
    let luma = analysis.map(|a| a.avg_luma).unwrap_or(l as f32 / 100.0);
    if s < 15 {
        return if luma < 0.40 { "night" } else { "landscape" };
    }
    match h {
        0..=22 | 336..=360 => "sunset",
        23..=55 => "field",
        56..=155 => "forest",
        156..=205 => "sea",
        206..=255 => {
            if luma < 0.45 {
                "twilight"
            } else {
                "coast"
            }
        }
        256..=335 => "dusk",
        _ => "landscape",
    }
}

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
        0..=22 | 336..=360 => {
            if luma < 0.4 {
                "crimson dusk"
            } else {
                "warm sunset"
            }
        }
        23..=55 => {
            if luma < 0.45 {
                "amber dusk"
            } else {
                "golden light"
            }
        }
        56..=155 => {
            if luma < 0.45 {
                "deep forest"
            } else {
                "botanical nature"
            }
        }
        156..=205 => {
            if luma < 0.45 {
                "twilight sea"
            } else {
                "coastal mist"
            }
        }
        206..=255 => {
            if luma < 0.45 {
                "blue twilight"
            } else {
                "overcast sky"
            }
        }
        256..=335 => {
            if luma < 0.45 {
                "violet night"
            } else {
                "pastel dusk"
            }
        }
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
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                })
                .map(|v| v as u32);
            let height = web_img
                .and_then(|w| w.get("height"))
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                })
                .map(|v| v as u32);
            let aspect = match (width, height) {
                (Some(w), Some(h)) if h > 0 => {
                    Some((w as f64 / h as f64 * 1000.0).round() / 1000.0)
                }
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
                colours: Vec::new(),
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
    let mut url =
        reqwest::Url::parse("https://api.openverse.org/v1/images/").map_err(|e| e.to_string())?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("q", query);
        pairs.append_pair("page_size", &limit.clamp(1, 30).to_string());
        pairs.append_pair("mature", "false");
        if !query_wants_illustration(query) {
            pairs.append_pair("category", "photograph");
        }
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
            let height = entry
                .get("height")
                .and_then(Value::as_u64)
                .map(|v| v as u32);
            let item_aspect = match (width, height) {
                (Some(w), Some(h)) if h > 0 => {
                    Some((w as f64 / h as f64 * 1000.0).round() / 1000.0)
                }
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
                colours: Vec::new(),
                local_path: None,
            });
        }
    }
    Ok(items)
}

// ------------------------------------------------------------------ Arette visual search engine

fn arette_is_loopback(base_url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(base_url) else {
        return false;
    };
    matches!(
        parsed.host_str().map(|h| h.to_ascii_lowercase()).as_deref(),
        Some("127.0.0.1") | Some("localhost") | Some("::1") | Some("[::1]")
    )
}

fn validate_arette_id(raw: &str) -> Result<String, String> {
    let id = raw.trim().trim_start_matches("arette:");
    if id.is_empty()
        || id.len() > 160
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        || id.contains("..")
    {
        return Err("invalid Arette image id".into());
    }
    Ok(id.to_string())
}

fn build_arette_client(base_url: &str, timeout_secs: u64) -> Result<Client, String> {
    let mut builder = Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::limited(3))
        .user_agent(REF_USER_AGENT);
    if arette_is_loopback(base_url) {
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| format!("could not initialize Arette client: {e}"))
}

/// Fetch a full-size Arette image as a `data:` URI for Spacebar big preview inside the webview
/// (where CSP and Bearer auth prevent loading Arette full-size URLs directly in an <img> tag).
pub fn fetch_arette_image_data_url(conn: &Connection, raw_id: &str) -> Result<String, String> {
    let base_url = get_arette_url(conn);
    let token = get_arette_token(conn);
    let (bytes, content_type) = arette_fetch_file(&base_url, token.as_deref(), raw_id)?;
    let mime = match content_type.as_deref() {
        Some("image/jpeg") | Some("image/jpg") => "image/jpeg",
        Some("image/webp") => "image/webp",
        Some("image/gif") => "image/gif",
        Some("image/bmp") => "image/bmp",
        Some("image/png") => "image/png",
        _ => "image/jpeg",
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

fn arette_http_error(
    status: reqwest::StatusCode,
    retry_after: Option<&str>,
    body_text: &str,
) -> String {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return "API key missing or rejected — check Settings.".into();
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        if let Some(secs) = retry_after.map(str::trim).filter(|s| !s.is_empty()) {
            return format!("Too many requests — try again in {secs}s.");
        }
        return "Too many requests — try again in a moment.".into();
    }
    if let Ok(value) = serde_json::from_str::<Value>(body_text) {
        if let Some(message) = value["error"]["message"].as_str() {
            return message.to_string();
        }
    }
    format!("Arette returned HTTP {status}")
}

fn arette_get_json(
    base_url: &str,
    token: Option<&str>,
    path: &str,
    timeout_secs: u64,
) -> Result<Value, String> {
    let client = build_arette_client(base_url, timeout_secs)?;
    let mut req = client.get(format!("{base_url}{path}"));
    if let Some(tok) = token.filter(|s| !s.is_empty()) {
        req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let reply = req
        .send()
        .map_err(|_| format!("Cannot reach Arette at {base_url}"))?;
    let status = reply.status();
    let retry_after = reply
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let text = reply.text().map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(arette_http_error(status, retry_after.as_deref(), &text));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| format!("Arette returned unexpected response (HTTP {status})"))?;
    if let Some(message) = value["error"]["message"].as_str() {
        return Err(message.to_string());
    }
    Ok(value)
}

fn arette_post_json(
    base_url: &str,
    token: Option<&str>,
    path: &str,
    body: &Value,
    timeout_secs: u64,
) -> Result<Value, String> {
    let client = build_arette_client(base_url, timeout_secs)?;
    let mut req = client
        .post(format!("{base_url}{path}"))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    if let Some(tok) = token.filter(|s| !s.is_empty()) {
        req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let reply = req
        .send()
        .map_err(|_| format!("Cannot reach Arette at {base_url}"))?;
    let status = reply.status();
    let retry_after = reply
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let text = reply.text().map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(arette_http_error(status, retry_after.as_deref(), &text));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| format!("Arette returned unexpected response (HTTP {status})"))?;
    if let Some(message) = value["error"]["message"].as_str() {
        return Err(message.to_string());
    }
    Ok(value)
}

/// Fetch a full-size Arette image as bytes via GET /v1/images/{id}/file (works for both local
/// 127.0.0.1 and remote HTTPS Arette servers without depending on shared disk paths).
fn arette_fetch_file(
    base_url: &str,
    token: Option<&str>,
    raw_id: &str,
) -> Result<(Vec<u8>, Option<String>), String> {
    let id = validate_arette_id(raw_id)?;
    let client = build_arette_client(base_url, 45)?;
    let mut req = client.get(format!("{base_url}/v1/images/{id}/file"));
    if let Some(tok) = token.filter(|s| !s.is_empty()) {
        req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let reply = req
        .send()
        .map_err(|_| format!("Cannot reach Arette at {base_url}"))?;
    let status = reply.status();
    let retry_after = reply
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let content_type = reply
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        });
    let bytes = reply
        .bytes()
        .map_err(|error| format!("could not read image from Arette: {error}"))?;
    if !status.is_success() {
        let body_str = String::from_utf8_lossy(&bytes);
        return Err(arette_http_error(status, retry_after.as_deref(), &body_str));
    }
    if bytes.is_empty() {
        return Err("Arette returned an empty image".into());
    }
    if bytes.len() > MAX_REMOTE_IMAGE_BYTES {
        return Err("Arette image exceeds the 25 MB limit".into());
    }
    Ok((bytes.to_vec(), content_type))
}

struct AretteSearchOutput {
    items: Vec<ReferenceItem>,
    estimated: Option<usize>,
    themes: Option<Vec<Vec<usize>>>,
}

fn load_cached_arette_fingerprint(
    conn: &Connection,
    canonical_path: &str,
    mtime: i64,
    server_key: &str,
) -> Option<(String, bool)> {
    conn.query_row(
        "SELECT mtime, fingerprint, exact FROM arette_fingerprints WHERE path = ?1 AND server = ?2",
        params![canonical_path, server_key],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)? != 0,
            ))
        },
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|(cached_mtime, fp, exact)| {
        if cached_mtime == mtime && !fp.is_empty() {
            Some((fp, exact))
        } else {
            None
        }
    })
}

fn store_cached_arette_fingerprint(
    conn: &Connection,
    canonical_path: &str,
    mtime: i64,
    server_key: &str,
    fingerprint: &str,
    exact: bool,
) {
    let _ = conn.execute(
        "INSERT INTO arette_fingerprints (path, mtime, server, fingerprint, exact)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(path, server) DO UPDATE SET
           mtime = excluded.mtime,
           fingerprint = excluded.fingerprint,
           exact = excluded.exact",
        params![
            canonical_path,
            mtime,
            server_key,
            fingerprint,
            if exact { 1i64 } else { 0i64 }
        ],
    );
}

fn clear_cached_arette_fingerprints(conn: &Connection, server_key: &str) {
    let _ = conn.execute(
        "DELETE FROM arette_fingerprints WHERE server = ?1",
        params![server_key],
    );
}

/// Resolve local seed image paths into compact cached `arette1:` fingerprints for remote Arette
/// servers so repeated searches send ~4 KB strings instead of re-uploading JPEGs. Uses a local
/// `--measure-only` GPU helper first when configured, otherwise caches fingerprints from the
/// remote server's `/v1/fingerprints` endpoint.
#[allow(clippy::too_many_arguments)]
fn resolve_remote_arette_likes(
    conn: &Connection,
    base_url: &str,
    token: Option<&str>,
    helper_url: &str,
    seed_paths: &[String],
    allowed_roots: &[PathBuf],
    allow_cache: bool,
) -> Vec<String> {
    let root_refs: Vec<&Path> = allowed_roots.iter().map(PathBuf::as_path).collect();
    let has_helper = !helper_url.trim().is_empty();
    let helper_is_local = has_helper && arette_is_loopback(helper_url);
    let mut slots: Vec<Option<String>> = vec![None; seed_paths.len()];
    // (slot_index, canonical_path, mtime, original_path)
    let mut missing: Vec<(usize, String, i64, String)> = Vec::new();
    let mut upgradeable: Vec<(usize, String, i64, String)> = Vec::new();

    for (idx, path_str) in seed_paths.iter().enumerate() {
        if path_str.starts_with("data:")
            || path_str.starts_with("http://")
            || path_str.starts_with("https://")
            || path_str.starts_with("arette1:")
        {
            slots[idx] = Some(path_str.clone());
            continue;
        }
        let Ok(canonical) = fs::canonicalize(path_str) else {
            continue;
        };
        let permitted = root_refs.iter().any(|root| {
            fs::canonicalize(root)
                .map(|canon_root| canonical.starts_with(&canon_root))
                .unwrap_or(false)
        });
        if !permitted {
            continue;
        }
        let canon_str = canonical.to_string_lossy().to_string();
        let mtime = file_mtime_ms(&canonical);
        if allow_cache {
            if let Some((fp, exact)) =
                load_cached_arette_fingerprint(conn, &canon_str, mtime, base_url)
            {
                slots[idx] = Some(fp);
                if !exact && has_helper {
                    upgradeable.push((idx, canon_str, mtime, path_str.clone()));
                }
                continue;
            }
        }
        missing.push((idx, canon_str, mtime, path_str.clone()));
    }

    // 1. If a local `--measure-only` GPU helper is configured, ask it for exact fingerprints first.
    if has_helper && (!missing.is_empty() || !upgradeable.is_empty()) {
        let mut to_measure = Vec::new();
        to_measure.extend(missing.iter().cloned());
        to_measure.extend(upgradeable.iter().cloned());
        let helper_inputs: Vec<String> = to_measure
            .iter()
            .filter_map(|(_, canon, _, orig)| {
                if helper_is_local {
                    Some(canon.clone())
                } else {
                    vision::load_image_source(orig, &root_refs)
                        .ok()
                        .and_then(|img| vision::encode_image_for_mcp(&img, 512).ok())
                        .map(|enc| format!("data:{};base64,{}", enc.mime_type, enc.base64))
                }
            })
            .collect();
        if helper_inputs.len() == to_measure.len() && !helper_inputs.is_empty() {
            let wait_secs = if to_measure.len() > 1 { 15 } else { 0 };
            let body = json!({ "images": helper_inputs, "wait": wait_secs });
            if let Ok(resp) = arette_post_json(helper_url, None, "/v1/fingerprints", &body, 30) {
                if let Some(fps) = resp.get("fingerprints").and_then(Value::as_array) {
                    for ((idx, canon, mtime, _), entry) in to_measure.iter().zip(fps.iter()) {
                        if let Some(fp) = entry.get("fingerprint").and_then(Value::as_str) {
                            let exact =
                                entry.get("exact").and_then(Value::as_bool).unwrap_or(false);
                            store_cached_arette_fingerprint(
                                conn, canon, *mtime, base_url, fp, exact,
                            );
                            slots[*idx] = Some(fp.to_string());
                        }
                    }
                }
            }
        }
    }

    // 2. For any still-uncached local images, encode to 512px JPEG data URIs and ask the remote
    //    server's `/v1/fingerprints` once so subsequent searches never re-upload images.
    let still_missing: Vec<(usize, String, i64, String)> = missing
        .into_iter()
        .filter(|(idx, _, _, _)| slots[*idx].is_none())
        .collect();
    if !still_missing.is_empty() {
        let mut encoded_pairs: Vec<(usize, String, i64, String)> = Vec::new();
        for (idx, canon, mtime, orig) in still_missing {
            if let Ok(img) = vision::load_image_source(&orig, &root_refs) {
                if let Ok(enc) = vision::encode_image_for_mcp(&img, 512) {
                    encoded_pairs.push((
                        idx,
                        canon,
                        mtime,
                        format!("data:{};base64,{}", enc.mime_type, enc.base64),
                    ));
                }
            }
        }
        if !encoded_pairs.is_empty() {
            let data_uris: Vec<&str> = encoded_pairs
                .iter()
                .map(|(_, _, _, u)| u.as_str())
                .collect();
            let body = json!({ "images": data_uris, "wait": 0 });
            if let Ok(resp) = arette_post_json(base_url, token, "/v1/fingerprints", &body, 30) {
                if let Some(fps) = resp.get("fingerprints").and_then(Value::as_array) {
                    for ((idx, canon, mtime, data_uri), entry) in
                        encoded_pairs.iter().zip(fps.iter())
                    {
                        if let Some(fp) = entry.get("fingerprint").and_then(Value::as_str) {
                            let exact =
                                entry.get("exact").and_then(Value::as_bool).unwrap_or(false);
                            store_cached_arette_fingerprint(
                                conn, canon, *mtime, base_url, fp, exact,
                            );
                            slots[*idx] = Some(fp.to_string());
                        } else {
                            slots[*idx] = Some(data_uri.clone());
                        }
                    }
                }
            } else {
                for (idx, _, _, data_uri) in encoded_pairs {
                    slots[idx] = Some(data_uri);
                }
            }
        }
    }

    slots.into_iter().flatten().collect()
}

#[allow(clippy::too_many_arguments)]
fn search_arette(
    conn: &Connection,
    base_url: &str,
    token: Option<&str>,
    helper_url: &str,
    assets_dir: &Path,
    ref_folders: &[String],
    query: &str,
    seed_paths: &[String],
    req: &ReferenceQuery,
    limit: usize,
) -> Result<AretteSearchOutput, String> {
    let loopback = arette_is_loopback(base_url);
    let mut allowed_roots: Vec<PathBuf> = vec![assets_dir.to_path_buf()];
    for folder in ref_folders {
        allowed_roots.push(PathBuf::from(folder));
    }

    let build_likes = |allow_cache: bool| -> Vec<String> {
        if let Some(raw_id) = req.seed_arette_id.as_deref() {
            if let Ok(clean_id) = validate_arette_id(raw_id) {
                return vec![clean_id];
            }
        }
        if !seed_paths.is_empty() {
            let capped: Vec<String> = seed_paths.iter().take(40).cloned().collect();
            if loopback {
                return capped;
            }
            return resolve_remote_arette_likes(
                conn,
                base_url,
                token,
                helper_url,
                &capped,
                &allowed_roots,
                allow_cache,
            );
        }
        if let Some(seed_url) = req
            .seed_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return vec![seed_url.to_string()];
        }
        Vec::new()
    };

    let likes = build_likes(true);
    let trimmed_text = query.trim();
    let clean_colours: Vec<String> = req
        .colours
        .iter()
        .map(|c| c.trim().to_string())
        .filter(|c| parse_hex_rgb(c).is_some())
        .take(5)
        .collect();
    if likes.is_empty() && trimmed_text.is_empty() && clean_colours.is_empty() {
        return Ok(AretteSearchOutput {
            items: Vec::new(),
            estimated: None,
            themes: None,
        });
    }

    let build_body = |like_list: &[String]| -> Value {
        let mut body = json!({
            "limit": limit.clamp(1, 48),
            "inline_thumbs": true,
        });
        if !like_list.is_empty() {
            body["like"] = json!(like_list);
        }
        if !trimmed_text.is_empty() {
            body["text"] = json!(trimmed_text);
        }
        if !clean_colours.is_empty() {
            body["colours"] = json!(clean_colours);
        }
        if let Some(kind) = req
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
        {
            body["kind"] = json!(kind);
        }
        if let Some(avoid_raw) = req
            .avoid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let avoid_list: Vec<String> = avoid_raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if !avoid_list.is_empty() {
                body["avoid"] = json!(avoid_list);
            }
        }
        if let Some(look) = req.look.filter(|v| v.is_finite()) {
            body["look"] = json!(look.clamp(0.0, 1.0));
        }
        if let Some(variety) = req.variety.filter(|v| v.is_finite()) {
            body["variety"] = json!(variety.clamp(0.0, 1.0));
        }
        if let Some(blend) = req.blend.filter(|v| v.is_finite()) {
            body["blend"] = json!(blend.clamp(0.0, 1.0));
        }
        if !req.exclude.is_empty() {
            let clean_excl: Vec<String> = req
                .exclude
                .iter()
                .filter_map(|id| validate_arette_id(id).ok())
                .take(1500)
                .collect();
            if !clean_excl.is_empty() {
                body["exclude"] = json!(clean_excl);
                body["offset"] = json!(0);
            }
        }
        if let Some(wait) = req.wait {
            body["wait"] = json!(wait.min(60));
        }
        body
    };

    // First search on a new board can measure pictures once, so keep a generous 120s timeout.
    let body = build_body(&likes);
    let found = match arette_post_json(base_url, token, "/v1/search", &body, 120) {
        Ok(resp) => resp,
        Err(err) if !loopback && err.to_ascii_lowercase().contains("fingerprint") => {
            // If Arette upgraded its fingerprint version (e.g. arette1 -> arette2), drop cached
            // fingerprints for this server and retry once transparently.
            clear_cached_arette_fingerprints(conn, base_url);
            let fresh_likes = build_likes(false);
            let retry_body = build_body(&fresh_likes);
            arette_post_json(base_url, token, "/v1/search", &retry_body, 120)?
        }
        Err(err) => return Err(err),
    };

    let estimated = found
        .get("estimated")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .filter(|&v| v > 0);
    let themes = found.get("themes").and_then(Value::as_array).map(|groups| {
        groups
            .iter()
            .filter_map(|g| {
                g.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_u64)
                        .map(|n| n as usize)
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>()
    });
    let items = found["items"].as_array().cloned().unwrap_or_default();
    let parsed_items = items
        .iter()
        .filter_map(|item| {
            let raw_id = item["id"].as_str()?.trim();
            if raw_id.is_empty() {
                return None;
            }
            let title = item["title"]
                .as_str()
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let thumb_url = item["thumb"].as_str().unwrap_or_default().to_string();
            let url_str = item["url"].as_str().map(str::trim).unwrap_or_default();
            let image_url = if !url_str.is_empty() {
                url_str.to_string()
            } else {
                format!("{base_url}/v1/images/{raw_id}/file")
            };
            let source_url = if url_str.starts_with("http://") || url_str.starts_with("https://") {
                Some(url_str.to_string())
            } else {
                None
            };
            let width = item["width"].as_u64().map(|v| v as u32);
            let height = item["height"].as_u64().map(|v| v as u32);
            let aspect = match (width, height) {
                (Some(w), Some(h)) if h > 0 => {
                    Some((w as f64 / h as f64 * 1000.0).round() / 1000.0)
                }
                _ => None,
            };
            let similarity = item["score"]
                .as_f64()
                .map(|v| ((v as f32).clamp(0.0, 1.0) * 100.0).round() / 100.0);
            let colours: Vec<String> = item["colours"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .take(5)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let accent_color = colours.first().cloned();
            let creator = item["source"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            Some(ReferenceItem {
                id: format!("arette:{raw_id}"),
                source: "arette".into(),
                title,
                thumb_url,
                image_url,
                source_url,
                creator,
                width,
                height,
                aspect,
                similarity,
                arena_block_id: None,
                arena_channel_slug: None,
                arena_channel_title: None,
                tags: Vec::new(),
                accent_color,
                colours,
                local_path: None,
            })
        })
        .collect();

    Ok(AretteSearchOutput {
        items: parsed_items,
        estimated,
        themes,
    })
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

    #[test]
    fn snaps_mood_colors_to_wallhaven_palette() {
        assert_eq!(nearest_wallhaven_hex((0x68, 0x0a, 0x08)), "660000");
        assert_eq!(nearest_wallhaven_hex((0x9c, 0x6a, 0x36)), "996633");
        assert_eq!(nearest_wallhaven_hex((0x44, 0x45, 0x54)), "424153");
    }

    #[test]
    fn validates_arette_urls_and_ids() {
        assert_eq!(normalize_arette_url("").unwrap(), DEFAULT_ARETTE_URL);
        assert_eq!(
            normalize_arette_url("https://arette.example.com/").unwrap(),
            "https://arette.example.com"
        );
        assert_eq!(normalize_optional_arette_url("").unwrap(), "");
        assert_eq!(
            normalize_optional_arette_url("http://127.0.0.1:8791/").unwrap(),
            "http://127.0.0.1:8791"
        );
        assert!(normalize_arette_url("ftp://example.com").is_err());
        assert!(arette_is_loopback("http://127.0.0.1:8790"));
        assert!(arette_is_loopback("http://localhost:8790"));
        assert!(!arette_is_loopback("https://arette.example.com"));
        assert!(!arette_is_loopback("http://10.0.0.5:8790"));
        assert_eq!(validate_arette_id("arette:abc_123-4").unwrap(), "abc_123-4");
        assert!(validate_arette_id("../etc/passwd").is_err());
        assert!(validate_arette_id("foo/bar").is_err());
        assert!(arette_http_error(reqwest::StatusCode::UNAUTHORIZED, None, "").contains("API key"));
        assert!(
            arette_http_error(reqwest::StatusCode::TOO_MANY_REQUESTS, Some("7"), "").contains("7s")
        );
    }
}
