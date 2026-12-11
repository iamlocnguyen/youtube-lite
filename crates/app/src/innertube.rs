//! YouTube InnerTube WEB API client with dynamic `ytcfg` discovery and `SAPISIDHASH` authentication.
//!
//! Fetches personalized Home (`FEwhat_to_watch`), Subscriptions (`FEsubscriptions`), and Search
//! results directly in Rust without running any browser engine.

use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{AUTHORIZATION, COOKIE, HeaderMap, HeaderValue, ORIGIN, REFERER, USER_AGENT};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::sync::RwLock;
use ytb_shared::auth::AuthSession;
use ytb_shared::config::is_valid_video_id;

/// Standard Chrome desktop User-Agent matching the WEB InnerTube client context.
const CHROME_DESKTOP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

/// Canonical YouTube web origin used for `Origin`, `X-Origin`, and `SAPISIDHASH`.
const YOUTUBE_ORIGIN: &str = "https://www.youtube.com";

/// Maximum accepted search query length to prevent oversized payloads.
const MAX_SEARCH_QUERY_CHARS: usize = 300;

/// Dynamically extracted YouTube web configuration (`ytcfg`) values.
#[derive(Debug, Clone)]
pub struct YtCfg {
    pub api_key: String,
    pub client_version: String,
    pub visitor_data: Option<String>,
    pub session_index: String,
    pub delegated_session_id: Option<String>,
}

/// A single video entry parsed from InnerTube feed or search responses.
#[derive(Debug, Clone)]
pub struct VideoCard {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub meta: String,
    pub duration: String,
    pub thumbnail_url: String,
}

/// A page of videos returned by Home, Subscriptions, or Search along with an optional continuation token.
#[derive(Debug, Clone)]
pub struct FeedPage {
    pub videos: Vec<VideoCard>,
    pub continuation: Option<String>,
}

/// Detailed metadata, description, related videos, and comments continuation token for a Watch page.
#[derive(Debug, Clone)]
pub struct WatchDetails {
    pub video_id: String,
    pub title: String,
    pub channel: String,
    pub subscribers: String,
    pub views_and_date: String,
    pub description: String,
    pub related: Vec<VideoCard>,
    pub comments_token: Option<String>,
}

/// A single top-level YouTube comment parsed from InnerTube `/next` continuation responses.
#[derive(Debug, Clone)]
pub struct CommentItem {
    pub author: String,
    pub published: String,
    pub text: String,
    pub likes: String,
}

/// A page of YouTube comments along with an optional next continuation token.
#[derive(Debug, Clone)]
pub struct CommentPage {
    pub comments: Vec<CommentItem>,
    pub continuation: Option<String>,
}

