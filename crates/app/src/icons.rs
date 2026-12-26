use crate::theme;
use egui::{Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

const MAX_TEXTURES: usize = 256;
const MAX_ICON_DIM: u32 = 96;

enum IconEvent {
    Loaded {
        key: String,
        rgba: Vec<u8>,
        width: u32,
        height: u32,
    },
    Failed {
        key: String,
    },
}

/// Async, disk-cached, LRU-capped icon loader for official PoE2 / poe.ninja / poe2db item art.
/// Caps in-memory textures to 256 entries at <= 96x96 px and never evicts icons used in the last 2 frames.
pub struct IconCache {
    cache_dir: PathBuf,
    textures: HashMap<String, egui::TextureHandle>,
    last_used: HashMap<String, u64>,
    frame_id: u64,
    in_flight: HashSet<String>,
    failed: HashSet<String>,
    tx: Sender<IconEvent>,
    rx: Receiver<IconEvent>,
}

impl IconCache {
    pub fn new(cache_dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            cache_dir,
            textures: HashMap::new(),
            last_used: HashMap::new(),
            frame_id: 1,
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            tx,
            rx,
        }
    }

    pub fn begin_frame(&mut self) {
        self.frame_id = self.frame_id.wrapping_add(1).max(1);
    }

    fn insert_loaded_texture(
        &mut self,
        ctx: &egui::Context,
        key: String,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) {
        let img = egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], rgba);
        let tex = ctx.load_texture(key.clone(), img, egui::TextureOptions::LINEAR);
        self.textures.insert(key.clone(), tex);
        self.last_used.insert(key, self.frame_id);

        let cutoff = self.frame_id.saturating_sub(2);
        while self.textures.len() > MAX_TEXTURES {
            let candidate = self
                .textures
                .keys()
                .filter_map(|k| {
                    let used = self.last_used.get(k).copied().unwrap_or(0);
                    (used < cutoff).then_some((used, k))
                })
                .min_by_key(|(used, _)| *used)
                .map(|(_, k)| k.clone());
            if let Some(evict) = candidate {
                self.textures.remove(&evict);
                self.last_used.remove(&evict);
            } else {
                break;
            }
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                IconEvent::Loaded {
                    key,
                    rgba,
                    width,
                    height,
                } => {
                    self.in_flight.remove(&key);
                    self.insert_loaded_texture(ctx, key, &rgba, width, height);
                }
                IconEvent::Failed { key } => {
                    self.in_flight.remove(&key);
                    self.failed.insert(key);
                }
            }
        }
    }

    pub fn get_or_request(
        &mut self,
        key_name: &str,
        direct_url: Option<String>,
        poe2db_name: Option<String>,
        http: &reqwest::Client,
        rt: &tokio::runtime::Handle,
        ctx: &egui::Context,
    ) -> Option<egui::TextureId> {
        let key = safe_cache_key(key_name);
        if key.is_empty() {
            return None;
        }
        if let Some(tex) = self.textures.get(&key) {
            self.last_used.insert(key, self.frame_id);
            return Some(tex.id());
        }
        if self.in_flight.contains(&key) || self.failed.contains(&key) {
            return None;
        }

        self.in_flight.insert(key.clone());
        let cache_dir = self.cache_dir.clone();
        let tx = self.tx.clone();
        let http = http.clone();
        let ctx = ctx.clone();

        rt.spawn(async move {
            let result = fetch_and_decode(&cache_dir, &key, direct_url, poe2db_name, &http).await;
            match result {
                Some((rgba, width, height)) => {
                    let _ = tx.send(IconEvent::Loaded {
                        key,
                        rgba,
                        width,
                        height,
                    });
                }
                None => {
                    let _ = tx.send(IconEvent::Failed { key });
                }
            }
            ctx.request_repaint();
        });

        None
    }
}

