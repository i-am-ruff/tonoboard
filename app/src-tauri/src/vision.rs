// Pure-Rust visual analysis, similarity fingerprinting and board/contact-sheet rendering.
// Shared between the desktop Tauri app (Inspiration Plaque) and the khaoyu-board-mcp server.

use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageEncoder, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Cursor;
use std::path::Path;

pub const SIGNATURE_LEN: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageAnalysis {
    pub width: u32,
    pub height: u32,
    pub aspect: f64,
    pub palette: Vec<String>,
    pub dominant_hsl: [u16; 3],
    pub avg_luma: f32,
    pub avg_sat: f32,
    pub contrast: f32,
    pub mood_tags: Vec<String>,
    pub signature: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EncodedImage {
    pub mime_type: String,
    pub base64: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderMode {
    Canvas,
    ContactSheet,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardLegendEntry {
    pub index: usize,
    pub card_id: String,
    pub card_type: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caption: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub palette: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

/// Decode raw image bytes (PNG, JPEG, WebP, GIF, BMP).
pub fn decode_image_bytes(bytes: &[u8]) -> Result<DynamicImage, String> {
    image::load_from_memory(bytes).map_err(|error| format!("could not decode image: {error}"))
}

/// Decode an image from a local file path or data: URI.
pub fn load_image_source(src: &str, allowed_roots: &[&Path]) -> Result<DynamicImage, String> {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return Err("image source is empty".into());
    }
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, payload) = rest
            .split_once(',')
            .ok_or_else(|| "invalid data URI".to_string())?;
        if meta.contains(";base64") {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(payload.trim().as_bytes())
                .map_err(|error| format!("invalid base64 image: {error}"))?;
            return decode_image_bytes(&bytes);
        }
        return Err("only base64 raster data URIs can be decoded".into());
    }
    let path = Path::new(trimmed);
    let canonical =
        fs::canonicalize(path).map_err(|error| format!("cannot read image: {error}"))?;
    if !allowed_roots.is_empty() {
        let allowed = allowed_roots.iter().any(|root| {
            fs::canonicalize(root)
                .map(|canon_root| canonical.starts_with(&canon_root))
                .unwrap_or(false)
        });
        if !allowed {
            return Err("image path is outside allowed asset directories".into());
        }
    }
    let bytes = fs::read(&canonical).map_err(|error| format!("cannot read image: {error}"))?;
    decode_image_bytes(&bytes)
}

/// Analyze a decoded image into its dimensions, 5-color mood palette, dominant HSL, mood tags and
/// 64-float visual fingerprint for local similarity ranking.
pub fn analyze_dynamic_image(img: &DynamicImage) -> ImageAnalysis {
    let (width, height) = img.dimensions();
    let aspect = if height > 0 {
        (width as f64 / height as f64 * 1000.0).round() / 1000.0
    } else {
        1.0
    };

    let small = img.resize_exact(48, 48, FilterType::Triangle).to_rgb8();
    type ColorBucketMap = HashMap<(u8, u8, u8), (u32, u64, u64, u64, f32)>;
    let mut hue_bins = [0.0f32; 12];
    let mut luma_bins = [0.0f32; 4];
    let mut sat_bins = [0.0f32; 4];
    let mut buckets: ColorBucketMap = HashMap::new();

    let mut luma_sum = 0.0f32;
    let mut luma_sq_sum = 0.0f32;
    let mut sat_sum = 0.0f32;
    let mut warm_weight = 0.0f32;
    let mut cool_weight = 0.0f32;
    let total_pixels = (48 * 48) as f32;

    for pixel in small.pixels() {
        let [r, g, b] = pixel.0;
        let (h, s, l) = rgb_to_hsl(r, g, b);
        let luma = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32) / 255.0;
        luma_sum += luma;
        luma_sq_sum += luma * luma;
        sat_sum += s;

        if s > 0.08 {
            let h_bin = (((h / 30.0).floor() as usize) % 12).min(11);
            hue_bins[h_bin] += 0.25 + s;
            if !(75.0..=275.0).contains(&h) {
                warm_weight += s;
            } else if (150.0..=265.0).contains(&h) {
                cool_weight += s;
            }
        }
        let l_bin = ((l * 3.999) as usize).min(3);
        let s_bin = ((s * 3.999) as usize).min(3);
        luma_bins[l_bin] += 1.0;
        sat_bins[s_bin] += 1.0;

        let key = (r >> 4, g >> 4, b >> 4);
        let entry = buckets.entry(key).or_insert((0, 0, 0, 0, 0.0));
        entry.0 += 1;
        entry.1 += r as u64;
        entry.2 += g as u64;
        entry.3 += b as u64;
        entry.4 += s;
    }

    let avg_luma = luma_sum / total_pixels;
    let variance = (luma_sq_sum / total_pixels - avg_luma * avg_luma).max(0.0);
    let contrast = (variance.sqrt() * 2.4).clamp(0.0, 1.0);
    let avg_sat = sat_sum / total_pixels;

    // Extract 5 perceptually separated palette colors.
    let mut ranked: Vec<(f32, u8, u8, u8, f32)> = buckets
        .into_values()
        .map(|(count, sr, sg, sb, s_sum)| {
            let c = count.max(1) as u64;
            let r = (sr / c) as u8;
            let g = (sg / c) as u8;
            let b = (sb / c) as u8;
            let mean_sat = s_sum / count.max(1) as f32;
            let score = (count as f32) * (0.45 + 0.95 * mean_sat);
            (score, r, g, b, mean_sat)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut chosen: Vec<(u8, u8, u8, f32)> = Vec::new();
    for min_dist in [46.0f32, 24.0f32] {
        for &(_score, r, g, b, sat) in &ranked {
            if chosen.len() >= 5 {
                break;
            }
            let distinct = chosen.iter().all(|&(cr, cg, cb, _)| {
                let dr = r as f32 - cr as f32;
                let dg = g as f32 - cg as f32;
                let db = b as f32 - cb as f32;
                (dr * dr + dg * dg + db * db).sqrt() >= min_dist
            });
            if distinct {
                chosen.push((r, g, b, sat));
            }
        }
        if chosen.len() >= 5 {
            break;
        }
    }
    if chosen.is_empty() {
        let gray = (avg_luma * 255.0).round() as u8;
        chosen.push((gray, gray, gray, 0.0));
    }

    let palette: Vec<String> = chosen
        .iter()
        .map(|&(r, g, b, _)| format!("#{r:02X}{g:02X}{b:02X}"))
        .collect();

    // Pick the most chromatically expressive mood color for HSL color-range queries (e.g. ArtIC).
    let mood_color = chosen
        .iter()
        .max_by(|a, b| {
            let (_, _, la) = rgb_to_hsl(a.0, a.1, a.2);
            let (_, _, lb) = rgb_to_hsl(b.0, b.1, b.2);
            let wa = a.3 * (1.0 - (la - 0.5).abs() * 1.4);
            let wb = b.3 * (1.0 - (lb - 0.5).abs() * 1.4);
            wa.total_cmp(&wb)
        })
        .copied()
        .unwrap_or(chosen[0]);
    let (dh, ds, dl) = rgb_to_hsl(mood_color.0, mood_color.1, mood_color.2);
    let dominant_hsl = [
        (dh.round() as u16) % 360,
        (ds * 100.0).round().clamp(0.0, 100.0) as u8 as u16,
        (dl * 100.0).round().clamp(0.0, 100.0) as u8 as u16,
    ];

    let mut mood_tags = Vec::new();
    if avg_luma < 0.30 {
        mood_tags.push("dark".into());
        mood_tags.push("moody".into());
    } else if avg_luma > 0.68 {
        mood_tags.push("bright".into());
        mood_tags.push("airy".into());
    }
    if avg_sat < 0.12 {
        mood_tags.push("monochrome".into());
    } else if avg_sat < 0.28 {
        mood_tags.push("muted".into());
    } else if avg_sat > 0.50 {
        mood_tags.push("vivid".into());
    }
    if warm_weight > cool_weight * 1.35 && avg_sat >= 0.12 {
        mood_tags.push("warm".into());
    } else if cool_weight > warm_weight * 1.35 && avg_sat >= 0.12 {
        mood_tags.push("cool".into());
    }
    if contrast > 0.58 {
        mood_tags.push("high contrast".into());
    }
    if aspect > 1.25 {
        mood_tags.push("landscape".into());
    } else if aspect < 0.80 {
        mood_tags.push("portrait".into());
    } else {
        mood_tags.push("square".into());
    }

    // Build 64-float visual signature: 20 palette/tone + 36 spatial RGB (3x4) + 8 quadrant stats.
    let mut signature = Vec::with_capacity(SIGNATURE_LEN);
    let hue_norm = hue_bins.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-5);
    for v in hue_bins {
        signature.push(v / hue_norm);
    }
    for v in luma_bins {
        signature.push(v / total_pixels);
    }
    for v in sat_bins {
        signature.push(v / total_pixels);
    }

    let grid = img.resize_exact(4, 3, FilterType::Triangle).to_rgb8();
    for pixel in grid.pixels() {
        signature.push(pixel.0[0] as f32 / 255.0);
        signature.push(pixel.0[1] as f32 / 255.0);
        signature.push(pixel.0[2] as f32 / 255.0);
    }

    // 4 quadrant mean luminance + 4 quadrant luminance standard deviation.
    for qy in 0..2u32 {
        for qx in 0..2u32 {
            let mut q_sum = 0.0f32;
            let mut q_sq = 0.0f32;
            let mut count = 0.0f32;
            for y in (qy * 24)..((qy + 1) * 24) {
                for x in (qx * 24)..((qx + 1) * 24) {
                    let p = small.get_pixel(x, y).0;
                    let y_val =
                        (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32)
                            / 255.0;
                    q_sum += y_val;
                    q_sq += y_val * y_val;
                    count += 1.0;
                }
            }
            let mean = q_sum / count.max(1.0);
            let sd = (q_sq / count.max(1.0) - mean * mean).max(0.0).sqrt();
            signature.push(mean);
            signature.push(sd * 2.0);
        }
    }

    debug_assert_eq!(signature.len(), SIGNATURE_LEN);

    ImageAnalysis {
        width,
        height,
        aspect,
        palette,
        dominant_hsl,
        avg_luma: (avg_luma * 1000.0).round() / 1000.0,
        avg_sat: (avg_sat * 1000.0).round() / 1000.0,
        contrast: (contrast * 1000.0).round() / 1000.0,
        mood_tags,
        signature,
    }
}

pub fn analyze_image_bytes(bytes: &[u8]) -> Result<ImageAnalysis, String> {
    let img = decode_image_bytes(bytes)?;
    Ok(analyze_dynamic_image(&img))
}

pub fn analyze_image_path(path: &Path) -> Result<ImageAnalysis, String> {
    let bytes = fs::read(path).map_err(|error| format!("cannot read image: {error}"))?;
    analyze_image_bytes(&bytes)
}

/// Visual similarity score in [0.0, 1.0] combining hue/tone distribution, L1 spatial RGB layout
/// (sensitive to brightness/mood as well as sky-vs-ground composition) and quadrant exposure/contrast.
pub fn visual_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() < SIGNATURE_LEN || b.len() < SIGNATURE_LEN {
        return 0.0;
    }
    let hue_sim = cosine_sim(&a[0..12], &b[0..12]);
    let luma_hist_sim = cosine_sim(&a[12..16], &b[12..16]);
    let sat_hist_sim = cosine_sim(&a[16..20], &b[16..20]);
    let spatial_l1 = l1_sim(&a[20..56], &b[20..56], 1.85);
    let quad_l1 = l1_sim(&a[56..64], &b[56..64], 2.0);
    (0.28 * hue_sim
        + 0.14 * luma_hist_sim
        + 0.10 * sat_hist_sim
        + 0.34 * spatial_l1
        + 0.14 * quad_l1)
        .clamp(0.0, 1.0)
}