/// Computes the combined YouTube `Authorization` header (`SAPISIDHASH`, `SAPISID1PHASH`, `SAPISID3PHASH`)
/// from the session's `SAPISID`, `__Secure-1PAPISID`, and `__Secure-3PAPISID` cookies.
///
/// Returns `None` if none of the SAPISID cookies are present in `session`.
pub fn build_sapisid_authorization(
    session: &AuthSession,
    origin: &str,
    now_secs: u64,
) -> Option<String> {
    let mut parts = Vec::new();
    let pairs = [
        ("SAPISIDHASH", session.cookie_value("SAPISID").or_else(|| session.cookie_value("__Secure-3PAPISID"))),
        ("SAPISID1PHASH", session.cookie_value("__Secure-1PAPISID")),
        ("SAPISID3PHASH", session.cookie_value("__Secure-3PAPISID")),
    ];

    for (scheme, val_opt) in pairs {
        if let Some(val) = val_opt
            && !val.is_empty()
        {
            let mut hasher = Sha1::new();
            hasher.update(format!("{now_secs} {val} {origin}").as_bytes());
            let digest = hex::encode(hasher.finalize());
            parts.push(format!("{scheme} {now_secs}_{digest}"));
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// Extracts a quoted JSON string value for `"<key>":"<value>"` from YouTube's inline `ytcfg.set(...)` HTML.
fn extract_ytcfg_string(html: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = html.find(&needle)? + needle.len();
    let rest = html.get(start..)?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

/// Asynchronous YouTube InnerTube client caching `ytcfg` across requests.
pub struct InnerTubeClient {
    http: reqwest::Client,
    cfg_cache: RwLock<Option<YtCfg>>,
}

impl InnerTubeClient {
    /// Builds a new `InnerTubeClient` with sensible connection and request timeouts.
    ///
    /// # Errors
    /// Returns an `Err` if the underlying `reqwest::Client` TLS stack fails to initialize.
    pub fn new() -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .gzip(true)
            .build()
            .map_err(|e| format!("Failed to initialize HTTP client: {e}"))?;
        Ok(Self {
            http,
            cfg_cache: RwLock::new(None),
        })
    }

    /// Clears the cached `ytcfg` so the next request re-fetches keys and visitor/account context
    /// (called after login or logout).
    pub async fn invalidate_cache(&self) {
        let mut guard = self.cfg_cache.write().await;
        *guard = None;
    }

    /// Returns a clone of the shared `reqwest::Client` for thumbnail downloads.
    pub fn http(&self) -> reqwest::Client {
        self.http.clone()
    }

    /// Ensures `YtCfg` is loaded by fetching `https://www.youtube.com/` once and extracting
    /// `INNERTUBE_API_KEY`, `INNERTUBE_CLIENT_VERSION`, `VISITOR_DATA`, and `SESSION_INDEX`.
    async fn ensure_cfg(&self, session: Option<&AuthSession>) -> Result<YtCfg, String> {
        if let Some(cfg) = self.cfg_cache.read().await.clone() {
            return Ok(cfg);
        }

        let mut req = self
            .http
            .get(format!("{YOUTUBE_ORIGIN}/"))
            .header(USER_AGENT, CHROME_DESKTOP_UA)
            .header("Accept-Language", "vi-VN,vi;q=0.9,en-US;q=0.8,en;q=0.7");
        if let Some(auth) = session {
            let cookie_hdr = auth.youtube_cookie_header();
            if !cookie_hdr.is_empty() {
                req = req.header(COOKIE, cookie_hdr);
            }
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("Không kết nối được YouTube: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("YouTube trả lỗi HTTP {}", resp.status()));
        }
        let html = resp
            .text()
            .await
            .map_err(|e| format!("Lỗi đọc trang cấu hình YouTube: {e}"))?;

        let api_key = extract_ytcfg_string(&html, "INNERTUBE_API_KEY")
            .ok_or_else(|| "Không tìm thấy INNERTUBE_API_KEY từ trang chủ YouTube".to_string())?;
        let client_version = extract_ytcfg_string(&html, "INNERTUBE_CLIENT_VERSION")
            .unwrap_or_else(|| "2.20260101.00.00".to_string());
        let visitor_data = extract_ytcfg_string(&html, "VISITOR_DATA");
        let session_index = extract_ytcfg_string(&html, "SESSION_INDEX")
            .unwrap_or_else(|| "0".to_string());
        let delegated_session_id = extract_ytcfg_string(&html, "DELEGATED_SESSION_ID");

        let cfg = YtCfg {
            api_key,
            client_version,
            visitor_data,
            session_index,
            delegated_session_id,
        };
        *self.cfg_cache.write().await = Some(cfg.clone());
        Ok(cfg)
    }

    /// Sends an InnerTube POST request (`browse` or `search`) with dynamic `ytcfg` and optional
    /// `SAPISIDHASH` cookie authentication.
    async fn post_innertube(
        &self,
        endpoint: &str,
        session: Option<&AuthSession>,
        extra_payload: Value,
    ) -> Result<Value, String> {
        let cfg = self.ensure_cfg(session).await?;
        let url = format!("{YOUTUBE_ORIGIN}/youtubei/v1/{endpoint}?key={}&prettyPrint=false", cfg.api_key);

        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static(CHROME_DESKTOP_UA));
        headers.insert(ORIGIN, HeaderValue::from_static(YOUTUBE_ORIGIN));
        headers.insert("X-Origin", HeaderValue::from_static(YOUTUBE_ORIGIN));
        headers.insert(REFERER, HeaderValue::from_static("https://www.youtube.com/"));
        headers.insert("X-YouTube-Client-Name", HeaderValue::from_static("1"));
        if let Ok(v) = HeaderValue::from_str(&cfg.client_version) {
            headers.insert("X-YouTube-Client-Version", v);
        }
        if let Some(ref visitor) = cfg.visitor_data
            && let Ok(v) = HeaderValue::from_str(visitor)
        {
            headers.insert("X-Goog-Visitor-Id", v);
        }

        if let Some(auth) = session
            && auth.is_authenticated()
        {
            let cookie_hdr = auth.youtube_cookie_header();
            if let Ok(v) = HeaderValue::from_str(&cookie_hdr) {
                headers.insert(COOKIE, v);
            }
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if let Some(auth_hdr) = build_sapisid_authorization(auth, YOUTUBE_ORIGIN, now_secs)
                && let Ok(v) = HeaderValue::from_str(&auth_hdr)
            {
                headers.insert(AUTHORIZATION, v);
            }
            if let Ok(v) = HeaderValue::from_str(&cfg.session_index) {
                headers.insert("X-Goog-AuthUser", v);
            }
            if let Some(ref page_id) = cfg.delegated_session_id
                && !page_id.is_empty()
                && let Ok(v) = HeaderValue::from_str(page_id)
            {
                headers.insert("X-Goog-PageId", v);
            }
        }

        let mut client_ctx = json!({
            "clientName": "WEB",
            "clientVersion": cfg.client_version,
            "hl": "vi",
            "gl": "VN"
        });
        if let Some(ref visitor) = cfg.visitor_data {
            client_ctx["visitorData"] = Value::String(visitor.clone());
        }

        let mut payload = json!({
            "context": { "client": client_ctx }
        });
        if let (Some(dst), Some(src)) = (payload.as_object_mut(), extra_payload.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }

        let resp = self
            .http
            .post(&url)
            .headers(headers)
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("Lỗi mạng khi gọi InnerTube ({endpoint}): {e}"))?;

        let status = resp.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(format!(
                "Phiên đăng nhập Google bị từ chối (HTTP {}). Vui lòng bấm 'Đăng nhập lại'.",
                status.as_u16()
            ));
        }
        if !status.is_success() {
            return Err(format!("YouTube API trả lỗi HTTP {}", status.as_u16()));
        }

        resp.json::<Value>()
            .await
            .map_err(|e| format!("Lỗi phân tích JSON từ YouTube: {e}"))
    }

    /// Fetches the Home feed (`FEwhat_to_watch`), personalized when `session` is authenticated.
    ///
    /// Pass `continuation` to load the next page of results.
    pub async fn fetch_home(
        &self,
        session: Option<&AuthSession>,
        continuation: Option<&str>,
    ) -> Result<FeedPage, String> {
        let body = match continuation {
            Some(tok) if !tok.is_empty() => json!({ "continuation": tok }),
            _ => json!({ "browseId": "FEwhat_to_watch" }),
        };
        let json = self.post_innertube("browse", session, body).await?;
        Ok(parse_feed_page(&json))
    }

    /// Fetches the authenticated user's Subscriptions feed (`FEsubscriptions`).
    ///
    /// # Errors
    /// Returns an `Err` immediately if `session` is missing or not authenticated.
    pub async fn fetch_subscriptions(
        &self,
        session: Option<&AuthSession>,
        continuation: Option<&str>,
    ) -> Result<FeedPage, String> {
        let Some(auth) = session.filter(|s| s.is_authenticated()) else {
            return Err("Bạn cần đăng nhập Google để xem Kênh đăng ký.".to_string());
        };
        let body = match continuation {
            Some(tok) if !tok.is_empty() => json!({ "continuation": tok }),
            _ => json!({ "browseId": "FEsubscriptions" }),
        };
        let json = self.post_innertube("browse", Some(auth), body).await?;
        Ok(parse_feed_page(&json))
    }

    /// Searches YouTube videos for `raw_query`.
    ///
    /// # Errors
    /// Returns an `Err` if `raw_query` is empty/whitespace or exceeds `MAX_SEARCH_QUERY_CHARS`.
    pub async fn search(
        &self,
        session: Option<&AuthSession>,
        raw_query: &str,
        continuation: Option<&str>,
    ) -> Result<FeedPage, String> {
        let body = match continuation {
            Some(tok) if !tok.is_empty() => json!({ "continuation": tok }),
            _ => {
                let query = raw_query.trim();
                if query.is_empty() {
                    return Err("Vui lòng nhập từ khóa tìm kiếm.".to_string());
                }
                if query.chars().count() > MAX_SEARCH_QUERY_CHARS {
                    return Err(format!(
                        "Từ khóa tìm kiếm quá dài (tối đa {MAX_SEARCH_QUERY_CHARS} ký tự)."
                    ));
                }
                json!({ "query": query })
            }
        };
        let json = self.post_innertube("search", session, body).await?;
        Ok(parse_feed_page(&json))
    }

    /// Fetches Watch Page details (title, channel, description, related videos, and initial
    /// comments continuation token) via `/youtubei/v1/next`.
    ///
    /// # Errors
    /// Returns an `Err` if `video_id` fails strict 11-character validation or the network call fails.
    pub async fn fetch_watch_details(
        &self,
        session: Option<&AuthSession>,
        video_id: &str,
    ) -> Result<WatchDetails, String> {
        if !is_valid_video_id(video_id) {
            return Err("Mã video không hợp lệ.".to_string());
        }
        let json = self
            .post_innertube("next", session, json!({ "videoId": video_id }))
            .await?;
        Ok(parse_watch_details(&json, video_id))
    }

    /// Fetches a batch of comments via `/youtubei/v1/next` using a comments continuation token.
    ///
    /// # Errors
    /// Returns an `Err` if `continuation` is empty or the InnerTube request fails.
    pub async fn fetch_comments(
        &self,
        session: Option<&AuthSession>,
        continuation: &str,
    ) -> Result<CommentPage, String> {
        if continuation.trim().is_empty() {
            return Err("Không có token để tải bình luận.".to_string());
        }
        let json = self
            .post_innertube("next", session, json!({ "continuation": continuation }))
            .await?;
        Ok(parse_comment_page(&json))
    }
}

/// Extracts plain text from common YouTube InnerTube text nodes (`simpleText`, `runs`, or `content`).
fn extract_text(v: &Value) -> String {
    if let Some(s) = v.get("simpleText").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(s) = v.get("content").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(runs) = v.get("runs").and_then(Value::as_array) {
        let mut buf = String::new();
        for r in runs {
            if let Some(t) = r.get("text").and_then(Value::as_str) {
                buf.push_str(t);
            }
        }
        return buf;
    }
    String::new()
}

/// Picks a compact thumbnail URL (~320-480px wide) to minimize thumbnail RAM and download latency.
fn pick_thumbnail_url(thumbs: Option<&Vec<Value>>, video_id: &str) -> String {
    if let Some(arr) = thumbs {
        // Prefer medium-resolution thumbnail (~320..=480 px) over huge 1280px images.
        for item in arr {
            let width = item.get("width").and_then(Value::as_u64).unwrap_or(0);
            if (300..=500).contains(&width)
                && let Some(url) = item.get("url").and_then(Value::as_str)
            {
                return normalize_thumb_url(url);
            }
        }
        if let Some(first) = arr.first().and_then(|i| i.get("url")).and_then(Value::as_str) {
            return normalize_thumb_url(first);
        }
    }
    format!("https://i.ytimg.com/vi/{video_id}/mqdefault.jpg")
}

/// Ensures protocol-relative thumbnail URLs (`//i.ytimg.com/...`) include `https:`.
fn normalize_thumb_url(url: &str) -> String {
    if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url.to_string()
    }
}

