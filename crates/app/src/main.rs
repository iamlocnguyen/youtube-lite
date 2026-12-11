//! YouTube Lite (`ytb-lite.exe`) — Lightweight native Rust desktop client for YouTube.
//!
//! Architecture (zero WebView2 in the main GUI process):
//! - Modern dark Native `eframe`/`egui` UI with Windows Segoe UI Vietnamese font support.
//! - Direct YouTube InnerTube WEB API client (`/browse`, `/search`, `/next` for Watch View & comments).
//! - One-shot isolated `ytb-login.exe` helper (Windows Job Object) + DPAPI encrypted cookies.
//! - Native `mpv` playback with hardware decoding (`--hwdec=auto-safe`), low-RAM demuxer cache
//!   (`24 MiB` + `6 MiB`), Named Pipe JSON IPC, and Win32 working-set trimming on focus loss.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod innertube;
mod login_spawn;
mod mpv_ipc;
mod thumbnails;

use std::sync::{Arc, mpsc};

use eframe::egui;
use ytb_shared::auth::AuthSession;
use ytb_shared::config::find_binary;

use crate::innertube::{
    CommentItem, CommentPage, FeedPage, InnerTubeClient, VideoCard, WatchDetails,
};
use crate::login_spawn::{LoginOutcome, run_login_helper_blocking};
use crate::mpv_ipc::{MpvController, QualityPreset};
use crate::thumbnails::ThumbnailCache;

/// Active navigation view in the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Home,
    Subscriptions,
    Search,
    Watch,
}

/// Messages sent from background Tokio/OS threads back to the `egui` UI loop.
enum BgMessage {
    FeedLoaded {
        request_id: u64,
        append: bool,
        result: Result<FeedPage, String>,
    },
    WatchLoaded {
        watch_id: u64,
        result: Result<WatchDetails, String>,
    },
    CommentsLoaded {
        watch_id: u64,
        append: bool,
        result: Result<CommentPage, String>,
    },
    LoginFinished(LoginOutcome),
}

/// Releases inactive working-set pages of the Rust GUI process back to Windows when the user
/// switches focus to `mpv` or minimizes `ytb-lite`.
#[cfg(target_os = "windows")]
fn trim_host_working_set() {
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let _ = EmptyWorkingSet(GetCurrentProcess());
    }
}

#[cfg(not(target_os = "windows"))]
fn trim_host_working_set() {}

/// Root `eframe` application state.
struct YouTubeLiteApp {
    rt: tokio::runtime::Runtime,
    client: Arc<InnerTubeClient>,
    session: Option<AuthSession>,
    active_tab: ActiveTab,
    last_feed_tab: ActiveTab,
    search_input: String,
    active_query: String,
    videos: Vec<VideoCard>,
    continuation: Option<String>,
    loading: bool,
    login_in_progress: bool,
    request_seq: u64,
    // Watch view state
    watch_seq: u64,
    watch_details: Option<WatchDetails>,
    watch_loading: bool,
    description_expanded: bool,
    comments: Vec<CommentItem>,
    comments_continuation: Option<String>,
    comments_loading: bool,
    // Playback & UI state
    status_error: Option<String>,
    status_info: Option<String>,
    quality: QualityPreset,
    mpv: MpvController,
    thumbs: ThumbnailCache,
    has_mpv: bool,
    has_ytdlp: bool,
    was_focused: bool,
    tx: mpsc::Sender<BgMessage>,
    rx: mpsc::Receiver<BgMessage>,
}

impl YouTubeLiteApp {
    /// Initializes runtime, loads persisted DPAPI session (if any), configures Vietnamese fonts,
    /// and triggers the initial Home feed fetch.
    fn new(cc: &eframe::CreationContext<'_>) -> Result<Self, String> {
        configure_vietnamese_fonts(&cc.egui_ctx);
        configure_dark_theme(&cc.egui_ctx);

        // Keep Tokio worker count small (2 threads) to minimize idle thread-stack RAM.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("Failed to create Tokio runtime: {e}"))?;

        let client = Arc::new(InnerTubeClient::new()?);
        let (tx, rx) = mpsc::channel();

        let (session, startup_warning) = match AuthSession::load_dpapi() {
            Ok(Some(s)) if s.is_authenticated() => (Some(s), None),
            Ok(_) => (None, None),
            Err(err) => (
                None,
                Some(format!(
                    "File phiên đăng nhập bị lỗi ({err}). Đã chuyển về chế độ khách."
                )),
            ),
        };

        let has_mpv = find_binary("mpv.exe").is_some();
        let has_ytdlp = find_binary("yt-dlp.exe").is_some();

        let mut app = Self {
            rt,
            client,
            session,
            active_tab: ActiveTab::Home,
            last_feed_tab: ActiveTab::Home,
            search_input: String::new(),
            active_query: String::new(),
            videos: Vec::new(),
            continuation: None,
            loading: false,
            login_in_progress: false,
            request_seq: 0,
            watch_seq: 0,
            watch_details: None,
            watch_loading: false,
            description_expanded: false,
            comments: Vec::new(),
            comments_continuation: None,
            comments_loading: false,
            status_error: startup_warning,
            status_info: None,
            quality: QualityPreset::P1080,
            mpv: MpvController::new(),
            thumbs: ThumbnailCache::new(),
            has_mpv,
            has_ytdlp,
            was_focused: true,
            tx,
            rx,
        };

        app.trigger_feed_fetch(&cc.egui_ctx, false);
        Ok(app)
    }