/// Rich visual moodboard similarity in [0.0, 1.0] comparing two full image analyses:
/// hue/tone histogram + exposure/darkness match + mutedness/saturation match + L1 spatial color
/// composition + symmetric perceptual palette distance + gentle orientation alignment.
pub fn visual_match_score(seed: &ImageAnalysis, cand: &ImageAnalysis) -> f32 {
    if seed.signature.len() < SIGNATURE_LEN || cand.signature.len() < SIGNATURE_LEN {
        return 0.0;
    }
    let a = &seed.signature;
    let b = &cand.signature;

    let hue_sim = cosine_sim(&a[0..12], &b[0..12]);
    let luma_hist_sim = cosine_sim(&a[12..16], &b[12..16]);
    let sat_hist_sim = cosine_sim(&a[16..20], &b[16..20]);
    let spatial_l1 = l1_sim(&a[20..56], &b[20..56], 2.1);
    let quad_l1 = l1_sim(&a[56..64], &b[56..64], 2.2);

    let luma_match = (1.0 - (seed.avg_luma - cand.avg_luma).abs() * 2.1).clamp(0.0, 1.0);
    let sat_match = (1.0 - (seed.avg_sat - cand.avg_sat).abs() * 1.65).clamp(0.0, 1.0);
    let palette_sim = palette_similarity(&seed.palette, &cand.palette);

    // For near-monochrome seeds, rely more on exposure/layout/neutrality than noisy hue bins.
    let base = if seed.avg_sat < 0.14 {
        0.08 * hue_sim
            + 0.14 * luma_hist_sim
            + 0.12 * sat_hist_sim
            + 0.22 * luma_match
            + 0.10 * sat_match
            + 0.24 * spatial_l1
            + 0.10 * quad_l1
    } else {
        0.22 * hue_sim
            + 0.08 * luma_hist_sim
            + 0.05 * sat_hist_sim
            + 0.16 * luma_match
            + 0.09 * sat_match
            + 0.23 * spatial_l1
            + 0.07 * quad_l1
            + 0.10 * palette_sim
    };

    let same_orient = (seed.aspect > 1.15 && cand.aspect > 1.15)
        || (seed.aspect < 0.88 && cand.aspect < 0.88)
        || ((0.88..=1.15).contains(&seed.aspect) && (0.88..=1.15).contains(&cand.aspect));
    (0.97 * base + if same_orient { 0.03 } else { 0.0 }).clamp(0.0, 1.0)
}