/// Parses a classic InnerTube video renderer (`videoRenderer`, `gridVideoRenderer`, `compactVideoRenderer`).
fn parse_classic_video_renderer(obj: &Value) -> Option<VideoCard> {
    let video_id = obj.get("videoId").and_then(Value::as_str)?;
    if !is_valid_video_id(video_id) {
        return None;
    }
    let title = obj.get("title").map(extract_text).unwrap_or_default();
    if title.is_empty() {
        return None;
    }

    let channel = obj
        .get("ownerText")
        .or_else(|| obj.get("shortBylineText"))
        .or_else(|| obj.get("longBylineText"))
        .map(extract_text)
        .unwrap_or_default();

    let views = obj
        .get("shortViewCountText")
        .or_else(|| obj.get("viewCountText"))
        .map(extract_text)
        .unwrap_or_default();
    let published = obj
        .get("publishedTimeText")
        .map(extract_text)
        .unwrap_or_default();
    let meta = match (views.is_empty(), published.is_empty()) {
        (false, false) => format!("{views} • {published}"),
        (false, true) => views,
        (true, false) => published,
        (true, true) => String::new(),
    };

    let duration = obj
        .get("lengthText")
        .map(extract_text)
        .unwrap_or_default();

    let thumbs = obj
        .get("thumbnail")
        .and_then(|t| t.get("thumbnails"))
        .and_then(Value::as_array);
    let thumbnail_url = pick_thumbnail_url(thumbs, video_id);

    Some(VideoCard {
        video_id: video_id.to_string(),
        title,
        channel,
        meta,
        duration,
        thumbnail_url,
    })
}