    /// Returns `true` if a valid authenticated Google session is loaded.
    fn is_logged_in(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(AuthSession::is_authenticated)
    }

    /// Dispatches an async InnerTube fetch for the active feed tab (fresh or pagination `append`).
    fn trigger_feed_fetch(&mut self, ctx: &egui::Context, append: bool) {
        if self.active_tab == ActiveTab::Watch {
            return;
        }
        self.last_feed_tab = self.active_tab;

        if self.active_tab == ActiveTab::Subscriptions && !self.is_logged_in() {
            self.videos.clear();
            self.continuation = None;
            self.loading = false;
            self.status_error =
                Some("Bạn cần bấm 'Đăng nhập Google' để xem Kênh đăng ký.".to_string());
            return;
        }
        if self.active_tab == ActiveTab::Search && self.active_query.trim().is_empty() && !append {
            self.videos.clear();
            self.continuation = None;
            self.loading = false;
            self.status_error = Some("Nhập từ khóa vào ô tìm kiếm phía trên.".to_string());
            return;
        }

        self.request_seq = self.request_seq.wrapping_add(1);
        let req_id = self.request_seq;
        self.loading = true;
        self.status_error = None;
        if !append {
            self.videos.clear();
            self.continuation = None;
        }

        let client = Arc::clone(&self.client);
        let session = self.session.clone();
        let tab = self.active_tab;
        let query = self.active_query.clone();
        let cont = if append {
            self.continuation.clone()
        } else {
            None
        };
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();

        self.rt.spawn(async move {
            let result = match tab {
                ActiveTab::Home => client.fetch_home(session.as_ref(), cont.as_deref()).await,
                ActiveTab::Subscriptions => {
                    client
                        .fetch_subscriptions(session.as_ref(), cont.as_deref())
                        .await
                }
                ActiveTab::Search => {
                    client
                        .search(session.as_ref(), &query, cont.as_deref())
                        .await
                }
                ActiveTab::Watch => unreachable!(),
            };
            let _ = tx.send(BgMessage::FeedLoaded {
                request_id: req_id,
                append,
                result,
            });
            repaint_ctx.request_repaint();
        });
    }

    /// Launches or switches playback in `mpv`, opens the Watch View, and fetches `/youtubei/v1/next`.
    fn open_watch(&mut self, card: &VideoCard, ctx: &egui::Context) {
        self.status_error = None;
        match self
            .mpv
            .play_video(&card.video_id, &card.title, self.quality, self.session.as_ref())
        {
            Ok(()) => {
                self.has_mpv = true;
                self.has_ytdlp = true;
                self.status_info = None;
                trim_host_working_set();
            }
            Err(err) => {
                self.status_error = Some(err);
            }
        }

        if self.active_tab != ActiveTab::Watch {
            self.last_feed_tab = self.active_tab;
        }
        self.active_tab = ActiveTab::Watch;
        self.watch_seq = self.watch_seq.wrapping_add(1);
        let wid = self.watch_seq;
        self.watch_loading = true;
        self.description_expanded = false;
        self.comments.clear();
        self.comments_continuation = None;
        self.comments_loading = false;

        // Show immediate placeholder metadata from the clicked card while /next loads.
        self.watch_details = Some(WatchDetails {
            video_id: card.video_id.clone(),
            title: card.title.clone(),
            channel: card.channel.clone(),
            subscribers: String::new(),
            views_and_date: card.meta.clone(),
            description: String::new(),
            related: Vec::new(),
            comments_token: None,
        });

        let client = Arc::clone(&self.client);
        let session = self.session.clone();
        let video_id = card.video_id.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();

        self.rt.spawn(async move {
            let result = client.fetch_watch_details(session.as_ref(), &video_id).await;
            let _ = tx.send(BgMessage::WatchLoaded {
                watch_id: wid,
                result,
            });
            repaint_ctx.request_repaint();
        });
    }

    /// Fetches a batch of comments for the active Watch video using `token`.
    fn trigger_comments_fetch(&mut self, token: String, append: bool, ctx: &egui::Context) {
        if self.comments_loading || token.is_empty() {
            return;
        }
        self.comments_loading = true;
        let wid = self.watch_seq;
        let client = Arc::clone(&self.client);
        let session = self.session.clone();
        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();

        self.rt.spawn(async move {
            let result = client.fetch_comments(session.as_ref(), &token).await;
            let _ = tx.send(BgMessage::CommentsLoaded {
                watch_id: wid,
                append,
                result,
            });
            repaint_ctx.request_repaint();
        });
    }