/// Detect visually near-identical images (e.g. repeated frames or duplicate uploads) so feeds stay
/// diverse while keeping distinct images in the same mood.
pub fn signature_near_duplicate(a: &[f32], b: &[f32]) -> bool {
    if a.len() < SIGNATURE_LEN || b.len() < SIGNATURE_LEN {
        return false;
    }
    let color_sim = cosine_sim(&a[0..20], &b[0..20]);
    let spatial_l1 = l1_sim(&a[20..56], &b[20..56], 1.5);
    color_sim > 0.96 && spatial_l1 > 0.90
}

fn l1_sim(a: &[f32], b: &[f32], scale: f32) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mad = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| (x - y).abs())
        .sum::<f32>()
        / a.len() as f32;
    (1.0 - mad * scale).clamp(0.0, 1.0)
}

/// Perceptually weighted RGB distance in [0.0, 1.0] between two 8-bit colors (0 = identical).
pub fn perceptual_rgb_distance(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
    let rmean = (a.0 as f32 + b.0 as f32) * 0.5;
    let dr = a.0 as f32 - b.0 as f32;
    let dg = a.1 as f32 - b.1 as f32;
    let db = a.2 as f32 - b.2 as f32;
    let dist = (((2.0 + rmean / 256.0) * dr * dr)
        + (4.0 * dg * dg)
        + ((2.0 + (255.0 - rmean) / 256.0) * db * db))
        .sqrt();
    (dist / 765.0).clamp(0.0, 1.0)
}

fn palette_similarity(a: &[String], b: &[String]) -> f32 {
    let pa: Vec<(u8, u8, u8)> = a
        .iter()
        .filter_map(|hex| parse_hex_rgba(hex).map(|c| (c.0[0], c.0[1], c.0[2])))
        .collect();
    let pb: Vec<(u8, u8, u8)> = b
        .iter()
        .filter_map(|hex| parse_hex_rgba(hex).map(|c| (c.0[0], c.0[1], c.0[2])))
        .collect();
    if pa.is_empty() || pb.is_empty() {
        return 0.5;
    }
    let avg_a_to_b = pa
        .iter()
        .map(|&ca| {
            pb.iter()
                .map(|&cb| perceptual_rgb_distance(ca, cb))
                .fold(1.0f32, f32::min)
        })
        .sum::<f32>()
        / pa.len() as f32;
    let avg_b_to_a = pb
        .iter()
        .map(|&cb| {
            pa.iter()
                .map(|&ca| perceptual_rgb_distance(ca, cb))
                .fold(1.0f32, f32::min)
        })
        .sum::<f32>()
        / pb.len() as f32;
    (1.0 - (avg_a_to_b + avg_b_to_a) * 1.15).clamp(0.0, 1.0)
}

/// Blend multiple image analyses into one collective visual DNA (for few-image or whole-board
/// vibe discovery). Averages visual signatures, computes saturation-weighted circular mean hue,
/// merges distinct palette colors round-robin across inputs and keeps consensus mood tags.
pub fn blend_analyses(list: &[ImageAnalysis]) -> Option<ImageAnalysis> {
    if list.is_empty() {
        return None;
    }
    if list.len() == 1 {
        return Some(list[0].clone());
    }
    let n = list.len() as f32;
    let mut sig = vec![0.0f32; SIGNATURE_LEN];
    let mut sin_h = 0.0f32;
    let mut cos_h = 0.0f32;
    let mut s_sum = 0.0f32;
    let mut l_sum = 0.0f32;
    let mut avg_luma = 0.0f32;
    let mut avg_sat = 0.0f32;
    let mut contrast = 0.0f32;
    let mut aspect_sum = 0.0f64;

    for item in list {
        if item.signature.len() >= SIGNATURE_LEN {
            for (slot, val) in sig.iter_mut().zip(item.signature.iter()) {
                *slot += *val;
            }
        }
        let rad = (item.dominant_hsl[0] as f32).to_radians();
        let weight = 0.2 + (item.dominant_hsl[1] as f32 / 100.0);
        sin_h += rad.sin() * weight;
        cos_h += rad.cos() * weight;
        s_sum += item.dominant_hsl[1] as f32;
        l_sum += item.dominant_hsl[2] as f32;
        avg_luma += item.avg_luma;
        avg_sat += item.avg_sat;
        contrast += item.contrast;
        aspect_sum += item.aspect;
    }
    for v in &mut sig {
        *v /= n;
    }
    let hue_norm = sig[0..12]
        .iter()
        .map(|v| v * v)
        .sum::<f32>()
        .sqrt()
        .max(1e-5);
    for v in &mut sig[0..12] {
        *v /= hue_norm;
    }

    let mut mean_h = sin_h.atan2(cos_h).to_degrees();
    if mean_h < 0.0 {
        mean_h += 360.0;
    }
    let dominant_hsl = [
        (mean_h.round() as u16) % 360,
        (s_sum / n).round().clamp(0.0, 100.0) as u16,
        (l_sum / n).round().clamp(0.0, 100.0) as u16,
    ];

    // Pick up to 5 perceptually distinct colors round-robin so every selected image contributes.
    let mut palette: Vec<String> = Vec::new();
    let mut palette_rgb: Vec<(u8, u8, u8)> = Vec::new();
    let max_p = list.iter().map(|a| a.palette.len()).max().unwrap_or(0);
    for slot in 0..max_p {
        for item in list {
            if palette.len() >= 5 {
                break;
            }
            if let Some(hex) = item.palette.get(slot) {
                if let Some(rgba) = parse_hex_rgba(hex) {
                    let (r, g, b) = (rgba.0[0], rgba.0[1], rgba.0[2]);
                    let distinct = palette_rgb.iter().all(|&(cr, cg, cb)| {
                        let dr = r as f32 - cr as f32;
                        let dg = g as f32 - cg as f32;
                        let db = b as f32 - cb as f32;
                        (dr * dr + dg * dg + db * db).sqrt() >= 36.0
                    });
                    if distinct {
                        palette.push(hex.clone());
                        palette_rgb.push((r, g, b));
                    }
                }
            }
        }
    }
    if palette.is_empty() {
        palette = list[0].palette.clone();
    }

    let mut tag_counts: HashMap<String, usize> = HashMap::new();
    for item in list {
        for tag in &item.mood_tags {
            if matches!(tag.as_str(), "landscape" | "portrait" | "square") {
                continue;
            }
            *tag_counts.entry(tag.clone()).or_insert(0) += 1;
        }
    }
    let threshold = list.len().div_ceil(2);
    let mut mood_pairs: Vec<(String, usize)> = tag_counts
        .into_iter()
        .filter(|(_, count)| *count >= threshold)
        .collect();
    mood_pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mood_tags: Vec<String> = mood_pairs.into_iter().take(5).map(|(t, _)| t).collect();

    Some(ImageAnalysis {
        width: (list.iter().map(|a| a.width as f32).sum::<f32>() / n).round() as u32,
        height: (list.iter().map(|a| a.height as f32).sum::<f32>() / n).round() as u32,
        aspect: ((aspect_sum / list.len() as f64) * 1000.0).round() / 1000.0,
        palette,
        dominant_hsl,
        avg_luma: ((avg_luma / n) * 1000.0).round() / 1000.0,
        avg_sat: ((avg_sat / n) * 1000.0).round() / 1000.0,
        contrast: ((contrast / n) * 1000.0).round() / 1000.0,
        mood_tags,
        signature: sig,
    })
}