/// Parses YouTube's newer `lockupViewModel` card format used across 2025/2026 Home and Search feeds.
fn parse_lockup_view_model(obj: &Value) -> Option<VideoCard> {
    let content_type = obj.get("contentType").and_then(Value::as_str).unwrap_or("");
    if !content_type.is_empty() && !content_type.contains("VIDEO") {
        return None;
    }
    let video_id = obj.get("contentId").and_then(Value::as_str)?;
    if !is_valid_video_id(video_id) {
        return None;
    }

    let meta_vm = obj.get("metadata")?.get("lockupMetadataViewModel")?;
    let title = meta_vm.get("title").map(extract_text).unwrap_or_default();
    if title.is_empty() {
        return None;
    }

    let mut row_texts = Vec::new();
    if let Some(rows) = meta_vm
        .get("metadata")
        .and_then(|m| m.get("contentMetadataViewModel"))
        .and_then(|m| m.get("metadataRows"))
        .and_then(Value::as_array)
    {
        for row in rows {
            if let Some(parts) = row.get("metadataParts").and_then(Value::as_array) {
                let joined: Vec<String> = parts
                    .iter()
                    .filter_map(|p| p.get("text").map(extract_text))
                    .filter(|s| !s.is_empty())
                    .collect();
                if !joined.is_empty() {
                    row_texts.push(joined.join(" • "));
                }
            }
        }
    }

    let channel = row_texts.first().cloned().unwrap_or_default();
    let meta = row_texts.get(1).cloned().unwrap_or_default();

    let mut duration = String::new();
    if let Some(overlays) = obj
        .get("contentImage")
        .and_then(|c| c.get("thumbnailViewModel"))
        .and_then(|t| t.get("overlays"))
        .and_then(Value::as_array)
    {
        for ov in overlays {
            if let Some(badges) = ov
                .get("thumbnailOverlayBadgeViewModel")
                .and_then(|b| b.get("thumbnailBadges"))
                .and_then(Value::as_array)
            {
                for badge in badges {
                    if let Some(txt) = badge
                        .get("thumbnailBadgeViewModel")
                        .and_then(|b| b.get("text"))
                        .and_then(Value::as_str)
                        && !txt.is_empty()
                    {
                        duration = txt.to_string();
                        break;
                    }
                }
            }
        }
    }

    let thumbs = obj
        .get("contentImage")
        .and_then(|c| c.get("thumbnailViewModel"))
        .and_then(|t| t.get("image"))
        .and_then(|i| i.get("sources"))
        .and_then(Value::as_array);
    let thumbnail_url = pick_thumbnail_url(thumbs, video_id);

    Some(VideoCard {
        video_id: video_id.to_string(),
        title,
        channel,
        meta,
        duration,
        thumbnail_url,
    })
}

