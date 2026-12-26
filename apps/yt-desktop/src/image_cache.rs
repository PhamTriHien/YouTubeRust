use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, CornerRadius, Painter, Rect, TextureHandle, TextureId, TextureOptions, pos2};
use image::imageops::FilterType;
use image::{DynamicImage, ImageReader, Limits};
use parking_lot::{Mutex, RwLock};
use tokio::runtime::Runtime;
use tokio::sync::Semaphore;

const MAX_CACHED_TEXTURES: usize = 48;
const MAX_CACHED_BYTES: usize = 10 * 1024 * 1024;
const MAX_CONCURRENT_DOWNLOADS: usize = 4;
const FAILURE_TTL: Duration = Duration::from_secs(60);
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const WIDTH_BUCKETS: &[u32] = &[48, 96, 192, 320, 480, 640, 960];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    url: String,
    max_width: u32,
}

struct TextureEntry {
    handle: TextureHandle,
    bytes: usize,
    last_used: u64,
}

struct CacheInner {
    generation: u64,
    tick: u64,
    texture_count: usize,
    total_bytes: usize,
    textures: HashMap<String, Vec<(u32, TextureEntry)>>,
    in_flight: HashSet<CacheKey>,
    failed: HashMap<CacheKey, Instant>,
    ready: Vec<(CacheKey, ColorImage)>,
}