fn cosine_sim(a: &[f32], b: &[f32]) -> f32 {
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = (na * nb).sqrt();
    if denom < 1e-6 {
        0.0
    } else {
        (dot / denom).clamp(0.0, 1.0)
    }
}

/// Resize an image to fit within `max_px` and encode as base64 JPEG (or PNG if transparent).
pub fn encode_image_for_mcp(img: &DynamicImage, max_px: u32) -> Result<EncodedImage, String> {
    let cap = max_px.clamp(64, 2048);
    let (w, h) = img.dimensions();
    let resized = if w > cap || h > cap {
        img.resize(cap, cap, FilterType::Triangle)
    } else {
        img.clone()
    };
    let (rw, rh) = resized.dimensions();
    let has_alpha =
        resized.color().has_alpha() && resized.to_rgba8().pixels().step_by(7).any(|p| p.0[3] < 250);

    let mut out = Cursor::new(Vec::new());
    let mime_type = if has_alpha {
        let rgba = resized.to_rgba8();
        let encoder = PngEncoder::new(&mut out);
        encoder
            .write_image(&rgba, rw, rh, image::ExtendedColorType::Rgba8)
            .map_err(|error| format!("could not encode PNG: {error}"))?;
        "image/png".to_string()
    } else {
        let rgb = resized.to_rgb8();
        let mut encoder = JpegEncoder::new_with_quality(&mut out, 84);
        encoder
            .encode(&rgb, rw, rh, image::ExtendedColorType::Rgb8)
            .map_err(|error| format!("could not encode JPEG: {error}"))?;
        "image/jpeg".to_string()
    };
    let base64 = base64::engine::general_purpose::STANDARD.encode(out.into_inner());
    Ok(EncodedImage {
        mime_type,
        base64,
        width: rw,
        height: rh,
    })
}

/// Render a board document into a visual overview image (spatial canvas or numbered contact sheet)
/// plus a structured legend mapping `#N` badges back to card IDs.
pub fn render_board_overview(
    doc: &Value,
    assets_dir: &Path,
    mode: RenderMode,
    max_width: u32,
) -> Result<(EncodedImage, Vec<BoardLegendEntry>), String> {
    let cards = visible_board_cards(doc);
    let target_w = max_width.clamp(480, 1800);
    if cards.is_empty() {
        let mut canvas = RgbaImage::from_pixel(640, 320, Rgba([22, 23, 27, 255]));
        draw_badge(&mut canvas, 240, 146, "EMPTY BOARD", 2);
        let encoded = encode_image_for_mcp(&DynamicImage::ImageRgba8(canvas), 640)?;
        return Ok((encoded, Vec::new()));
    }

    match mode {
        RenderMode::ContactSheet => render_board_contact_sheet(&cards, assets_dir, target_w),
        RenderMode::Canvas => render_board_canvas(doc, &cards, assets_dir, target_w),
    }
}

fn render_board_contact_sheet(
    cards: &[&Value],
    assets_dir: &Path,
    target_w: u32,
) -> Result<(EncodedImage, Vec<BoardLegendEntry>), String> {
    // Prefer visual cards when present; fall back to all cards on text-only boards.
    let visual: Vec<&Value> = cards
        .iter()
        .copied()
        .filter(|card| {
            matches!(
                card.get("type").and_then(Value::as_str).unwrap_or(""),
                "image" | "color" | "section" | "board"
            ) || card
                .get("headerImage")
                .and_then(Value::as_str)
                .map(|s| !s.is_empty())
                .unwrap_or(false)
        })
        .collect();
    let list: Vec<&Value> = if visual.is_empty() {
        cards.to_vec()
    } else {
        visual
    };
    let capped: Vec<&Value> = list.into_iter().take(48).collect();
    let cols: u32 = match capped.len() {
        1 => 1,
        2 => 2,
        3..=6 => 3,
        7..=20 => 4,
        _ => 5,
    };
    let pad = 16u32;
    let gap = 12u32;
    let cell_w = ((target_w.saturating_sub(pad * 2 + gap * (cols - 1))) / cols).clamp(140, 360);
    let cell_h = ((cell_w as f32) * 0.82).round() as u32;
    let rows = (capped.len() as u32).div_ceil(cols);
    let canvas_w = pad * 2 + cols * cell_w + gap * (cols - 1);
    let canvas_h = (pad * 2 + rows * cell_h + gap * rows.saturating_sub(1)).clamp(200, 2400);

    let mut canvas = RgbaImage::from_pixel(canvas_w, canvas_h, Rgba([20, 21, 25, 255]));
    let mut legend = Vec::with_capacity(capped.len());

    for (idx, card) in capped.iter().enumerate() {
        let col = (idx as u32) % cols;
        let row = (idx as u32) / cols;
        let x0 = (pad + col * (cell_w + gap)) as i32;
        let y0 = (pad + row * (cell_h + gap)) as i32;
        if y0 + (cell_h as i32) > canvas_h as i32 {
            break;
        }
        let number = idx + 1;
        let card_palette = paint_card_tile(&mut canvas, card, x0, y0, cell_w, cell_h, assets_dir);
        draw_badge(&mut canvas, x0 + 6, y0 + 6, &format!("#{number}"), 2);
        legend.push(legend_entry(number, card, card_palette));
    }

    let encoded = encode_image_for_mcp(&DynamicImage::ImageRgba8(canvas), target_w)?;
    Ok((encoded, legend))
}

