//! Bounded asynchronous thumbnail loader and `egui` texture cache.
//!
//! Caps decoded textures in memory (`MAX_CACHED_TEXTURES`) so browsing long YouTube feeds
//! cannot cause unbounded RAM growth.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc;

use eframe::egui;

/// Maximum number of thumbnail textures kept resident in GPU/RAM at once.
const MAX_CACHED_TEXTURES: usize = 28;

/// Decoded thumbnail message delivered from background HTTP workers to the UI thread.
struct DecodedThumb {
    url: String,
    image: Option<egui::ColorImage>,
}

/// Manages asynchronous downloading, decoding, and bounded caching of video thumbnails.
pub struct ThumbnailCache {
    textures: HashMap<String, egui::TextureHandle>,
    order: VecDeque<String>,
    in_flight: HashSet<String>,
    failed: HashSet<String>,
    tx: mpsc::Sender<DecodedThumb>,
    rx: mpsc::Receiver<DecodedThumb>,
}

impl ThumbnailCache {
    /// Creates an empty `ThumbnailCache`.
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            textures: HashMap::new(),
            order: VecDeque::new(),
            in_flight: HashSet::new(),
            failed: HashSet::new(),
            tx,
            rx,
        }
    }

    /// Drains any thumbnails decoded by background tasks and uploads them as `egui` textures.
    pub fn poll_uploads(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            self.in_flight.remove(&msg.url);
            match msg.image {
                Some(color_img) => {
                    let handle = ctx.load_texture(
                        format!("thumb:{}", msg.url),
                        color_img,
                        egui::TextureOptions::LINEAR,
                    );
                    if !self.textures.contains_key(&msg.url) {
                        self.order.push_back(msg.url.clone());
                    }
                    self.textures.insert(msg.url, handle);
                    while self.textures.len() > MAX_CACHED_TEXTURES {
                        if let Some(evict) = self.order.pop_front() {
                            self.textures.remove(&evict);
                        }
                    }
                }
                None => {
                    self.failed.insert(msg.url);
                }
            }
        }
    }

    /// Returns the cached `TextureId` for `url`, or schedules an async download if not yet loaded.
    pub fn get_or_request(
        &mut self,
        url: &str,
        http: &reqwest::Client,
        rt: &tokio::runtime::Handle,
        ctx: &egui::Context,
    ) -> Option<egui::TextureId> {
        if let Some(handle) = self.textures.get(url) {
            return Some(handle.id());
        }
        if url.is_empty() || self.in_flight.contains(url) || self.failed.contains(url) {
            return None;
        }

        self.in_flight.insert(url.to_string());
        let url_owned = url.to_string();
        let http = http.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();

        rt.spawn(async move {
            let decoded = fetch_and_decode(&http, &url_owned).await;
            let _ = tx.send(DecodedThumb {
                url: url_owned,
                image: decoded,
            });
            repaint_ctx.request_repaint();
        });

        None
    }
}

/// Downloads an image URL and decodes it (JPEG/PNG/WebP) into an `egui::ColorImage`.
async fn fetch_and_decode(http: &reqwest::Client, url: &str) -> Option<egui::ColorImage> {
    let resp = http.get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    let dyn_img = image::load_from_memory(&bytes).ok()?;
    // Resize thumbnails down to 240x135 to keep decoded RGBA texture memory compact.
    let img = if dyn_img.width() > 260 {
        dyn_img.thumbnail(240, 135)
    } else {
        dyn_img
    };
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}