    /// Spawns the isolated `ytb-login.exe` helper on a background thread.
    fn start_login(&mut self, ctx: &egui::Context) {
        if self.login_in_progress {
            return;
        }
        self.login_in_progress = true;
        self.status_error = None;
        self.status_info = Some("Đang mở cửa sổ đăng nhập Google...".to_string());

        let tx = self.tx.clone();
        let repaint_ctx = ctx.clone();
        std::thread::spawn(move || {
            let outcome = run_login_helper_blocking();
            let _ = tx.send(BgMessage::LoginFinished(outcome));
            repaint_ctx.request_repaint();
        });
    }

    /// Clears DPAPI cookies, resets InnerTube cache, and refreshes the feed in guest mode.
    fn logout(&mut self, ctx: &egui::Context) {
        self.session = None;
        if let Err(err) = AuthSession::clear_saved() {
            self.status_error = Some(err);
        } else {
            self.status_info = Some("Đã đăng xuất và xóa phiên lưu cục bộ.".to_string());
        }
        let client = Arc::clone(&self.client);
        self.rt.spawn(async move {
            client.invalidate_cache().await;
        });
        if self.active_tab == ActiveTab::Subscriptions {
            self.active_tab = ActiveTab::Home;
        }
        self.trigger_feed_fetch(ctx, false);
    }