fn render_board_canvas(
    doc: &Value,
    cards: &[&Value],
    assets_dir: &Path,
    target_w: u32,
) -> Result<(EncodedImage, Vec<BoardLegendEntry>), String> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for card in cards {
        let (x, y, w, h) = card_rect(card);
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x + w);
        max_y = max_y.max(y + h);
    }
    let content_w = (max_x - min_x).max(1.0);
    let content_h = (max_y - min_y).max(1.0);
    let pad = 28.0f64;
    let canvas_w = target_w;
    let ideal_h = ((content_h / content_w) * (canvas_w as f64 - pad * 2.0) + pad * 2.0).round();
    let canvas_h = (ideal_h as u32).clamp(420, 1400);

    let scale = ((canvas_w as f64 - pad * 2.0) / content_w)
        .min((canvas_h as f64 - pad * 2.0) / content_h)
        .min(1.0);
    let offset_x = (canvas_w as f64 - content_w * scale) / 2.0;
    let offset_y = (canvas_h as f64 - content_h * scale) / 2.0;

    let bg = doc
        .get("view")
        .and_then(|v| v.get("background"))
        .and_then(Value::as_str)
        .and_then(parse_hex_rgba)
        .unwrap_or(Rgba([20, 21, 25, 255]));
    let mut canvas = RgbaImage::from_pixel(canvas_w, canvas_h, bg);

    // Subtle spatial dot grid so canvas structure reads clearly.
    let dot_color = if bg.0[0] as u16 + bg.0[1] as u16 + bg.0[2] as u16 > 380 {
        Rgba([190, 192, 198, 255])
    } else {
        Rgba([42, 44, 50, 255])
    };
    for y in (16..canvas_h).step_by(24) {
        for x in (16..canvas_w).step_by(24) {
            canvas.put_pixel(x, y, dot_color);
        }
    }

    let mut legend = Vec::with_capacity(cards.len());
    for (idx, card) in cards.iter().enumerate() {
        let (cx, cy, cw, ch) = card_rect(card);
        let px = (offset_x + (cx - min_x) * scale).round() as i32;
        let py = (offset_y + (cy - min_y) * scale).round() as i32;
        let pw = (cw * scale).round().max(12.0) as u32;
        let ph = (ch * scale).round().max(12.0) as u32;
        let number = idx + 1;
        let card_palette = paint_card_tile(&mut canvas, card, px, py, pw, ph, assets_dir);
        let badge_scale = if pw >= 80 && ph >= 52 { 2 } else { 1 };
        draw_badge(
            &mut canvas,
            px + 4,
            py + 4,
            &format!("#{number}"),
            badge_scale,
        );
        legend.push(legend_entry(number, card, card_palette));
    }

    let encoded = encode_image_for_mcp(&DynamicImage::ImageRgba8(canvas), target_w)?;
    Ok((encoded, legend))
}

/// Composite candidate reference thumbnails into one numbered `#1..#N` contact sheet for MCP agents.
pub fn render_reference_contact_sheet(
    items: &[(usize, Option<DynamicImage>, Option<String>)],
    max_width: u32,
) -> Result<EncodedImage, String> {
    let target_w = max_width.clamp(480, 1400);
    if items.is_empty() {
        let mut canvas = RgbaImage::from_pixel(480, 180, Rgba([20, 21, 25, 255]));
        draw_badge(&mut canvas, 170, 78, "NO RESULTS", 2);
        return encode_image_for_mcp(&DynamicImage::ImageRgba8(canvas), 480);
    }
    let cols: u32 = match items.len() {
        1 => 1,
        2 => 2,
        3..=6 => 3,
        _ => 4,
    };
    let pad = 12u32;
    let gap = 10u32;
    let cell_w = ((target_w.saturating_sub(pad * 2 + gap * (cols - 1))) / cols).clamp(140, 320);
    let cell_h = ((cell_w as f32) * 0.78).round() as u32;
    let rows = (items.len() as u32).div_ceil(cols);
    let canvas_w = pad * 2 + cols * cell_w + gap * (cols - 1);
    let canvas_h = (pad * 2 + rows * cell_h + gap * rows.saturating_sub(1)).clamp(160, 2000);

    let mut canvas = RgbaImage::from_pixel(canvas_w, canvas_h, Rgba([20, 21, 25, 255]));
    for (slot, (index, maybe_img, accent_hex)) in items.iter().enumerate() {
        let col = (slot as u32) % cols;
        let row = (slot as u32) / cols;
        let x0 = (pad + col * (cell_w + gap)) as i32;
        let y0 = (pad + row * (cell_h + gap)) as i32;
        if y0 + cell_h as i32 > canvas_h as i32 {
            break;
        }
        let fallback = accent_hex
            .as_deref()
            .and_then(parse_hex_rgba)
            .unwrap_or(Rgba([45, 48, 56, 255]));
        fill_rect(&mut canvas, x0, y0, cell_w, cell_h, fallback);
        if let Some(img) = maybe_img {
            blit_cover(&mut canvas, img, x0, y0, cell_w, cell_h, None);
        }
        stroke_rect(
            &mut canvas,
            x0,
            y0,
            cell_w,
            cell_h,
            Rgba([85, 89, 100, 255]),
        );
        draw_badge(&mut canvas, x0 + 6, y0 + 6, &format!("#{index}"), 2);
    }
    encode_image_for_mcp(&DynamicImage::ImageRgba8(canvas), target_w)
}