/// Recursively walks an InnerTube JSON payload to collect deduplicated [`VideoCard`] items and
/// the first continuation token for pagination.
fn parse_feed_page(root: &Value) -> FeedPage {
    let mut videos = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut continuation = None;

    fn walk(
        val: &Value,
        videos: &mut Vec<VideoCard>,
        seen_ids: &mut HashSet<String>,
        continuation: &mut Option<String>,
    ) {
        match val {
            Value::Object(map) => {
                for key in ["videoRenderer", "gridVideoRenderer", "compactVideoRenderer"] {
                    if let Some(node) = map.get(key)
                        && let Some(card) = parse_classic_video_renderer(node)
                        && seen_ids.insert(card.video_id.clone())
                    {
                        videos.push(card);
                    }
                }
                if let Some(node) = map.get("lockupViewModel")
                    && let Some(card) = parse_lockup_view_model(node)
                    && seen_ids.insert(card.video_id.clone())
                {
                    videos.push(card);
                }
                if continuation.is_none()
                    && let Some(tok) = map
                        .get("continuationCommand")
                        .and_then(|c| c.get("token"))
                        .and_then(Value::as_str)
                    && !tok.is_empty()
                {
                    *continuation = Some(tok.to_string());
                }
                for child in map.values() {
                    walk(child, videos, seen_ids, continuation);
                }
            }
            Value::Array(arr) => {
                for item in arr {
                    walk(item, videos, seen_ids, continuation);
                }
            }
            _ => {}
        }
    }

    walk(root, &mut videos, &mut seen_ids, &mut continuation);
    FeedPage {
        videos,
        continuation,
    }
}