    /// Processes all pending background messages (InnerTube responses, Watch View, comments, login).
    fn poll_bg_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                BgMessage::FeedLoaded {
                    request_id,
                    append,
                    result,
                } => {
                    if request_id != self.request_seq {
                        continue;
                    }
                    self.loading = false;
                    match result {
                        Ok(page) => {
                            if append {
                                let existing: std::collections::HashSet<String> = self
                                    .videos
                                    .iter()
                                    .map(|v| v.video_id.clone())
                                    .collect();
                                for v in page.videos {
                                    if !existing.contains(&v.video_id) {
                                        self.videos.push(v);
                                    }
                                }
                            } else {
                                self.videos = page.videos;
                            }
                            self.continuation = page.continuation;
                            if self.videos.is_empty() {
                                self.status_info =
                                    Some("Không có video nào để hiển thị.".to_string());
                            } else {
                                self.status_info = None;
                            }
                        }
                        Err(err) => {
                            self.status_error = Some(err);
                        }
                    }
                }
                BgMessage::WatchLoaded { watch_id, result } => {
                    if watch_id != self.watch_seq {
                        continue;
                    }
                    self.watch_loading = false;
                    match result {
                        Ok(details) => {
                            let comments_tok = details.comments_token.clone();
                            self.watch_details = Some(details);
                            if let Some(tok) = comments_tok {
                                self.trigger_comments_fetch(tok, false, ctx);
                            }
                        }
                        Err(err) => {
                            self.status_error = Some(err);
                        }
                    }
                }
                BgMessage::CommentsLoaded {
                    watch_id,
                    append,
                    result,
                } => {
                    if watch_id != self.watch_seq {
                        continue;
                    }
                    self.comments_loading = false;
                    match result {
                        Ok(page) => {
                            if append {
                                self.comments.extend(page.comments);
                            } else {
                                self.comments = page.comments;
                            }
                            self.comments_continuation = page.continuation;
                        }
                        Err(_) => {
                            // Comments may be disabled by the uploader; degrade gracefully.
                            self.comments_continuation = None;
                        }
                    }
                }
                BgMessage::LoginFinished(outcome) => {
                    self.login_in_progress = false;
                    match outcome {
                        LoginOutcome::Succeeded => match AuthSession::load_dpapi() {
                            Ok(Some(s)) if s.is_authenticated() => {
                                self.session = Some(s);
                                self.status_error = None;
                                self.status_info = Some(
                                    "Đăng nhập Google thành công (0 tiến trình WebView2 chạy nền)."
                                        .to_string(),
                                );
                                let client = Arc::clone(&self.client);
                                self.rt.block_on(client.invalidate_cache());
                                self.trigger_feed_fetch(ctx, false);
                            }
                            Ok(_) => {
                                self.status_error = Some(
                                    "Đăng nhập chưa hoàn tất (thiếu cookie xác thực).".to_string(),
                                );
                            }
                            Err(err) => {
                                self.status_error = Some(format!("Lỗi đọc phiên DPAPI: {err}"));
                            }
                        },
                        LoginOutcome::Cancelled => {
                            self.status_info = Some("Đã hủy đăng nhập Google.".to_string());
                        }
                        LoginOutcome::Failed(err) => {
                            self.status_error = Some(err);
                        }
                    }
                }
            }
        }
    }

    /// Renders a clean pill navigation button in the left sidebar.
    fn nav_pill(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
        let fill = if selected {
            egui::Color32::from_rgb(42, 42, 46)
        } else {
            egui::Color32::TRANSPARENT
        };
        let text_color = if selected {
            egui::Color32::WHITE
        } else {
            egui::Color32::from_gray(195)
        };
        let btn = egui::Button::new(egui::RichText::new(label).size(13.5).color(text_color))
            .fill(fill)
            .corner_radius(8.0)
            .min_size(egui::vec2(ui.available_width(), 34.0));
        ui.add(btn).clicked()
    }

    /// Renders the playback control strip shared between Watch View and the bottom mini-bar.
    fn render_player_controls(&mut self, ui: &mut egui::Ui) {
        if ui
            .add(
                egui::Button::new(egui::RichText::new("Dừng").color(egui::Color32::from_rgb(255, 120, 120)))
                    .corner_radius(6.0),
            )
            .clicked()
        {
            self.mpv.stop();
        }
        let mut vol = self.mpv.volume();
        let slider = ui.add(
            egui::Slider::new(&mut vol, 0..=100)
                .prefix("Âm lượng ")
                .suffix("%"),
        );
        if slider.changed()
            && let Err(err) = self.mpv.set_volume(vol)
        {
            self.status_error = Some(err);
        }
        if ui.add(egui::Button::new("+10s").corner_radius(6.0)).clicked()
            && let Err(err) = self.mpv.seek_relative(10)
        {
            self.status_error = Some(err);
        }
        let pause_lbl = if self.mpv.is_paused() {
            "Tiếp tục"
        } else {
            "Tạm dừng"
        };
        if ui
            .add(
                egui::Button::new(egui::RichText::new(pause_lbl).strong().color(egui::Color32::WHITE))
                    .fill(egui::Color32::from_rgb(220, 38, 56))
                    .corner_radius(6.0),
            )
            .clicked()
            && let Err(err) = self.mpv.toggle_pause()
        {
            self.status_error = Some(err);
        }
        if ui.add(egui::Button::new("-10s").corner_radius(6.0)).clicked()
            && let Err(err) = self.mpv.seek_relative(-10)
        {
            self.status_error = Some(err);
        }
    }

    /// Renders the 2-column YouTube Watch View (video metadata, description, comments + related list).
    fn render_watch_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, mpv_active: bool) {
        let Some(details) = self.watch_details.clone() else {
            ui.label("Chưa chọn video nào.");
            return;
        };

        let mut clicked_related: Option<VideoCard> = None;
        let mut load_more_comments: Option<String> = None;
        let http = self.client.http();
        let rt_handle = self.rt.handle().clone();

        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new("← Quay lại danh sách").corner_radius(6.0))
                .clicked()
            {
                self.active_tab = self.last_feed_tab;
            }
            if !mpv_active
                && ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new("Mở lại trong mpv")
                                .strong()
                                .color(egui::Color32::WHITE),
                        )
                        .fill(egui::Color32::from_rgb(220, 38, 56))
                        .corner_radius(6.0),
                    )
                    .clicked()
            {
                let card = VideoCard {
                    video_id: details.video_id.clone(),
                    title: details.title.clone(),
                    channel: details.channel.clone(),
                    meta: details.views_and_date.clone(),
                    duration: String::new(),
                    thumbnail_url: String::new(),
                };
                self.open_watch(&card, ctx);
            }
        });
        ui.add_space(10.0);

        let total_w = ui.available_width();
        let right_w = (total_w * 0.34).clamp(280.0, 410.0);
        let left_w = (total_w - right_w - 16.0).max(320.0);

        ui.horizontal_top(|ui| {
            // Left column: Playback control bar + Metadata + Description + Comments.
            ui.vertical(|ui| {
                ui.set_width(left_w);
                egui::ScrollArea::vertical()
                    .id_salt("watch_left_scroll")
                    .show(ui, |ui| {
                        // Active mpv playback card.
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgb(24, 24, 28))
                            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(48, 48, 56)))
                            .corner_radius(10.0)
                            .inner_margin(12.0)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let status_txt = if mpv_active {
                                        format!("ĐANG PHÁT ({}) • mpv HWDEC", self.quality.label())
                                    } else {
                                        "ĐÃ DỪNG PHÁT".to_string()
                                    };
                                    ui.label(
                                        egui::RichText::new(status_txt)
                                            .strong()
                                            .size(11.5)
                                            .color(if mpv_active {
                                                egui::Color32::from_rgb(100, 220, 140)
                                            } else {
                                                egui::Color32::from_gray(150)
                                            }),
                                    );
                                    if mpv_active {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| self.render_player_controls(ui),
                                        );
                                    }
                                });
                            });

                        ui.add_space(12.0);
                        ui.label(
                            egui::RichText::new(&details.title)
                                .strong()
                                .size(19.0)
                                .color(egui::Color32::from_gray(248)),
                        );
                        ui.add_space(6.0);

                        ui.horizontal_wrapped(|ui| {
                            if !details.channel.is_empty() {
                                ui.label(
                                    egui::RichText::new(&details.channel)
                                        .strong()
                                        .size(14.0)
                                        .color(egui::Color32::WHITE),
                                );
                            }
                            if !details.subscribers.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!("({})", details.subscribers))
                                        .size(12.5)
                                        .color(egui::Color32::from_gray(160)),
                                );
                            }
                            if !details.views_and_date.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!("  •  {}", details.views_and_date))
                                        .size(12.5)
                                        .color(egui::Color32::from_gray(175)),
                                );
                            }
                        });

                        ui.add_space(12.0);

                        // Description card (collapsible).
                        if !details.description.is_empty() {
                            egui::Frame::NONE
                                .fill(egui::Color32::from_rgb(28, 28, 30))
                                .corner_radius(10.0)
                                .inner_margin(12.0)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    let desc_preview = if self.description_expanded
                                        || details.description.chars().count() <= 240
                                    {
                                        details.description.clone()
                                    } else {
                                        let cut: String =
                                            details.description.chars().take(240).collect();
                                        format!("{cut}...")
                                    };
                                    ui.label(
                                        egui::RichText::new(desc_preview)
                                            .size(13.0)
                                            .color(egui::Color32::from_gray(220)),
                                    );
                                    if details.description.chars().count() > 240 {
                                        ui.add_space(6.0);
                                        let toggle_lbl = if self.description_expanded {
                                            "Thu gọn mô tả"
                                        } else {
                                            "Xem thêm mô tả"
                                        };
                                        if ui.link(toggle_lbl).clicked() {
                                            self.description_expanded = !self.description_expanded;
                                        }
                                    }
                                });
                            ui.add_space(14.0);
                        } else if self.watch_loading {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Đang tải mô tả & video đề xuất...");
                            });
                            ui.add_space(10.0);
                        }

                        // Comments section.
                        ui.label(
                            egui::RichText::new(format!("Bình luận ({})", self.comments.len()))
                                .strong()
                                .size(15.0)
                                .color(egui::Color32::WHITE),
                        );
                        ui.add_space(8.0);

                        if self.comments.is_empty() && self.comments_loading {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Đang tải bình luận...");
                            });
                        } else if self.comments.is_empty() && !self.watch_loading {
                            ui.label(
                                egui::RichText::new(
                                    "Chưa có bình luận (hoặc video đã tắt bình luận).",
                                )
                                .color(egui::Color32::from_gray(145)),
                            );
                        } else {
                            for c in &self.comments {
                                egui::Frame::NONE
                                    .fill(egui::Color32::from_rgb(22, 22, 24))
                                    .corner_radius(8.0)
                                    .inner_margin(10.0)
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(
                                                egui::RichText::new(&c.author)
                                                    .strong()
                                                    .size(12.5)
                                                    .color(egui::Color32::from_gray(235)),
                                            );
                                            if !c.published.is_empty() {
                                                ui.label(
                                                    egui::RichText::new(&c.published)
                                                        .size(11.5)
                                                        .color(egui::Color32::from_gray(140)),
                                                );
                                            }
                                            if !c.likes.is_empty() {
                                                ui.label(
                                                    egui::RichText::new(format!("• {} thích", c.likes))
                                                        .size(11.5)
                                                        .color(egui::Color32::from_gray(150)),
                                                );
                                            }
                                        });
                                        ui.add_space(4.0);
                                        ui.label(
                                            egui::RichText::new(&c.text)
                                                .size(13.0)
                                                .color(egui::Color32::from_gray(220)),
                                        );
                                    });
                                ui.add_space(6.0);
                            }

                            if let Some(ref tok) = self.comments_continuation {
                                ui.add_space(4.0);
                                if ui
                                    .add_enabled(
                                        !self.comments_loading,
                                        egui::Button::new("Tải thêm bình luận").corner_radius(6.0),
                                    )
                                    .clicked()
                                {
                                    load_more_comments = Some(tok.clone());
                                }
                            }
                        }
                    });
            });

            ui.add_space(14.0);

            // Right column: Up Next / Related videos list.
            ui.vertical(|ui| {
                ui.set_width(right_w);
                ui.label(
                    egui::RichText::new("Video đề xuất")
                        .strong()
                        .size(14.5)
                        .color(egui::Color32::WHITE),
                );
                ui.add_space(8.0);

                egui::ScrollArea::vertical()
                    .id_salt("watch_related_scroll")
                    .show(ui, |ui| {
                        for card in &details.related {
                            let resp = egui::Frame::NONE
                                .fill(egui::Color32::from_rgb(24, 24, 26))
                                .corner_radius(8.0)
                                .inner_margin(6.0)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_top(|ui| {
                                        let thumb_size = egui::vec2(136.0, 76.5);
                                        let (rect, img_resp) = ui.allocate_exact_size(
                                            thumb_size,
                                            egui::Sense::click(),
                                        );
                                        if let Some(tex_id) = self.thumbs.get_or_request(
                                            &card.thumbnail_url,
                                            &http,
                                            &rt_handle,
                                            ctx,
                                        ) {
                                            ui.painter().image(
                                                tex_id,
                                                rect,
                                                egui::Rect::from_min_max(
                                                    egui::pos2(0.0, 0.0),
                                                    egui::pos2(1.0, 1.0),
                                                ),
                                                egui::Color32::WHITE,
                                            );
                                        } else {
                                            ui.painter().rect_filled(
                                                rect,
                                                6.0,
                                                egui::Color32::from_rgb(38, 38, 42),
                                            );
                                        }
                                        draw_duration_badge(ui, rect, &card.duration);

                                        ui.add_space(6.0);
                                        let text_clicked = ui
                                            .vertical(|ui| {
                                                let t = ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(&card.title)
                                                            .strong()
                                                            .size(12.5)
                                                            .color(egui::Color32::from_gray(240)),
                                                    )
                                                    .wrap()
                                                    .sense(egui::Sense::click()),
                                                );
                                                if !card.channel.is_empty() {
                                                    ui.label(
                                                        egui::RichText::new(&card.channel)
                                                            .size(11.5)
                                                            .color(egui::Color32::from_gray(165)),
                                                    );
                                                }
                                                if !card.meta.is_empty() {
                                                    ui.label(
                                                        egui::RichText::new(&card.meta)
                                                            .size(11.0)
                                                            .color(egui::Color32::from_gray(135)),
                                                    );
                                                }
                                                t.clicked()
                                            })
                                            .inner;
                                        img_resp.clicked() || text_clicked
                                    })
                                    .inner
                                });
                            if resp.inner {
                                clicked_related = Some(card.clone());
                            }
                            ui.add_space(8.0);
                        }
                    });
            });
        });

        if let Some(card) = clicked_related {
            self.open_watch(&card, ctx);
        }
        if let Some(tok) = load_more_comments {
            self.trigger_comments_fetch(tok, true, ctx);
        }
    }
}