fn paint_card_tile(
    canvas: &mut RgbaImage,
    card: &Value,
    x0: i32,
    y0: i32,
    w: u32,
    h: u32,
    assets_dir: &Path,
) -> Vec<String> {
    let card_type = card.get("type").and_then(Value::as_str).unwrap_or("note");
    let mut palette = card_stored_palette(card);

    match card_type {
        "image" => {
            fill_rect(canvas, x0, y0, w, h, Rgba([38, 40, 48, 255]));
            if let Some(src) = card.get("src").and_then(Value::as_str) {
                if let Ok(img) = load_image_source(src, &[assets_dir]) {
                    if palette.is_empty() {
                        palette = analyze_dynamic_image(&img).palette;
                    }
                    let crop = card.get("imageCrop");
                    blit_cover(canvas, &img, x0, y0, w, h, crop);
                }
            }
            stroke_rect(canvas, x0, y0, w, h, Rgba([92, 96, 108, 255]));
        }
        "link" => {
            fill_rect(canvas, x0, y0, w, h, Rgba([36, 38, 44, 255]));
            if let Some(src) = card.get("headerImage").and_then(Value::as_str) {
                if let Ok(img) = load_image_source(src, &[assets_dir]) {
                    if palette.is_empty() {
                        palette = analyze_dynamic_image(&img).palette;
                    }
                    let img_h = (h * 3 / 4).max(8);
                    blit_cover(canvas, &img, x0, y0, w, img_h, card.get("headerImageCrop"));
                }
            }
            stroke_rect(canvas, x0, y0, w, h, Rgba([88, 92, 104, 255]));
        }
        "color" => {
            let swatch = card
                .get("color")
                .and_then(Value::as_str)
                .and_then(parse_hex_rgba)
                .unwrap_or(Rgba([178, 98, 192, 255]));
            if palette.is_empty() {
                if let Some(hex) = card.get("color").and_then(Value::as_str) {
                    palette.push(hex.to_uppercase());
                }
            }
            fill_rect(canvas, x0, y0, w, h, Rgba([34, 35, 40, 255]));
            let swatch_h = (h * 3 / 4).max(8);
            fill_rect(
                canvas,
                x0 + 3,
                y0 + 3,
                w.saturating_sub(6),
                swatch_h.saturating_sub(3),
                swatch,
            );
            stroke_rect(canvas, x0, y0, w, h, Rgba([92, 96, 108, 255]));
        }
        "section" => {
            let raw = card
                .get("sectionColor")
                .and_then(Value::as_str)
                .and_then(parse_hex_rgba)
                .unwrap_or(Rgba([248, 215, 218, 255]));
            let tinted = Rgba([
                ((raw.0[0] as u16 * 45 + 24 * 55) / 100) as u8,
                ((raw.0[1] as u16 * 45 + 25 * 55) / 100) as u8,
                ((raw.0[2] as u16 * 45 + 30 * 55) / 100) as u8,
                255,
            ]);
            fill_rect(canvas, x0, y0, w, h, tinted);
            stroke_rect(canvas, x0, y0, w, h, raw);
        }
        "column" => {
            fill_rect(canvas, x0, y0, w, h, Rgba([30, 32, 37, 255]));
            stroke_rect(canvas, x0, y0, w, h, Rgba([74, 78, 88, 255]));
        }
        "board" => {
            fill_rect(canvas, x0, y0, w, h, Rgba([34, 37, 45, 255]));
            stroke_rect(canvas, x0, y0, w, h, Rgba([112, 120, 140, 255]));
            if w >= 44 && h >= 28 {
                draw_badge(canvas, x0 + 4, y0 + (h as i32) - 15, "BOARD", 1);
            }
        }
        _ => {
            fill_rect(canvas, x0, y0, w, h, Rgba([40, 42, 48, 255]));
            stroke_rect(canvas, x0, y0, w, h, Rgba([82, 86, 98, 255]));
            // Miniature text bars so notes/docs/todos read clearly.
            if w >= 36 && h >= 26 {
                let bar_w = w.saturating_sub(16).min(120);
                fill_rect(
                    canvas,
                    x0 + 8,
                    y0 + (h as i32) / 2,
                    bar_w * 3 / 4,
                    3,
                    Rgba([140, 144, 156, 255]),
                );
                if h >= 42 {
                    fill_rect(
                        canvas,
                        x0 + 8,
                        y0 + (h as i32) / 2 + 7,
                        bar_w / 2,
                        3,
                        Rgba([104, 108, 120, 255]),
                    );
                }
            }
        }
    }
    palette
}

fn blit_cover(
    canvas: &mut RgbaImage,
    src_img: &DynamicImage,
    x0: i32,
    y0: i32,
    dst_w: u32,
    dst_h: u32,
    crop: Option<&Value>,
) {
    if dst_w == 0 || dst_h == 0 {
        return;
    }
    let cropped = if let Some(c) = crop {
        let cx = c
            .get("x")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 0.99);
        let cy = c
            .get("y")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 0.99);
        let cw = c
            .get("w")
            .and_then(Value::as_f64)
            .unwrap_or(1.0)
            .clamp(0.01, 1.0 - cx);
        let ch = c
            .get("h")
            .and_then(Value::as_f64)
            .unwrap_or(1.0)
            .clamp(0.01, 1.0 - cy);
        let (sw, sh) = src_img.dimensions();
        let rx = (cx * sw as f64).round() as u32;
        let ry = (cy * sh as f64).round() as u32;
        let rw = ((cw * sw as f64).round() as u32)
            .max(1)
            .min(sw.saturating_sub(rx));
        let rh = ((ch * sh as f64).round() as u32)
            .max(1)
            .min(sh.saturating_sub(ry));
        src_img.crop_imm(rx, ry, rw, rh)
    } else {
        src_img.clone()
    };
    let fitted = cropped
        .resize_to_fill(dst_w, dst_h, FilterType::Triangle)
        .to_rgba8();
    let (cw, ch) = canvas.dimensions();
    for dy in 0..dst_h {
        let ty = y0 + dy as i32;
        if ty < 0 || ty >= ch as i32 {
            continue;
        }
        for dx in 0..dst_w {
            let tx = x0 + dx as i32;
            if tx < 0 || tx >= cw as i32 {
                continue;
            }
            let p = *fitted.get_pixel(dx, dy);
            if p.0[3] == 255 {
                canvas.put_pixel(tx as u32, ty as u32, p);
            } else if p.0[3] > 0 {
                let dst = *canvas.get_pixel(tx as u32, ty as u32);
                canvas.put_pixel(tx as u32, ty as u32, blend_alpha(dst, p));
            }
        }
    }
}