/// Parses Watch page metadata, description, right-hand related videos, and comments continuation token.
fn parse_watch_details(root: &Value, video_id: &str) -> WatchDetails {
    let mut title = String::new();
    let mut views = String::new();
    let mut date_text = String::new();
    let mut channel = String::new();
    let mut subscribers = String::new();
    let mut description = String::new();
    let mut comments_token: Option<String> = None;

    // Extract primary & secondary info from twoColumnWatchNextResults.results.
    if let Some(contents) = root
        .pointer("/contents/twoColumnWatchNextResults/results/results/contents")
        .and_then(Value::as_array)
    {
        for item in contents {
            if let Some(primary) = item.get("videoPrimaryInfoRenderer") {
                title = primary.get("title").map(extract_text).unwrap_or_default();
                views = primary
                    .pointer("/viewCount/videoViewCountRenderer/viewCount")
                    .or_else(|| primary.pointer("/viewCount/videoViewCountRenderer/shortViewCount"))
                    .map(extract_text)
                    .unwrap_or_default();
                date_text = primary.get("dateText").map(extract_text).unwrap_or_default();
            }
            if let Some(secondary) = item.get("videoSecondaryInfoRenderer") {
                if let Some(owner) = secondary.pointer("/owner/videoOwnerRenderer") {
                    channel = owner.get("title").map(extract_text).unwrap_or_default();
                    subscribers = owner
                        .get("subscriberCountText")
                        .map(extract_text)
                        .unwrap_or_default();
                }
                description = secondary
                    .get("attributedDescription")
                    .or_else(|| secondary.get("description"))
                    .map(extract_text)
                    .unwrap_or_default();
            }
        }
    }

    // Extract comments continuation token from engagementPanels (preferred) or inline itemSectionRenderer.
    if let Some(panels) = root.get("engagementPanels").and_then(Value::as_array) {
        for panel in panels {
            let Some(list_renderer) = panel.get("engagementPanelSectionListRenderer") else {
                continue;
            };
            let is_comments = list_renderer
                .get("panelIdentifier")
                .and_then(Value::as_str)
                == Some("engagement-panel-comments-section");
            if is_comments {
                comments_token = find_first_continuation_token(list_renderer);
                if comments_token.is_some() {
                    break;
                }
            }
        }
    }

    // Extract right-hand related videos from secondaryResults.
    let mut related = Vec::new();
    if let Some(sec) = root.pointer("/contents/twoColumnWatchNextResults/secondaryResults") {
        let page = parse_feed_page(sec);
        related = page
            .videos
            .into_iter()
            .filter(|v| v.video_id != video_id)
            .collect();
    }

    let views_and_date = match (views.is_empty(), date_text.is_empty()) {
        (false, false) => format!("{views} • {date_text}"),
        (false, true) => views,
        (true, false) => date_text,
        (true, true) => String::new(),
    };

    WatchDetails {
        video_id: video_id.to_string(),
        title,
        channel,
        subscribers,
        views_and_date,
        description,
        related,
        comments_token,
    }
}