impl CacheInner {
    fn new() -> Self {
        Self {
            generation: 0,
            tick: 0,
            texture_count: 0,
            total_bytes: 0,
            textures: HashMap::new(),
            in_flight: HashSet::new(),
            failed: HashMap::new(),
            ready: Vec::new(),
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    fn get_texture(&mut self, url: &str, max_width: u32) -> Option<TextureId> {
        let entries = self.textures.get_mut(url)?;
        let (_, entry) = entries.iter_mut().find(|(w, _)| *w == max_width)?;
        self.tick = self.tick.wrapping_add(1);
        entry.last_used = self.tick;
        Some(entry.handle.id())
    }

    fn insert_texture(&mut self, key: CacheKey, handle: TextureHandle, bytes: usize) {
        let ts = self.next_tick();
        let entries = self.textures.entry(key.url).or_default();
        if let Some((_, existing)) = entries.iter_mut().find(|(w, _)| *w == key.max_width) {
            self.total_bytes = self.total_bytes.saturating_sub(existing.bytes);
            *existing = TextureEntry {
                handle,
                bytes,
                last_used: ts,
            };
        } else {
            entries.push((
                key.max_width,
                TextureEntry {
                    handle,
                    bytes,
                    last_used: ts,
                },
            ));
            self.texture_count += 1;
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }

    fn evict_to(&mut self, max_textures: usize, max_bytes: usize) {
        while self.texture_count > max_textures || self.total_bytes > max_bytes {
            let oldest = self
                .textures
                .iter()
                .flat_map(|(url, entries)| {
                    entries
                        .iter()
                        .enumerate()
                        .map(move |(idx, (_, entry))| (entry.last_used, url, idx))
                })
                .min_by_key(|(last_used, _, _)| *last_used)
                .map(|(_, url, idx)| (url.clone(), idx));
            let Some((url, idx)) = oldest else {
                break;
            };
            let mut remove_url = false;
            if let Some(entries) = self.textures.get_mut(&url)
                && idx < entries.len()
            {
                let (_, removed) = entries.swap_remove(idx);
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                self.texture_count = self.texture_count.saturating_sub(1);
                remove_url = entries.is_empty();
            }
            if remove_url {
                self.textures.remove(&url);
            }
        }
    }

    fn evict_if_needed(&mut self) {
        self.evict_to(MAX_CACHED_TEXTURES, MAX_CACHED_BYTES);
    }
}

#[derive(Clone)]
pub struct ImageCache {
    inner: Arc<Mutex<CacheInner>>,
    has_ready: Arc<AtomicBool>,
    http: Arc<RwLock<reqwest::Client>>,
    rt: Arc<Runtime>,
    semaphore: Arc<Semaphore>,
}

impl ImageCache {
    pub fn new(http: reqwest::Client, rt: Arc<Runtime>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CacheInner::new())),
            has_ready: Arc::new(AtomicBool::new(false)),
            http: Arc::new(RwLock::new(http)),
            rt,
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS)),
        }
    }

    pub fn update_http_client(&self, http: reqwest::Client) {
        *self.http.write() = http;
    }

    pub fn get_or_load(
        &self,
        ctx: &egui::Context,
        url: &str,
        max_width: u32,
    ) -> Option<TextureId> {
        let normalized = normalize_image_url(url)?;
        let bucket = bucket_width(max_width);

        let (key, generation) = {
            let mut inner = self.inner.lock();
            if let Some(id) = inner.get_texture(normalized.as_ref(), bucket) {
                return Some(id);
            }

            let key = CacheKey {
                url: normalized.into_owned(),
                max_width: bucket,
            };

            if let Some(&failed_at) = inner.failed.get(&key) {
                if failed_at.elapsed() < FAILURE_TTL {
                    return None;
                }
                inner.failed.remove(&key);
            }

            if inner.in_flight.contains(&key) {
                return None;
            }
            inner.in_flight.insert(key.clone());
            (key, inner.generation)
        };

        let inner_arc = Arc::clone(&self.inner);
        let has_ready_arc = Arc::clone(&self.has_ready);
        let http_arc = Arc::clone(&self.http);
        let sem_arc = Arc::clone(&self.semaphore);
        let ctx_clone = ctx.clone();

        self.rt.spawn(async move {
            let decoded = fetch_and_decode(&http_arc, &sem_arc, &key.url, bucket).await;
            let should_repaint = {
                let mut inner = inner_arc.lock();
                if inner.generation != generation {
                    false
                } else {
                    inner.in_flight.remove(&key);
                    match decoded {
                        Ok(img) => {
                            inner.ready.push((key, img));
                            has_ready_arc.store(true, Ordering::Release);
                            true
                        }
                        Err(err) => {
                            tracing::debug!(url = %key.url, error = %err, "image load failed");
                            inner.failed.insert(key, Instant::now());
                            false
                        }
                    }
                }
            };
            if should_repaint {
                ctx_clone.request_repaint();
            }
        });

        None
    }

    pub fn load_local_image(
        &self,
        ctx: &egui::Context,
        key: &str,
        bytes: &[u8],
        max_width: u32,
    ) -> Option<TextureId> {
        if key.is_empty() || bytes.is_empty() {
            return None;
        }
        let bucket = bucket_width(max_width);
        let local_url = format!("local:{key}");

        {
            let mut inner = self.inner.lock();
            if let Some(id) = inner.get_texture(&local_url, bucket) {
                return Some(id);
            }
        }

        let color_image = decode_color_image(bytes, bucket).ok()?;
        let byte_size = image_rgba_bytes(&color_image);
        let tex_name = format!("local:{key}@{bucket}");
        let handle = ctx.load_texture(tex_name, color_image, TextureOptions::LINEAR);
        let id = handle.id();

        let cache_key = CacheKey {
            url: local_url,
            max_width: bucket,
        };
        let mut inner = self.inner.lock();
        inner.insert_texture(cache_key, handle, byte_size);
        inner.evict_if_needed();
        Some(id)
    }

    pub fn trim_to_budget(&self, max_bytes: usize) {
        let mut inner = self.inner.lock();
        inner.evict_to(MAX_CACHED_TEXTURES, max_bytes);
        inner.failed.retain(|_, at| at.elapsed() < FAILURE_TTL);
        inner.ready.clear();
        inner.ready.shrink_to_fit();
        self.has_ready.store(false, Ordering::Relaxed);
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock();
        inner.generation = inner.generation.wrapping_add(1);
        inner.texture_count = 0;
        inner.total_bytes = 0;
        inner.textures.clear();
        inner.textures.shrink_to_fit();
        inner.in_flight.clear();
        inner.failed.clear();
        inner.ready.clear();
        inner.ready.shrink_to_fit();
        self.has_ready.store(false, Ordering::Relaxed);
    }

    pub fn drain_ready(&self, ctx: &egui::Context) {
        if !self.has_ready.load(Ordering::Acquire) {
            return;
        }
        let (pending, generation) = {
            let mut inner = self.inner.lock();
            self.has_ready.store(false, Ordering::Relaxed);
            if inner.ready.is_empty() {
                return;
            }
            (std::mem::take(&mut inner.ready), inner.generation)
        };

        let uploaded: Vec<(CacheKey, TextureHandle, usize)> = pending
            .into_iter()
            .map(|(key, image)| {
                let byte_size = image_rgba_bytes(&image);
                let name = format!("img:{}@{}", key.url, key.max_width);
                let handle = ctx.load_texture(name, image, TextureOptions::LINEAR);
                (key, handle, byte_size)
            })
            .collect();

        let mut inner = self.inner.lock();
        if inner.generation != generation {
            return;
        }
        for (key, handle, byte_size) in uploaded {
            inner.insert_texture(key, handle, byte_size);
        }
        inner.evict_if_needed();
    }
}