fn blend_alpha(dst: Rgba<u8>, src: Rgba<u8>) -> Rgba<u8> {
    let a = src.0[3] as u16;
    let inv = 255 - a;
    Rgba([
        ((src.0[0] as u16 * a + dst.0[0] as u16 * inv) / 255) as u8,
        ((src.0[1] as u16 * a + dst.0[1] as u16 * inv) / 255) as u8,
        ((src.0[2] as u16 * a + dst.0[2] as u16 * inv) / 255) as u8,
        255,
    ])
}

fn fill_rect(canvas: &mut RgbaImage, x0: i32, y0: i32, w: u32, h: u32, color: Rgba<u8>) {
    let (cw, ch) = canvas.dimensions();
    let x_start = x0.max(0) as u32;
    let y_start = y0.max(0) as u32;
    let x_end = (x0 + w as i32).min(cw as i32).max(0) as u32;
    let y_end = (y0 + h as i32).min(ch as i32).max(0) as u32;
    for y in y_start..y_end {
        for x in x_start..x_end {
            if color.0[3] == 255 {
                canvas.put_pixel(x, y, color);
            } else {
                let dst = *canvas.get_pixel(x, y);
                canvas.put_pixel(x, y, blend_alpha(dst, color));
            }
        }
    }
}

fn stroke_rect(canvas: &mut RgbaImage, x0: i32, y0: i32, w: u32, h: u32, color: Rgba<u8>) {
    if w == 0 || h == 0 {
        return;
    }
    fill_rect(canvas, x0, y0, w, 1, color);
    fill_rect(canvas, x0, y0 + h as i32 - 1, w, 1, color);
    fill_rect(canvas, x0, y0, 1, h, color);
    fill_rect(canvas, x0 + w as i32 - 1, y0, 1, h, color);
}

