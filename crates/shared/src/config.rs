//! Paths, URL whitelists, and strict input validators for `ytb-lite`.

use std::path::PathBuf;
use url::Url;

/// Google login URL that redirects back to YouTube once authentication completes.
pub const GOOGLE_LOGIN_URL: &str =
    "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fwww.youtube.com%2F";

/// Returns and creates the application data directory (`%LOCALAPPDATA%\ytb-lite`).
///
/// # Errors
/// Returns an `Err` if `%LOCALAPPDATA%` cannot be resolved or directory creation fails.
pub fn app_data_dir() -> Result<PathBuf, String> {
    let base = dirs::data_local_dir()
        .ok_or_else(|| "Unable to locate %LOCALAPPDATA% directory".to_string())?;
    let dir = base.join("ytb-lite");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create app data directory '{}': {e}", dir.display()))?;
    Ok(dir)
}

/// Returns the DPAPI-encrypted auth session file path (`%LOCALAPPDATA%\ytb-lite\auth.dpapi`).
///
/// # Errors
/// Propagates errors from [`app_data_dir`].
pub fn auth_file_path() -> Result<PathBuf, String> {
    Ok(app_data_dir()?.join("auth.dpapi"))
}

/// Returns the dedicated directory for portable helper binaries (`%LOCALAPPDATA%\ytb-lite\bin`).
///
/// # Errors
/// Propagates errors from [`app_data_dir`].
pub fn portable_bin_dir() -> Result<PathBuf, String> {
    let dir = app_data_dir()?.join("bin");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create bin directory '{}': {e}", dir.display()))?;
    Ok(dir)
}

/// Returns the temporary WebView2 profile directory used exclusively by `ytb-login`.
///
/// Keeping this isolated from the main GUI ensures `ytb-lite` never touches WebView2 files.
///
/// # Errors
/// Propagates errors from [`app_data_dir`].
pub fn login_webview_data_dir() -> Result<PathBuf, String> {
    let dir = app_data_dir()?.join("login-webview2");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create login WebView2 directory '{}': {e}", dir.display()))?;
    Ok(dir)
}

/// Locates an executable by checking:
/// 1. Same directory as the current executable (`ytb-lite.exe`)
/// 2. Portable bin directory (`%LOCALAPPDATA%\ytb-lite\bin`)
/// 3. System `PATH`
///
/// Returns `None` if the binary cannot be found in any of those locations.
pub fn find_binary(exe_name: &str) -> Option<PathBuf> {
    if let Ok(current_exe) = std::env::current_exe()
        && let Some(dir) = current_exe.parent()
    {
        let sibling = dir.join(exe_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }

    if let Ok(bin_dir) = portable_bin_dir() {
        let portable = bin_dir.join(exe_name);
        if portable.is_file() {
            return Some(portable);
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for entry in std::env::split_paths(&path_var) {
            let candidate = entry.join(exe_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// Validates that `video_id` matches YouTube's strict 11-character ID format (`[A-Za-z0-9_-]{11}`).
///
/// Enforcing this at the boundary prevents command/flag injection when constructing YouTube URLs
/// passed to external processes (`mpv`, `yt-dlp`).
pub fn is_valid_video_id(video_id: &str) -> bool {
    video_id.len() == 11
        && video_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Returns `true` if `host` is a Google primary or regional ccTLD host
/// (e.g. `google.com`, `accounts.google.com`, `www.google.com.vn`, `accounts.google.co.uk`).
fn is_google_domain(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    // Match `google.<tld>` (e.g., google.com, google.vn) or `<sub...>.google.<tld>`
    // and `google.<sld>.<tld>` (e.g., google.com.vn, google.co.uk).
    let n = labels.len();
    let is_two_part = labels[n - 2] == "google" && !labels[n - 1].is_empty();
    let is_three_part = n >= 3
        && labels[n - 3] == "google"
        && matches!(labels[n - 2], "com" | "co" | "org" | "net")
        && labels[n - 1].len() == 2;
    is_two_part || is_three_part
}

/// Returns `true` if `raw_url` is permitted for top-level navigation inside the `ytb-login` helper.
///
/// Only HTTPS YouTube/Google domains (including regional `google.com.vn` / `google.co.*` redirect
/// hosts used by Google `CheckCookie`/`SetSID`, plus `about:blank`) are permitted.
pub fn is_allowed_login_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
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
        || is_google_domain(&host)
        || host == "gstatic.com"
        || host.ends_with(".gstatic.com")
        || host == "googleapis.com"
        || host.ends_with(".googleapis.com")
        || host == "googleusercontent.com"
        || host.ends_with(".googleusercontent.com")
        || host == "ytimg.com"
        || host.ends_with(".ytimg.com")
        || host == "ggpht.com"
        || host.ends_with(".ggpht.com")
        || host == "gvt1.com"
        || host.ends_with(".gvt1.com")
}