fn image_rgba_bytes(image: &ColorImage) -> usize {
    let [w, h] = image.resolution();
    w.saturating_mul(h).saturating_mul(4)
}

fn normalize_image_url(url: &str) -> Option<Cow<'_, str>> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("//") {
        return Some(Cow::Owned(format!("https://{rest}")));
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return Some(Cow::Borrowed(trimmed));
    }
    None
}

fn bucket_width(max_width: u32) -> u32 {
    if max_width == 0 {
        return 0;
    }
    for &b in WIDTH_BUCKETS {
        if max_width <= b {
            return b;
        }
    }
    *WIDTH_BUCKETS.last().unwrap_or(&960)
}

async fn fetch_and_decode(
    http: &Arc<RwLock<reqwest::Client>>,
    semaphore: &Arc<Semaphore>,
    url: &str,
    max_width: u32,
) -> Result<ColorImage, String> {
    let _permit = semaphore
        .acquire()
        .await
        .map_err(|_| "image download semaphore closed".to_owned())?;

    let client = http.read().clone();
    let resp = client
        .get(url)
        .timeout(FETCH_TIMEOUT)
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }

    if let Some(len) = resp.content_length()
        && len > MAX_IMAGE_BYTES as u64
    {
        return Err(format!("image exceeds max size ({len} bytes)"));
    }

    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.is_empty() {
        return Err("empty image body".to_owned());
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("image body exceeds size limit".to_owned());
    }

    tokio::task::spawn_blocking(move || decode_color_image(&bytes, max_width))
        .await
        .map_err(|e| e.to_string())?
}

fn decode_color_image(bytes: &[u8], max_width: u32) -> Result<ColorImage, String> {
    let mut reader = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);

    let decoded = reader.decode().map_err(|e| e.to_string())?;
    let image = if max_width > 0 && decoded.width() > max_width {
        let target_h = ((u64::from(decoded.height()) * u64::from(max_width))
            / u64::from(decoded.width()))
        .max(1) as u32;
        let resized = decoded.resize_exact(max_width, target_h, FilterType::Triangle);
        drop(decoded);
        resized
    } else {
        decoded
    };

    Ok(match image {
        DynamicImage::ImageRgb8(rgb) => {
            ColorImage::from_rgb([rgb.width() as usize, rgb.height() as usize], rgb.as_raw())
        }
        DynamicImage::ImageLuma8(gray) => {
            ColorImage::from_gray([gray.width() as usize, gray.height() as usize], gray.as_raw())
        }
        other => {
            let rgba = other.into_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
        }
    })
}

#[derive(Debug, Clone, PartialEq)]
struct QrSvgLayout {
    view_w: f32,
    view_h: f32,
    rects: Vec<(f32, f32, f32, f32)>,
}

fn parse_qr_svg_rects(svg: &str) -> Option<QrSvgLayout> {
    let (view_w, view_h) = parse_view_box(svg)?;
    if view_w <= 0.0 || view_h <= 0.0 {
        return None;
    }

    let mut rects = Vec::new();
    let mut cursor = svg;
    while let Some(tag_start) = cursor.find('<') {
        let rest = &cursor[tag_start + 1..];
        let Some(tag_end) = rest.find('>') else {
            break;
        };
        let tag = &rest[..tag_end];
        cursor = &rest[tag_end + 1..];

        if tag.starts_with("path") && tag.as_bytes().get(4).is_some_and(u8::is_ascii_whitespace) {
            if let Some(d_attr) = extract_xml_attr(tag, "d") {
                parse_qr_path_d(d_attr, &mut rects);
            }
        } else if tag.starts_with("rect")
            && tag.as_bytes().get(4).is_some_and(u8::is_ascii_whitespace)
        {
            if is_white_fill(extract_xml_attr(tag, "fill")) {
                continue;
            }
            let x = extract_xml_attr(tag, "x")
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(0.0);
            let y = extract_xml_attr(tag, "y")
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(0.0);
            let Some(w) = extract_xml_attr(tag, "width").and_then(|v| v.parse::<f32>().ok()) else {
                continue;
            };
            let Some(h) = extract_xml_attr(tag, "height").and_then(|v| v.parse::<f32>().ok()) else {
                continue;
            };
            if w > 0.0 && h > 0.0 {
                rects.push((x, y, w, h));
            }
        }
    }

    if rects.is_empty() {
        return None;
    }

    Some(QrSvgLayout {
        view_w,
        view_h,
        rects,
    })
}

