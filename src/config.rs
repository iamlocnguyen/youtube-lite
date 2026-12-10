//! Application configuration, URL whitelisting, and low-RAM WebView2 settings.

use std::path::PathBuf;
use url::Url;

/// Mobile YouTube URL with `app=m&persist_app=1` so YouTube serves the lightweight mobile web
/// frontend instead of auto-redirecting desktop User-Agents to heavy `www.youtube.com`.
pub const LITE_YOUTUBE_URL: &str = "https://m.youtube.com/?app=m&persist_app=1";

/// Full desktop YouTube URL with `app=desktop&persist_app=1` available via `Ctrl+Shift+M`.
pub const DESKTOP_YOUTUBE_URL: &str = "https://www.youtube.com/?app=desktop&persist_app=1";

/// Default window dimensions chosen for comfortable video playback without wasting GPU surface RAM.
pub const DEFAULT_WINDOW_WIDTH: f64 = 1120.0;
pub const DEFAULT_WINDOW_HEIGHT: f64 = 720.0;

/// Active YouTube presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    /// Lightweight mobile web layout (`m.youtube.com`) for lowest RAM usage.
    Lite,
    /// Standard desktop web layout (`www.youtube.com`).
    Desktop,
}

impl ViewMode {
    /// Returns the root YouTube URL corresponding to this mode.
    pub fn home_url(self) -> &'static str {
        match self {
            Self::Lite => LITE_YOUTUBE_URL,
            Self::Desktop => DESKTOP_YOUTUBE_URL,
        }
    }

    /// Returns a short display label shown in the native window title bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Lite => "Lite",
            Self::Desktop => "Desktop",
        }
    }

    /// Toggles between Lite and Desktop modes.
    pub fn toggled(self) -> Self {
        match self {
            Self::Lite => Self::Desktop,
            Self::Desktop => Self::Lite,
        }
    }
}

/// Safe Chromium/WebView2 command-line flags that reduce background overhead, GPU memory bloat,
/// and JS heap growth without using unsupported/crash-prone flags like `--single-process`.
///
/// - `--disable-gpu`: eliminates the ~280 MB Chromium GPU compositor process (huge RAM win).
/// - `--js-flags=--max-old-space-size=48`: triggers V8 GC earlier to keep renderer heap compact.
/// - `--disable-features=...`: disables spare renderers, back-forward page cache, translation,
///   autofill, and media router services that hold extra RAM.
/// - `--disable-extensions`, `--disable-sync`, `--disable-component-update`, `--disable-background-networking`:
///   prevents WebView2 from spawning unnecessary background services and network polls.
/// - `--renderer-process-limit=1`: encourages Chromium to reuse a single renderer process.
/// - `--disk-cache-size=16777216`: limits disk cache to 16 MB to keep cache index memory small.
pub fn webview2_low_ram_args() -> &'static str {
    concat!(
        "--disable-gpu ",
        "--js-flags=--max-old-space-size=48 ",
        "--renderer-process-limit=1 ",
        "--disable-features=BackForwardCache,SpareRendererForSitePerProcess,Translate,AutofillServerCommunication,OptimizationHints,MediaRouter ",
        "--disable-extensions ",
        "--disable-sync ",
        "--disable-component-update ",
        "--disable-background-networking ",
        "--disable-default-apps ",
        "--disable-domain-reliability ",
        "--metrics-recording-only ",
        "--no-first-run ",
        "--disk-cache-size=16777216"
    )
}

/// Resolves and creates the persistent WebView2 user-data directory (`%LOCALAPPDATA%\ytb-lite\webview2`).
///
/// Persisting this folder keeps Google login cookies and YouTube preferences across restarts.
/// Returns an `Err` with a descriptive message if the OS data directory cannot be determined or created.
pub fn resolve_user_data_dir() -> Result<PathBuf, String> {
    let base = dirs::data_local_dir()
        .ok_or_else(|| "Unable to locate local application data directory (%LOCALAPPDATA%)".to_string())?;
    let dir = base.join("ytb-lite").join("webview2");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create WebView2 profile directory '{}': {e}", dir.display()))?;
    Ok(dir)
}

/// Returns `true` if `raw_url` belongs to a Google authentication/login endpoint.
///
/// These hosts are hard-whitelisted so ad-blocking rules can never break Google OAuth, 2FA,
/// passkey prompts, or account switching.
pub fn is_google_auth_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();

    matches!(
        host.as_str(),
        "accounts.google.com"
            | "accounts.youtube.com"
            | "myaccount.google.com"
            | "oauth2.googleapis.com"
            | "ssl.gstatic.com"
            | "www.gstatic.com"
            | "fonts.gstatic.com"
            | "consent.google.com"
            | "consent.youtube.com"
    ) || host.ends_with(".accounts.google.com")
}

/// Returns `true` if top-level navigation to `raw_url` is permitted inside YouTube Lite.
///
/// Blocks non-HTTPS schemes (`file://`, `javascript:`, `data:`) and unrelated external domains
/// so ad popups or malicious redirects cannot hijack the app window.
pub fn is_allowed_navigation_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };

    // Only HTTPS is allowed for top-level navigation (plus about:blank during WebView startup).
    if parsed.scheme() == "about" && raw_url == "about:blank" {
        return true;
    }
    if parsed.scheme() != "https" {
        return false;
    }

    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();

    host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtu.be"
        || host == "google.com"
        || host.ends_with(".google.com")
        || host == "gstatic.com"
        || host.ends_with(".gstatic.com")
        || host == "googleapis.com"
        || host.ends_with(".googleapis.com")
}

/// Converts a YouTube URL between Lite (`m.youtube.com`) and Desktop (`www.youtube.com`)
/// while preserving the current video/search path and query parameters.
///
/// Falls back to the target mode's home URL if `current_url` is invalid or not a YouTube URL.
pub fn switch_url_mode(current_url: &str, target: ViewMode) -> String {
    let Ok(mut parsed) = Url::parse(current_url) else {
        return target.home_url().to_string();
    };
    let Some(host) = parsed.host_str() else {
        return target.home_url().to_string();
    };
    let host_lower = host.to_ascii_lowercase();
    if host_lower != "youtube.com" && !host_lower.ends_with(".youtube.com") {
        return target.home_url().to_string();
    }

    let (new_host, app_param) = match target {
        ViewMode::Lite => ("m.youtube.com", "m"),
        ViewMode::Desktop => ("www.youtube.com", "desktop"),
    };
    if parsed.set_host(Some(new_host)).is_ok() {
        // Preserve existing query params (e.g., `v=...`) while updating `app` & `persist_app`.
        let kept_pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(k, _)| k != "app" && k != "persist_app")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        {
            let mut qp = parsed.query_pairs_mut();
            qp.clear();
            for (k, v) in kept_pairs {
                qp.append_pair(&k, &v);
            }
            qp.append_pair("app", app_param);
            qp.append_pair("persist_app", "1");
        }
        parsed.to_string()
    } else {
        target.home_url().to_string()
    }
}