impl eframe::App for YouTubeLiteApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_bg_messages(ctx);
        self.thumbs.poll_uploads(ctx);
        let mpv_active = self.mpv.is_running();

        // Trim Windows working-set pages whenever the window loses focus (e.g. switching to mpv).
        let is_focused = ctx.input(|i| i.focused);
        if self.was_focused && !is_focused {
            trim_host_working_set();
        }
        self.was_focused = is_focused;

        // Top navigation & search bar.
        egui::TopBottomPanel::top("top_bar")
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(18, 18, 20))
                    .inner_margin(egui::Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // Clean YouTube-style red pill logo badge.
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgb(230, 33, 46))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(7, 3))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("YT")
                                    .strong()
                                    .size(12.5)
                                    .color(egui::Color32::WHITE),
                            );
                        });
                    ui.label(
                        egui::RichText::new("YouTube Lite")
                            .strong()
                            .size(16.0)
                            .color(egui::Color32::WHITE),
                    );
                    ui.add_space(16.0);

                    let search_resp = ui.add_sized(
                        [360.0, 28.0],
                        egui::TextEdit::singleline(&mut self.search_input)
                            .hint_text("Tìm kiếm video trên YouTube...")
                            .margin(egui::vec2(10.0, 5.0)),
                    );
                    let enter_pressed =
                        search_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui
                        .add(egui::Button::new("Tìm kiếm").corner_radius(6.0))
                        .clicked()
                        || enter_pressed
                    {
                        self.active_query = self.search_input.trim().to_string();
                        self.active_tab = ActiveTab::Search;
                        self.trigger_feed_fetch(ctx, false);
                    }

                    if self.active_tab != ActiveTab::Watch
                        && ui
                            .add(egui::Button::new("Làm mới").corner_radius(6.0))
                            .clicked()
                    {
                        self.trigger_feed_fetch(ctx, false);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.is_logged_in() {
                            if ui
                                .add(egui::Button::new("Đăng xuất").corner_radius(6.0))
                                .clicked()
                            {
                                self.logout(ctx);
                            }
                            ui.label(
                                egui::RichText::new("Đã đăng nhập")
                                    .size(12.5)
                                    .color(egui::Color32::from_rgb(95, 215, 130)),
                            );
                        } else {
                            let btn = ui.add_enabled(
                                !self.login_in_progress,
                                egui::Button::new(
                                    egui::RichText::new("Đăng nhập Google")
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                )
                                .fill(egui::Color32::from_rgb(38, 102, 210))
                                .corner_radius(6.0),
                            );
                            if btn.clicked() {
                                self.start_login(ctx);
                            }
                        }

                        ui.add_space(10.0);
                        egui::ComboBox::from_id_salt("quality_selector")
                            .selected_text(self.quality.label())
                            .width(82.0)
                            .show_ui(ui, |ui| {
                                for preset in [
                                    QualityPreset::P480,
                                    QualityPreset::P720,
                                    QualityPreset::P1080,
                                    QualityPreset::P1440,
                                    QualityPreset::Best,
                                ] {
                                    ui.selectable_value(&mut self.quality, preset, preset.label());
                                }
                            });
                    });
                });
            });

        // Compact bottom player bar (shown when mpv is playing and user is browsing feeds).
        if mpv_active && self.active_tab != ActiveTab::Watch {
            egui::TopBottomPanel::bottom("player_bar")
                .frame(
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgb(24, 24, 28))
                        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(44, 44, 52)))
                        .inner_margin(egui::Margin::symmetric(14, 8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        let title = self.mpv.current_title().unwrap_or("Đang phát...").to_string();
                        if ui
                            .add(
                                egui::Label::new(
                                    egui::RichText::new(format!("Đang phát: {title}"))
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                )
                                .sense(egui::Sense::click()),
                            )
                            .clicked()
                        {
                            self.active_tab = ActiveTab::Watch;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            self.render_player_controls(ui);
                        });
                    });
                });
        }

        // Left navigation sidebar.
        egui::SidePanel::left("sidebar")
            .resizable(false)
            .exact_width(182.0)
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(16, 16, 18))
                    .inner_margin(10.0),
            )
            .show(ctx, |ui| {
                ui.add_space(4.0);
                if Self::nav_pill(ui, self.active_tab == ActiveTab::Home, "Trang chủ") {
                    self.active_tab = ActiveTab::Home;
                    self.trigger_feed_fetch(ctx, false);
                }
                ui.add_space(4.0);
                if Self::nav_pill(
                    ui,
                    self.active_tab == ActiveTab::Subscriptions,
                    "Kênh đăng ký",
                ) {
                    self.active_tab = ActiveTab::Subscriptions;
                    self.trigger_feed_fetch(ctx, false);
                }
                ui.add_space(4.0);
                if Self::nav_pill(ui, self.active_tab == ActiveTab::Search, "Tìm kiếm") {
                    self.active_tab = ActiveTab::Search;
                }
                if self.watch_details.is_some() {
                    ui.add_space(4.0);
                    if Self::nav_pill(ui, self.active_tab == ActiveTab::Watch, "Đang xem") {
                        self.active_tab = ActiveTab::Watch;
                    }
                }

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("Hệ thống")
                        .size(11.5)
                        .color(egui::Color32::from_gray(130)),
                );
                ui.add_space(4.0);
                let mpv_ok = if self.has_mpv {
                    "mpv: Sẵn sàng"
                } else {
                    "mpv: Thiếu file"
                };
                let ytdlp_ok = if self.has_ytdlp {
                    "yt-dlp: Sẵn sàng"
                } else {
                    "yt-dlp: Thiếu file"
                };
                ui.label(egui::RichText::new(mpv_ok).size(11.5).color(if self.has_mpv {
                    egui::Color32::from_rgb(110, 200, 130)
                } else {
                    egui::Color32::from_rgb(240, 170, 70)
                }));
                ui.label(egui::RichText::new(ytdlp_ok).size(11.5).color(if self.has_ytdlp {
                    egui::Color32::from_rgb(110, 200, 130)
                } else {
                    egui::Color32::from_rgb(240, 170, 70)
                }));
            });

        // Main content area (Feed grid or Watch View).
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::from_rgb(15, 15, 17))
                    .inner_margin(16.0),
            )
            .show(ctx, |ui| {
                if let Some(ref err) = self.status_error.clone() {
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgb(72, 24, 28))
                        .corner_radius(8.0)
                        .inner_margin(10.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(err)
                                        .color(egui::Color32::from_rgb(255, 215, 215)),
                                );
                                if (err.contains("401") || err.contains("403"))
                                    && ui.button("Đăng nhập lại").clicked()
                                {
                                    self.start_login(ctx);
                                }
                            });
                        });
                    ui.add_space(10.0);
                } else if let Some(ref info) = self.status_info {
                    ui.label(
                        egui::RichText::new(info)
                            .size(12.5)
                            .color(egui::Color32::from_gray(175)),
                    );
                    ui.add_space(8.0);
                }

                if self.active_tab == ActiveTab::Watch {
                    self.render_watch_view(ui, ctx, mpv_active);
                    return;
                }

                if self.loading && self.videos.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Đang tải dữ liệu từ YouTube...");
                        });
                    });
                    return;
                }

                let mut clicked_card: Option<VideoCard> = None;
                let avail_w = ui.available_width();
                let target_card_w = 295.0_f32;
                let spacing = 14.0_f32;
                let cols = ((avail_w + spacing) / (target_card_w + spacing))
                    .floor()
                    .max(1.0) as usize;
                let actual_card_w = ((avail_w - spacing * (cols.saturating_sub(1) as f32))
                    / cols as f32)
                    .max(210.0);
                let thumb_h = (actual_card_w - 16.0) * 9.0 / 16.0;

                let http = self.client.http();
                let rt_handle = self.rt.handle().clone();

                egui::ScrollArea::vertical().show(ui, |ui| {
                    for row in self.videos.chunks(cols) {
                        ui.horizontal_top(|ui| {
                            for card in row {
                                let card_resp = egui::Frame::NONE
                                    .fill(egui::Color32::from_rgb(24, 24, 27))
                                    .corner_radius(10.0)
                                    .inner_margin(8.0)
                                    .show(ui, |ui| {
                                        ui.set_width(actual_card_w - 16.0);
                                        let img_w = actual_card_w - 16.0;

                                        let (rect, img_resp) = ui.allocate_exact_size(
                                            egui::vec2(img_w, thumb_h),
                                            egui::Sense::click(),
                                        );
                                        if let Some(tex_id) = self.thumbs.get_or_request(
                                            &card.thumbnail_url,
                                            &http,
                                            &rt_handle,
                                            ctx,
                                        ) {
                                            ui.painter().image(
                                                tex_id,
                                                rect,
                                                egui::Rect::from_min_max(
                                                    egui::pos2(0.0, 0.0),
                                                    egui::pos2(1.0, 1.0),
                                                ),
                                                egui::Color32::WHITE,
                                            );
                                        } else {
                                            ui.painter().rect_filled(
                                                rect,
                                                8.0,
                                                egui::Color32::from_rgb(38, 38, 42),
                                            );
                                        }
                                        if img_resp.hovered() {
                                            ui.painter().rect_stroke(
                                                rect,
                                                8.0,
                                                egui::Stroke::new(
                                                    1.5_f32,
                                                    egui::Color32::from_rgb(230, 50, 65),
                                                ),
                                                egui::StrokeKind::Inside,
                                            );
                                        }
                                        draw_duration_badge(ui, rect, &card.duration);

                                        ui.add_space(8.0);
                                        let title_resp = ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(&card.title)
                                                    .strong()
                                                    .size(13.5)
                                                    .color(egui::Color32::from_gray(244)),
                                            )
                                            .wrap()
                                            .sense(egui::Sense::click()),
                                        );
                                        if !card.channel.is_empty() {
                                            ui.add_space(2.0);
                                            ui.label(
                                                egui::RichText::new(&card.channel)
                                                    .size(12.0)
                                                    .color(egui::Color32::from_gray(175)),
                                            );
                                        }
                                        if !card.meta.is_empty() {
                                            ui.label(
                                                egui::RichText::new(&card.meta)
                                                    .size(11.5)
                                                    .color(egui::Color32::from_gray(140)),
                                            );
                                        }

                                        img_resp.clicked() || title_resp.clicked()
                                    });

                                if card_resp.inner {
                                    clicked_card = Some(card.clone());
                                }
                                ui.add_space(spacing);
                            }
                        });
                        ui.add_space(spacing);
                    }

                    if self.continuation.is_some() {
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let load_btn = ui.add_enabled(
                                !self.loading,
                                egui::Button::new(if self.loading {
                                    "Đang tải thêm..."
                                } else {
                                    "Tải thêm video"
                                })
                                .corner_radius(6.0),
                            );
                            if load_btn.clicked() {
                                self.trigger_feed_fetch(ctx, true);
                            }
                        });
                    }
                });

                if let Some(card) = clicked_card {
                    self.open_watch(&card, ctx);
                }
            });
    }
}