fn parse_view_box(svg: &str) -> Option<(f32, f32)> {
    let svg_tag_start = svg.find("<svg")?;
    let rest = &svg[svg_tag_start..];
    let svg_tag_end = rest.find('>')?;
    let tag = &rest[..svg_tag_end];
    let vb = extract_xml_attr(tag, "viewBox")?;
    let nums: Vec<f32> = vb
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    if nums.len() == 4 {
        Some((nums[2], nums[3]))
    } else {
        None
    }
}

fn extract_xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let name_bytes = name.as_bytes();
    let mut i = 0;
    while i + name_bytes.len() + 2 < bytes.len() {
        if bytes[i..].starts_with(name_bytes) {
            let boundary_ok = i == 0 || bytes[i - 1].is_ascii_whitespace();
            let mut j = i + name_bytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if boundary_ok && j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let val_start = j + 1;
                    if let Some(rel_end) = bytes[val_start..].iter().position(|&b| b == quote) {
                        return Some(&tag[val_start..val_start + rel_end]);
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn is_white_fill(fill: Option<&str>) -> bool {
    let Some(raw) = fill else {
        return false;
    };
    let lower = raw.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "#fff" | "#ffffff" | "white" | "none" | "transparent")
}

fn parse_qr_path_d(d: &str, out: &mut Vec<(f32, f32, f32, f32)>) {
    let bytes = d.as_bytes();
    let mut idx = 0usize;
    let mut cur_x = 0.0_f32;
    let mut cur_y = 0.0_f32;
    let mut sub_x = 0.0_f32;
    let mut sub_y = 0.0_f32;
    let mut min_x = 0.0_f32;
    let mut min_y = 0.0_f32;
    let mut max_x = 0.0_f32;
    let mut max_y = 0.0_f32;
    let mut in_subpath = false;

    while idx < bytes.len() {
        skip_path_sep(bytes, &mut idx);
        if idx >= bytes.len() {
            break;
        }
        let cmd = bytes[idx];
        idx += 1;
        match cmd {
            b'M' | b'm' => {
                let Some(x) = next_path_num(d, &mut idx) else {
                    break;
                };
                let Some(y) = next_path_num(d, &mut idx) else {
                    break;
                };
                if cmd == b'M' {
                    cur_x = x;
                    cur_y = y;
                } else {
                    cur_x += x;
                    cur_y += y;
                }
                sub_x = cur_x;
                sub_y = cur_y;
                min_x = cur_x;
                max_x = cur_x;
                min_y = cur_y;
                max_y = cur_y;
                in_subpath = true;
            }
            b'h' => {
                if let Some(dx) = next_path_num(d, &mut idx) {
                    cur_x += dx;
                    min_x = min_x.min(cur_x);
                    max_x = max_x.max(cur_x);
                }
            }
            b'H' => {
                if let Some(x) = next_path_num(d, &mut idx) {
                    cur_x = x;
                    min_x = min_x.min(cur_x);
                    max_x = max_x.max(cur_x);
                }
            }
            b'v' => {
                if let Some(dy) = next_path_num(d, &mut idx) {
                    cur_y += dy;
                    min_y = min_y.min(cur_y);
                    max_y = max_y.max(cur_y);
                }
            }
            b'V' => {
                if let Some(y) = next_path_num(d, &mut idx) {
                    cur_y = y;
                    min_y = min_y.min(cur_y);
                    max_y = max_y.max(cur_y);
                }
            }
            b'z' | b'Z' if in_subpath => {
                let w = max_x - min_x;
                let h = max_y - min_y;
                if w > 0.0 && h > 0.0 {
                    out.push((min_x, min_y, w, h));
                }
                cur_x = sub_x;
                cur_y = sub_y;
                in_subpath = false;
            }
            _ => {}
        }
    }
}

fn skip_path_sep(bytes: &[u8], idx: &mut usize) {
    while *idx < bytes.len() && (bytes[*idx].is_ascii_whitespace() || bytes[*idx] == b',') {
        *idx += 1;
    }
}

fn next_path_num(s: &str, idx: &mut usize) -> Option<f32> {
    let bytes = s.as_bytes();
    skip_path_sep(bytes, idx);
    let start = *idx;
    if *idx < bytes.len() && (bytes[*idx] == b'-' || bytes[*idx] == b'+') {
        *idx += 1;
    }
    let mut has_digit = false;
    while *idx < bytes.len() && (bytes[*idx].is_ascii_digit() || bytes[*idx] == b'.') {
        if bytes[*idx].is_ascii_digit() {
            has_digit = true;
        }
        *idx += 1;
    }
    if !has_digit {
        *idx = start;
        return None;
    }
    s[start..*idx].parse::<f32>().ok()
}

pub fn draw_qr_svg(painter: &Painter, rect: Rect, svg: &str) {
    let side = rect.width().min(rect.height()).max(1.0);
    let qr_rect = Rect::from_center_size(rect.center(), egui::vec2(side, side));

    painter.rect_filled(qr_rect, CornerRadius::same(8), Color32::WHITE);

    let Some(layout) = parse_qr_svg_rects(svg) else {
        return;
    };

    let scale_x = qr_rect.width() / layout.view_w;
    let scale_y = qr_rect.height() / layout.view_h;
    let origin = qr_rect.min;

    for (x, y, w, h) in layout.rects {
        let min = pos2((origin.x + x * scale_x).floor(), (origin.y + y * scale_y).floor());
        let max = pos2(
            (origin.x + (x + w) * scale_x).ceil(),
            (origin.y + (y + h) * scale_y).ceil(),
        );
        painter.rect_filled(Rect::from_min_max(min, max), CornerRadius::ZERO, Color32::BLACK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_qr_svg_rects_handles_store_path_svg() {
        let svg = yt_store::qr::render_svg("yt-sync://192.168.1.50:54321/123456")
            .expect("yt_store::qr::render_svg should render valid QR");
        let parsed = parse_qr_svg_rects(&svg).expect("should parse path-based QR SVG");
        assert_eq!(parsed.view_w, 37.0);
        assert_eq!(parsed.view_h, 37.0);
        assert!(!parsed.rects.is_empty());
        // Top-left finder pattern starts at quiet zone offset (4, 4) with width 7
        assert!(parsed.rects.contains(&(4.0, 4.0, 7.0, 1.0)));
    }

    #[test]
    fn parse_qr_svg_rects_handles_rect_elements_and_skips_background() {
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 29 29"><rect x="0" y="0" width="29" height="29" fill="#ffffff"/><rect x="4" y="4" width="7" height="1" fill="#000000"/><rect x="4" y="5" width="1" height="1" fill="#000000"/></svg>"##;
        let parsed = parse_qr_svg_rects(svg).expect("should parse rect-based QR SVG");
        assert_eq!(parsed.view_w, 29.0);
        assert_eq!(parsed.view_h, 29.0);
        assert_eq!(parsed.rects, vec![(4.0, 4.0, 7.0, 1.0), (4.0, 5.0, 1.0, 1.0)]);
    }

    #[test]
    fn parse_qr_svg_rects_rejects_empty_or_invalid_svg() {
        assert!(parse_qr_svg_rects("").is_none());
        assert!(parse_qr_svg_rects("<svg viewBox=\"0 0 0 0\"></svg>").is_none());
        assert!(
            parse_qr_svg_rects(
                "<svg viewBox=\"0 0 21 21\"><rect width=\"21\" height=\"21\" fill=\"#ffffff\"/></svg>"
            )
            .is_none()
        );
    }

    #[test]
    fn bucket_width_caps_at_960_and_rgba_bytes_calculates_exact_size() {
        assert_eq!(bucket_width(0), 0);
        assert_eq!(bucket_width(32), 48);
        assert_eq!(bucket_width(320), 320);
        assert_eq!(bucket_width(1280), 960);
        assert_eq!(bucket_width(4096), 960);
        let img = ColorImage::new([10, 20], vec![Color32::BLACK; 200]);
        assert_eq!(image_rgba_bytes(&img), 800);
    }
}