/// Finds the first non-empty `continuationCommand.token` inside a JSON subtree.
fn find_first_continuation_token(val: &Value) -> Option<String> {
    match val {
        Value::Object(map) => {
            if let Some(tok) = map
                .get("continuationCommand")
                .and_then(|c| c.get("token"))
                .and_then(Value::as_str)
                && !tok.is_empty()
            {
                return Some(tok.to_string());
            }
            for child in map.values() {
                if let Some(found) = find_first_continuation_token(child) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_first_continuation_token),
        _ => None,
    }
}

/// Parses a `/youtubei/v1/next` comments continuation response supporting both YouTube's modern
/// `commentEntityPayload` (entityBatchUpdate) and classic `commentRenderer` formats.
fn parse_comment_page(root: &Value) -> CommentPage {
    let mut comments = Vec::new();
    let mut seen_texts = HashSet::new();

    // 1. Modern YouTube comment payloads inside frameworkUpdates.entityBatchUpdate.mutations.
    if let Some(mutations) = root
        .pointer("/frameworkUpdates/entityBatchUpdate/mutations")
        .and_then(Value::as_array)
    {
        for m in mutations {
            let Some(payload) = m.pointer("/payload/commentEntityPayload") else {
                continue;
            };
            let text = payload
                .pointer("/properties/content/content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() || !seen_texts.insert(text.clone()) {
                continue;
            }
            let author = payload
                .pointer("/author/displayName")
                .and_then(Value::as_str)
                .unwrap_or("Người dùng")
                .to_string();
            let published = payload
                .pointer("/properties/publishedTime")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let likes = payload
                .pointer("/toolbar/likeCountNotliked")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            comments.push(CommentItem {
                author,
                published,
                text,
                likes,
            });
        }
    }

    // 2. Fallback: classic `commentRenderer` nodes if modern entity payloads were not returned.
    if comments.is_empty() {
        fn walk_classic(val: &Value, out: &mut Vec<CommentItem>, seen: &mut HashSet<String>) {
            match val {
                Value::Object(map) => {
                    if let Some(cr) = map.get("commentRenderer") {
                        let text = cr.get("contentText").map(extract_text).unwrap_or_default();
                        let text = text.trim().to_string();
                        if !text.is_empty() && seen.insert(text.clone()) {
                            let author = cr
                                .get("authorText")
                                .map(extract_text)
                                .unwrap_or_else(|| "Người dùng".to_string());
                            let published = cr
                                .get("publishedTimeText")
                                .map(extract_text)
                                .unwrap_or_default();
                            let likes = cr.get("voteCount").map(extract_text).unwrap_or_default();
                            out.push(CommentItem {
                                author,
                                published,
                                text,
                                likes,
                            });
                        }
                    }
                    for child in map.values() {
                        walk_classic(child, out, seen);
                    }
                }
                Value::Array(arr) => {
                    for item in arr {
                        walk_classic(item, out, seen);
                    }
                }
                _ => {}
            }
        }
        walk_classic(root, &mut comments, &mut seen_texts);
    }

    // Extract the next comments pagination token from onResponseReceivedEndpoints.
    let continuation = root
        .get("onResponseReceivedEndpoints")
        .and_then(find_first_continuation_token);

    CommentPage {
        comments,
        continuation,
    }
}