fn draw_badge(canvas: &mut RgbaImage, x: i32, y: i32, text: &str, scale: u32) {
    let s = scale.clamp(1, 3) as i32;
    let upper = text.to_ascii_uppercase();
    let chars: Vec<char> = upper.chars().collect();
    if chars.is_empty() {
        return;
    }
    let pad_x = 3 * s;
    let pad_y = 2 * s;
    let glyph_h = 7 * s;
    let advance = 6 * s;
    let text_w = (chars.len() as i32) * advance - s;
    let box_w = (text_w + pad_x * 2) as u32;
    let box_h = (glyph_h + pad_y * 2) as u32;
    fill_rect(canvas, x, y, box_w, box_h, Rgba([12, 13, 17, 230]));
    stroke_rect(canvas, x, y, box_w, box_h, Rgba([235, 236, 240, 210]));
    let fg = Rgba([248, 248, 250, 255]);
    for (idx, ch) in chars.iter().enumerate() {
        let rows = glyph_5x7(*ch);
        let gx = x + pad_x + (idx as i32) * advance;
        let gy = y + pad_y;
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (bits >> (4 - rx)) & 1 == 1 {
                    fill_rect(
                        canvas,
                        gx + rx * s,
                        gy + (ry as i32) * s,
                        s as u32,
                        s as u32,
                        fg,
                    );
                }
            }
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [
            0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
        ],
        '1' => [
            0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        '2' => [
            0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
        ],
        '3' => [
            0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        '4' => [
            0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
        ],
        '5' => [
            0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
        ],
        '6' => [
            0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
        ],
        '7' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
        ],
        '8' => [
            0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
        ],
        '9' => [
            0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
        ],
        '#' => [
            0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010,
        ],
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'C' => [
            0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
        ],
        'D' => [
            0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100,
        ],
        'E' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
        ],
        'F' => [
            0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'G' => [
            0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110,
        ],
        'H' => [
            0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'I' => [
            0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
        ],
        'J' => [
            0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100,
        ],
        'K' => [
            0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001,
        ],
        'L' => [
            0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111,
        ],
        'M' => [
            0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
        ],
        'N' => [
            0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001,
        ],
        'O' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'P' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000,
        ],
        'Q' => [
            0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101,
        ],
        'R' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001,
        ],
        'S' => [
            0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
        ],
        'T' => [
            0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'U' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110,
        ],
        'V' => [
            0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100,
        ],
        'W' => [
            0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001,
        ],
        'X' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001,
        ],
        'Y' => [
            0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100,
        ],
        'Z' => [
            0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111,
        ],
        '-' => [
            0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000,
        ],
        '.' => [
            0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100,
        ],
        _ => [0b00000; 7],
    }
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-5 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - rf).abs() < 1e-5 {
        (gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }
    } else if (max - gf).abs() < 1e-5 {
        (bf - rf) / d + 2.0
    } else {
        (rf - gf) / d + 4.0
    };
    h *= 60.0;
    (h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

pub fn parse_hex_rgba(value: &str) -> Option<Rgba<u8>> {
    let raw = value.trim().strip_prefix('#')?;
    if raw.len() == 6 {
        let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
        let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
        let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
        Some(Rgba([r, g, b, 255]))
    } else if raw.len() == 3 {
        let r = u8::from_str_radix(&raw[0..1], 16).ok()? * 17;
        let g = u8::from_str_radix(&raw[1..2], 16).ok()? * 17;
        let b = u8::from_str_radix(&raw[2..3], 16).ok()? * 17;
        Some(Rgba([r, g, b, 255]))
    } else {
        None
    }
}

fn visible_board_cards(doc: &Value) -> Vec<&Value> {
    let Some(cards) = doc.get("cards").and_then(Value::as_array) else {
        return Vec::new();
    };
    let collapsed: HashSet<&str> = cards
        .iter()
        .filter(|c| c.get("collapsed").and_then(Value::as_bool).unwrap_or(false))
        .filter_map(|c| c.get("id").and_then(Value::as_str))
        .collect();
    let by_id: HashMap<&str, &Value> = cards
        .iter()
        .filter_map(|c| c.get("id").and_then(Value::as_str).map(|id| (id, c)))
        .collect();
    let mut visible: Vec<&Value> = cards
        .iter()
        .filter(|card| {
            let mut parent = card.get("parentId").and_then(Value::as_str);
            let mut guard = 0;
            while let Some(pid) = parent {
                if collapsed.contains(pid) {
                    return false;
                }
                parent = by_id
                    .get(pid)
                    .and_then(|p| p.get("parentId").and_then(Value::as_str));
                guard += 1;
                if guard > 16 {
                    break;
                }
            }
            true
        })
        .collect();
    visible.sort_by_key(|card| z_order_key(card, &by_id));
    visible
}

fn z_order_key(card: &Value, by_id: &HashMap<&str, &Value>) -> i64 {
    let t = card.get("type").and_then(Value::as_str).unwrap_or("");
    let z = card.get("z").and_then(Value::as_f64).unwrap_or(1.0) as i64;
    if t == "section" {
        return 1 + z.clamp(0, 998);
    }
    if let Some(pid) = card.get("parentId").and_then(Value::as_str) {
        let mut root_z = z;
        let mut depth = 0;
        let mut cur = Some(pid);
        while let Some(id) = cur {
            if let Some(parent) = by_id.get(id) {
                root_z = parent.get("z").and_then(Value::as_f64).unwrap_or(1.0) as i64;
                depth += 1;
                cur = parent.get("parentId").and_then(Value::as_str);
            } else {
                break;
            }
            if depth > 16 {
                break;
            }
        }
        let ord = card
            .get("order")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            .clamp(0, 499);
        return root_z * 1000 + if depth <= 1 { 1 + ord } else { 500 + ord };
    }
    z * 1000
}

fn card_rect(card: &Value) -> (f64, f64, f64, f64) {
    let x = card.get("x").and_then(Value::as_f64).unwrap_or(0.0);
    let y = card.get("y").and_then(Value::as_f64).unwrap_or(0.0);
    let w = card
        .get("w")
        .and_then(Value::as_f64)
        .unwrap_or(260.0)
        .max(1.0);
    let h = card
        .get("h")
        .and_then(Value::as_f64)
        .unwrap_or(120.0)
        .max(1.0);
    (x, y, w, h)
}

fn card_stored_palette(card: &Value) -> Vec<String> {
    card.get("palette")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn legend_entry(index: usize, card: &Value, palette: Vec<String>) -> BoardLegendEntry {
    let (x, y, w, h) = card_rect(card);
    let card_id = card
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let card_type = card
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let caption = card
        .get("caption")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let title = card
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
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
    let summary = match card_type.as_str() {
        "image" => caption
            .clone()
            .or_else(|| {
                if tags.is_empty() {
                    None
                } else {
                    Some(tags.join(", "))
                }
            })
            .unwrap_or_else(|| "image".into()),
        "color" => format!(
            "{} {}",
            card.get("color").and_then(Value::as_str).unwrap_or(""),
            card.get("name").and_then(Value::as_str).unwrap_or("")
        )
        .trim()
        .to_string(),
        "note" | "heading" | "document" => card
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(80)
            .collect(),
        _ => title.clone().unwrap_or_else(|| card_type.clone()),
    };

    BoardLegendEntry {
        index,
        card_id,
        card_type,
        x,
        y,
        w,
        h,
        caption,
        title,
        tags,
        palette,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_palette_and_visual_similarity() {
        let dark_teal =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(120, 80, Rgba([28, 64, 78, 255])));
        let dark_blue =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(120, 80, Rgba([30, 58, 86, 255])));
        let bright_pink =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(80, 120, Rgba([245, 160, 210, 255])));

        let a = analyze_dynamic_image(&dark_teal);
        let b = analyze_dynamic_image(&dark_blue);
        let c = analyze_dynamic_image(&bright_pink);

        assert_eq!(a.width, 120);
        assert_eq!(a.height, 80);
        assert!(!a.palette.is_empty());
        assert!(a.mood_tags.contains(&"dark".to_string()));
        assert!(a.mood_tags.contains(&"landscape".to_string()));
        assert!(c.mood_tags.contains(&"bright".to_string()));
        assert!(c.mood_tags.contains(&"portrait".to_string()));
        assert!(
            visual_similarity(&a.signature, &b.signature)
                > visual_similarity(&a.signature, &c.signature) + 0.25
        );

        // Blending two dark cool images preserves their dark mood and stays close to both.
        let blended = blend_analyses(&[a.clone(), b.clone()]).expect("blended analysis");
        assert!(blended.mood_tags.contains(&"dark".to_string()));
        assert!(visual_similarity(&blended.signature, &a.signature) > 0.85);
        assert!(visual_similarity(&blended.signature, &c.signature) < 0.65);

        // Full moodboard score strongly separates dark teal from bright pink and prefers
        // matching sky-over-ground spatial color layout over an inverted composition.
        assert!(visual_match_score(&a, &b) > visual_match_score(&a, &c) + 0.35);
        assert!(signature_near_duplicate(&a.signature, &a.signature));
        assert!(!signature_near_duplicate(&a.signature, &c.signature));

        let mut dark_sky_gold_field = RgbaImage::new(60, 40);
        let mut gold_top_dark_bottom = RgbaImage::new(60, 40);
        for y in 0..40 {
            for x in 0..60 {
                let sky = Rgba([52, 56, 58, 255]);
                let wheat = Rgba([185, 138, 72, 255]);
                dark_sky_gold_field.put_pixel(x, y, if y < 20 { sky } else { wheat });
                gold_top_dark_bottom.put_pixel(x, y, if y < 20 { wheat } else { sky });
            }
        }
        let f1 = analyze_dynamic_image(&DynamicImage::ImageRgba8(dark_sky_gold_field));
        let f2 = analyze_dynamic_image(&DynamicImage::ImageRgba8(gold_top_dark_bottom));
        assert!(visual_match_score(&f1, &f1) > visual_match_score(&f1, &f2) + 0.08);
    }

    #[test]
    fn renders_contact_sheet_and_canvas_overview() {
        let doc = serde_json::json!({
            "id": "b_test",
            "title": "Mood",
            "view": { "background": "#121316" },
            "cards": [
                { "id": "sec1", "type": "section", "x": 0, "y": 0, "w": 600, "h": 400, "z": 1, "sectionColor": "#DDEBF7", "title": "Refs" },
                { "id": "col1", "type": "color", "x": 40, "y": 60, "w": 200, "h": 200, "z": 2, "color": "#4AA3A3", "name": "Teal" },
                { "id": "note1", "type": "note", "x": 280, "y": 60, "w": 220, "h": 120, "z": 3, "text": "Overcast coastal castle" }
            ]
        });
        let (canvas_img, canvas_legend) =
            render_board_overview(&doc, Path::new("."), RenderMode::Canvas, 800).unwrap();
        assert_eq!(canvas_legend.len(), 3);
        assert_eq!(canvas_legend[0].card_id, "sec1");
        assert!(!canvas_img.base64.is_empty());

        let (sheet_img, sheet_legend) =
            render_board_overview(&doc, Path::new("."), RenderMode::ContactSheet, 800).unwrap();
        assert_eq!(sheet_legend.len(), 2); // section + color (visual cards)
        assert!(!sheet_img.base64.is_empty());
    }
}
