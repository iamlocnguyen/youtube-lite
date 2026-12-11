//! Google/YouTube cookie session model, Netscape `cookies.txt` export, and DPAPI persistence.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::auth_file_path;
use crate::dpapi;

/// A single browser cookie extracted from WebView2.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCookie {
    pub domain: String,
    pub path: String,
    pub name: String,
    pub value: String,
    /// Unix timestamp in seconds (`0` for session cookies).
    pub expires: i64,
    pub secure: bool,
    pub http_only: bool,
}

/// Authenticated YouTube session backed by extracted Google/YouTube cookies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthSession {
    pub cookies: Vec<StoredCookie>,
    pub saved_at_unix: u64,
}

impl AuthSession {
    /// Constructs a new `AuthSession` stamped with the current Unix timestamp.
    pub fn new(cookies: Vec<StoredCookie>) -> Self {
        let saved_at_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            cookies,
            saved_at_unix,
        }
    }

    /// Looks up the first matching cookie value by exact `name`, preferring `.youtube.com` domains.
    pub fn cookie_value(&self, name: &str) -> Option<&str> {
        self.cookies
            .iter()
            .find(|c| c.name == name && c.domain.contains("youtube.com"))
            .or_else(|| self.cookies.iter().find(|c| c.name == name))
            .map(|c| c.value.as_str())
    }

    /// Returns `true` if the session contains the core YouTube authentication cookies
    /// (`LOGIN_INFO` plus at least one of `SAPISID` or `__Secure-3PAPISID`).
    pub fn is_authenticated(&self) -> bool {
        let has_login_info = self
            .cookie_value("LOGIN_INFO")
            .is_some_and(|v| !v.is_empty());
        let has_sapisid = self
            .cookie_value("SAPISID")
            .or_else(|| self.cookie_value("__Secure-3PAPISID"))
            .is_some_and(|v| !v.is_empty());
        has_login_info && has_sapisid
    }

    /// Builds an HTTP `Cookie` request header containing all `youtube.com` cookies.
    pub fn youtube_cookie_header(&self) -> String {
        let mut seen = std::collections::HashSet::new();
        let mut parts = Vec::new();
        for c in &self.cookies {
            let domain = c.domain.to_ascii_lowercase();
            if (domain == "youtube.com" || domain.ends_with(".youtube.com"))
                && !c.name.is_empty()
                && seen.insert(c.name.as_str())
            {
                parts.push(format!("{}={}", c.name, c.value));
            }
        }
        parts.join("; ")
    }

    /// Formats all stored cookies into Netscape HTTP Cookie File format for `yt-dlp`/`mpv`.
    ///
    /// Preserves `#HttpOnly_` prefixes so `yt-dlp` sees HttpOnly session cookies accurately.
    pub fn to_netscape_cookies_txt(&self) -> String {
        let mut out = String::from("# Netscape HTTP Cookie File\n");
        for c in &self.cookies {
            if c.domain.is_empty() || c.name.is_empty() {
                continue;
            }
            // Strip CR/LF/TAB to avoid malformed Netscape lines.
            let clean_val = c.value.replace(['\r', '\n', '\t'], "");
            let clean_name = c.name.replace(['\r', '\n', '\t'], "");
            let include_subdomains = if c.domain.starts_with('.') { "TRUE" } else { "FALSE" };
            let secure = if c.secure { "TRUE" } else { "FALSE" };
            let path = if c.path.is_empty() { "/" } else { c.path.as_str() };
            let domain_field = if c.http_only {
                format!("#HttpOnly_{}", c.domain)
            } else {
                c.domain.clone()
            };
            let expires = c.expires.max(0);
            out.push_str(&format!(
                "{domain_field}\t{include_subdomains}\t{path}\t{secure}\t{expires}\t{clean_name}\t{clean_val}\n"
            ));
        }
        out
    }

    /// Encrypts and writes this session to `%LOCALAPPDATA%\ytb-lite\auth.dpapi` atomically.
    ///
    /// Writes to a `.tmp` sibling file before renaming so a crash never corrupts an existing session.
    ///
    /// # Errors
    /// Returns an `Err` if JSON serialization, DPAPI encryption, or filesystem I/O fails.
    pub fn save_dpapi(&self) -> Result<(), String> {
        let target = auth_file_path()?;
        self.save_dpapi_to(&target)
    }

    /// Encrypts and writes this session to a specific `path` using Windows DPAPI.
    ///
    /// # Errors
    /// Returns an `Err` if serialization, DPAPI protection, or file write/rename fails.
    pub fn save_dpapi_to(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_vec(self)
            .map_err(|e| format!("Failed to serialize auth session: {e}"))?;
        let encrypted = dpapi::protect(&json)?;
        let tmp_path = path.with_extension("dpapi.tmp");
        std::fs::write(&tmp_path, &encrypted)
            .map_err(|e| format!("Failed to write temp auth file: {e}"))?;
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
        std::fs::rename(&tmp_path, path)
            .map_err(|e| format!("Failed to finalize auth file '{}': {e}", path.display()))?;
        Ok(())
    }

    /// Loads and decrypts the persisted session from `%LOCALAPPDATA%\ytb-lite\auth.dpapi`.
    ///
    /// Returns `Ok(None)` if no session file exists yet.
    /// Returns `Err` if the file exists but cannot be decrypted or parsed (corrupted data).
    pub fn load_dpapi() -> Result<Option<Self>, String> {
        let path = auth_file_path()?;
        Self::load_dpapi_from(&path)
    }

    /// Loads and decrypts an `AuthSession` from a specific `path`.
    ///
    /// # Errors
    /// Returns `Err` on I/O error, DPAPI decryption failure, or malformed JSON.
    pub fn load_dpapi_from(path: &Path) -> Result<Option<Self>, String> {
        if !path.exists() {
            return Ok(None);
        }
        let ciphertext = std::fs::read(path)
            .map_err(|e| format!("Failed to read auth file '{}': {e}", path.display()))?;
        let plaintext = dpapi::unprotect(&ciphertext)?;
        let session: Self = serde_json::from_slice(&plaintext)
            .map_err(|e| format!("Failed to parse decrypted auth session: {e}"))?;
        Ok(Some(session))
    }

    /// Deletes the persisted DPAPI session file if present (used on Logout).
    ///
    /// # Errors
    /// Returns an `Err` if the file exists and cannot be removed.
    pub fn clear_saved() -> Result<(), String> {
        let path = auth_file_path()?;
        if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| format!("Failed to delete auth file '{}': {e}", path.display()))?;
        }
        Ok(())
    }
}