/// Draws a clean dark duration badge at the bottom-right corner of a thumbnail rect.
fn draw_duration_badge(ui: &egui::Ui, rect: egui::Rect, duration: &str) {
    if duration.is_empty() {
        return;
    }
    let badge_pos = egui::pos2(rect.max.x - 6.0, rect.max.y - 6.0);
    let galley = ui.painter().layout_no_wrap(
        duration.to_string(),
        egui::FontId::proportional(11.0),
        egui::Color32::WHITE,
    );
    let badge_rect = egui::Rect::from_min_max(
        egui::pos2(
            badge_pos.x - galley.size().x - 8.0,
            badge_pos.y - galley.size().y - 4.0,
        ),
        badge_pos,
    );
    ui.painter()
        .rect_filled(badge_rect, 4.0, egui::Color32::from_black_alpha(215));
    ui.painter().galley(
        egui::pos2(badge_rect.min.x + 4.0, badge_rect.min.y + 2.0),
        galley,
        egui::Color32::WHITE,
    );
}

/// Loads Windows Segoe UI / Arial font so Vietnamese diacritics render cleanly in `egui`.
fn configure_vietnamese_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\tahoma.ttf",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "win_vn".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                prop.insert(0, "win_vn".to_owned());
            }
            if let Some(mono) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                mono.push("win_vn".to_owned());
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}

/// Applies a clean modern dark visual palette matching YouTube's dark mode.
fn configure_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = egui::Color32::from_rgb(15, 15, 17);
    visuals.window_fill = egui::Color32::from_rgb(20, 20, 22);
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(34, 34, 38);
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(48, 48, 54);
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(58, 58, 66);
    ctx.set_visuals(visuals);
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("YouTube Lite")
            .with_inner_size([1240.0, 780.0])
            .with_min_inner_size([780.0, 520.0]),
        ..Default::default()
    };

    eframe::run_native(
        "YouTube Lite",
        options,
        Box::new(|cc| match YouTubeLiteApp::new(cc) {
            Ok(app) => Ok(Box::new(app)),
            Err(err) => Err(err.into()),
        }),
    )
}