async fn fetch_and_decode(
    cache_dir: &PathBuf,
    key: &str,
    direct_url: Option<String>,
    poe2db_name: Option<String>,
    http: &reqwest::Client,
) -> Option<(Vec<u8>, u32, u32)> {
    let webp_path = cache_dir.join(format!("{}.webp", key));
    let png_path = cache_dir.join(format!("{}.png", key));

    let bytes = if let Ok(b) = fs::read(&webp_path) {
        b
    } else if let Ok(b) = fs::read(&png_path) {
        b
    } else {
        let mut downloaded: Option<(Vec<u8>, bool)> = None;

        if let Some(url) = direct_url {
            if let Ok(resp) = http.get(&url).send().await {
                if resp.status().is_success() {
                    let is_webp = url.to_ascii_lowercase().contains(".webp");
                    if let Ok(b) = resp.bytes().await {
                        if !b.is_empty() {
                            downloaded = Some((b.to_vec(), is_webp));
                        }
                    }
                }
            }
        }

        if downloaded.is_none() {
            if let Some(name) = poe2db_name {
                if let Some(img_url) = scrape_poe2db_icon_url(&name, http).await {
                    if let Ok(resp) = http.get(&img_url).send().await {
                        if resp.status().is_success() {
                            let is_webp = img_url.to_ascii_lowercase().contains(".webp");
                            if let Ok(b) = resp.bytes().await {
                                if !b.is_empty() {
                                    downloaded = Some((b.to_vec(), is_webp));
                                }
                            }
                        }
                    }
                }
            }
        }

        let (raw, is_webp) = downloaded?;
        let _ = fs::create_dir_all(cache_dir);
        let save_path = if is_webp || is_webp_magic(&raw) {
            &webp_path
        } else {
            &png_path
        };
        let _ = fs::write(save_path, &raw);
        raw
    };

    let mut img = image::load_from_memory(&bytes).ok()?;
    if img.width() > MAX_ICON_DIM || img.height() > MAX_ICON_DIM {
        img = img.thumbnail(MAX_ICON_DIM, MAX_ICON_DIM);
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((rgba.into_raw(), w, h))
}

async fn scrape_poe2db_icon_url(item_name: &str, http: &reqwest::Client) -> Option<String> {
    let cleaned: String = item_name
        .trim()
        .replace(['\'', ','], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_");
    if cleaned.is_empty() {
        return None;
    }
    let url = format!("https://poe2db.tw/us/{}", cleaned);
    let resp = http.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let html = resp.text().await.ok()?;

    // Primary: og:image meta tag (verified to point straight to cdn.poe2db.tw/image/Art/2DItems/...).
    if let Some(og_idx) = html.find("property=\"og:image\"") {
        let tail = &html[og_idx..];
        if let Some(c_idx) = tail.find("content=\"") {
            let start = c_idx + 9;
            if let Some(end) = tail[start..].find('"') {
                let candidate = &tail[start..start + end];
                if candidate.starts_with("https://cdn.poe2db.tw/image/") {
                    return Some(candidate.to_string());
                }
            }
        }
    }

    // Fallback: first 2DItems image URL.
    if let Some(pos) = html.find("https://cdn.poe2db.tw/image/Art/2DItems/") {
        let tail = &html[pos..];
        let end = tail
            .find(['"', '\'', ' ', '>', ')'])
            .unwrap_or(tail.len().min(200));
        return Some(tail[..end].to_string());
    }

    None
}

fn is_webp_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

pub fn safe_cache_key(name: &str) -> String {
    name.trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .trim_matches('_')
        .to_string()
}

/// Renders a recessed PoE2 dark item-art slot preserving the artwork's aspect ratio.
pub fn draw_item_icon(
    ui: &mut egui::Ui,
    tex: Option<egui::TextureId>,
    size: f32,
    border_color: Color32,
    fallback_label: &str,
) {
    let frame = egui::Frame::new()
        .fill(theme::BG_SLOT)
        .stroke(Stroke::new(1.0_f32, border_color))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(3));
    frame.show(ui, |ui| {
        let inner = (size - 8.0).max(16.0);
        ui.set_min_size(Vec2::splat(inner));
        ui.set_max_size(Vec2::splat(inner));
        ui.centered_and_justified(|ui| {
            if let Some(tex_id) = tex {
                ui.add(
                    egui::Image::new(egui::load::SizedTexture::new(tex_id, Vec2::splat(inner)))
                        .fit_to_exact_size(Vec2::splat(inner))
                        .maintain_aspect_ratio(true),
                );
            } else {
                let ch = fallback_label
                    .chars()
                    .next()
                    .map(|c| c.to_ascii_uppercase().to_string())
                    .unwrap_or_else(|| "?".to_string());
                ui.label(
                    RichText::new(ch)
                        .size((inner * 0.45).max(11.0))
                        .strong()
                        .color(theme::GOLD_DIM),
                );
            }
        });
    });
}

/// Renders a small inline currency icon (e.g. Exalted or Divine Orb).
pub fn draw_inline_icon(ui: &mut egui::Ui, tex: Option<egui::TextureId>, size: f32) {
    if let Some(tex_id) = tex {
        ui.add(
            egui::Image::new(egui::load::SizedTexture::new(tex_id, Vec2::splat(size)))
                .fit_to_exact_size(Vec2::splat(size))
                .maintain_aspect_ratio(true),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{IconCache, MAX_TEXTURES};
    use std::path::PathBuf;

    #[test]
    fn lru_refreshes_on_hit_and_never_evicts_active_frame_icons() {
        let ctx = egui::Context::default();
        let mut cache = IconCache::new(PathBuf::from("."));
        let px = [255u8, 255, 255, 255];

        // Frame 1: load two hot icons and many cold ones.
        cache.insert_loaded_texture(&ctx, "exalted_orb".to_string(), &px, 1, 1);
        cache.insert_loaded_texture(&ctx, "divine_orb".to_string(), &px, 1, 1);
        for i in 0..20 {
            cache.insert_loaded_texture(&ctx, format!("cold_{}", i), &px, 1, 1);
        }

        // Advance several frames, touch the hot icons, and push past MAX_TEXTURES.
        for _ in 0..5 {
            cache.begin_frame();
        }
        cache
            .last_used
            .insert("exalted_orb".to_string(), cache.frame_id);
        cache
            .last_used
            .insert("divine_orb".to_string(), cache.frame_id);
        for i in 0..(MAX_TEXTURES + 10) {
            cache.insert_loaded_texture(&ctx, format!("item_{}", i), &px, 1, 1);
        }

        assert!(cache.textures.contains_key("exalted_orb"));
        assert!(cache.textures.contains_key("divine_orb"));
        assert!(!cache.textures.contains_key("cold_0"));
        assert!(
            cache.textures.len() > MAX_TEXTURES,
            "same-frame icons must not evict each other"
        );

        // Advance 3 frames with no touches, then load one new icon to evict stale ones down to cap.
        for _ in 0..3 {
            cache.begin_frame();
        }
        cache
            .last_used
            .insert("exalted_orb".to_string(), cache.frame_id);
        cache
            .last_used
            .insert("divine_orb".to_string(), cache.frame_id);
        cache.insert_loaded_texture(&ctx, "fresh_final".to_string(), &px, 1, 1);

        assert_eq!(cache.textures.len(), MAX_TEXTURES);
        assert!(cache.textures.contains_key("exalted_orb"));
        assert!(cache.textures.contains_key("divine_orb"));
        assert!(cache.textures.contains_key("fresh_final"));
    }
}
