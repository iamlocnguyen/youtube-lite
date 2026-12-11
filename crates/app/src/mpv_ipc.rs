//! Native `mpv` playback controller using Windows Named Pipe JSON IPC (`--input-ipc-server`).
//!
//! Spawns a single reusable `mpv` window configured with hardware decoding (`--hwdec=auto-safe`)
//! and `yt-dlp` stream extraction, forwarding playback commands (`loadfile`, `pause`, `seek`,
//! `volume`, `quit`) over a per-process Named Pipe.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use serde_json::json;
use ytb_shared::auth::AuthSession;
use ytb_shared::config::{find_binary, is_valid_video_id};

/// Video quality ceiling selectable from the native toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityPreset {
    P480,
    P720,
    P1080,
    P1440,
    Best,
}

impl QualityPreset {
    /// Human-readable label shown in the UI selector.
    pub fn label(self) -> &'static str {
        match self {
            Self::P480 => "480p",
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::P1440 => "1440p",
            Self::Best => "Best",
        }
    }

    /// Returns the `yt-dlp` format selector string for this preset.
    pub fn ytdl_format(self) -> &'static str {
        match self {
            Self::P480 => "bestvideo[height<=480]+bestaudio/best[height<=480]/best",
            Self::P720 => "bestvideo[height<=720]+bestaudio/best[height<=720]/best",
            Self::P1080 => "bestvideo[height<=1080]+bestaudio/best[height<=1080]/best",
            Self::P1440 => "bestvideo[height<=1440]+bestaudio/best[height<=1440]/best",
            Self::Best => "bestvideo+bestaudio/best",
        }
    }
}

/// Manages the lifecycle and IPC channel of a standalone `mpv` player process.
pub struct MpvController {
    child: Option<Child>,
    pipe_name: String,
    temp_cookie_path: Option<PathBuf>,
    current_title: Option<String>,
    paused: bool,
    volume: i32,
}

impl MpvController {
    /// Creates a new idle controller with a unique per-PID Named Pipe path.
    pub fn new() -> Self {
        let pid = std::process::id();
        Self {
            child: None,
            pipe_name: format!(r"\\.\pipe\ytb-lite-mpv-{pid}"),
            temp_cookie_path: None,
            current_title: None,
            paused: false,
            volume: 85,
        }
    }

    /// Returns `true` if the managed `mpv` child process is currently alive.
    pub fn is_running(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(None) => return true,
                Ok(Some(_)) | Err(_) => {
                    self.child = None;
                    self.current_title = None;
                    self.paused = false;
                    self.cleanup_temp_cookie();
                }
            }
        }
        false
    }

    /// Returns the title of the currently playing video, if `mpv` is active.
    pub fn current_title(&self) -> Option<&str> {
        self.current_title.as_deref()
    }

    /// Returns the last known pause state.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Returns the current target volume (`0..=100`).
    pub fn volume(&self) -> i32 {
        self.volume
    }

    /// Plays `video_id` in `mpv` at the requested `quality`, optionally passing authenticated cookies.
    ///
    /// Reuses an existing `mpv` window via Named Pipe `loadfile` when already running.
    ///
    /// # Errors
    /// Returns an `Err` if `video_id` fails strict validation, `mpv.exe`/`yt-dlp.exe` cannot be
    /// found, temp cookie creation fails, or launching/messaging `mpv` fails.
    pub fn play_video(
        &mut self,
        video_id: &str,
        title: &str,
        quality: QualityPreset,
        session: Option<&AuthSession>,
    ) -> Result<(), String> {
        if !is_valid_video_id(video_id) {
            return Err("Mã video không hợp lệ (từ chối để đảm bảo an toàn).".to_string());
        }

        let mpv_path = find_binary("mpv.exe").ok_or_else(|| {
            "Chưa tìm thấy mpv.exe. Hãy chạy install.bat để tự động tải mpv & yt-dlp."
                .to_string()
        })?;
        let ytdlp_path = find_binary("yt-dlp.exe").ok_or_else(|| {
            "Chưa tìm thấy yt-dlp.exe. Hãy chạy install.bat để tự động tải mpv & yt-dlp."
                .to_string()
        })?;

        let url = format!("https://www.youtube.com/watch?v={video_id}");

        // Refresh temporary Netscape cookies file if logged in so yt-dlp can access age-restricted/auth streams.
        self.refresh_temp_cookie(session)?;

        if self.is_running() {
            // Update format before loading the next video so quality changes take effect immediately.
            let fmt_cmd = json!({ "command": ["set_property", "ytdl-format", quality.ytdl_format()] });
            let _ = self.send_ipc_line(&fmt_cmd.to_string());

            let load_cmd = json!({ "command": ["loadfile", url, "replace"] });
            self.send_ipc_line(&load_cmd.to_string())?;
            self.current_title = Some(title.to_string());
            self.paused = false;
            return Ok(());
        }

        let mut cmd = Command::new(&mpv_path);
        cmd.arg(&url)
            .arg(format!("--input-ipc-server={}", self.pipe_name))
            .arg("--force-window=yes")
            .arg("--hwdec=auto-safe")
            // Cap mpv demuxer buffers (default is 150 MiB + 50 MiB) to cut playback RAM by ~100+ MB
            // while keeping 10s of smooth readahead and backward seek for 1080p streams.
            .arg("--cache=yes")
            .arg("--demuxer-max-bytes=24MiB")
            .arg("--demuxer-max-back-bytes=6MiB")
            .arg("--cache-secs=10")
            .arg("--vd-lavc-threads=2")
            .arg("--osd-level=1")
            .arg("--sub-auto=fuzzy")
            .arg("--slang=vi,en")
            .arg(format!("--volume={}", self.volume))
            .arg(format!("--ytdl-format={}", quality.ytdl_format()))
            .arg(format!(
                "--script-opts=ytdl_hook-ytdl_path={}",
                ytdlp_path.display()
            ))
            .arg(format!("--force-media-title={title}"));

        if let Some(ref cookie_path) = self.temp_cookie_path {
            cmd.arg(format!("--ytdl-raw-options=cookies={}", cookie_path.display()));
        }

        let child = cmd
            .spawn()
            .map_err(|e| format!("Không thể khởi chạy mpv.exe: {e}"))?;
        self.child = Some(child);
        self.current_title = Some(title.to_string());
        self.paused = false;
        Ok(())
    }

    /// Toggles playback pause state via Named Pipe IPC.
    pub fn toggle_pause(&mut self) -> Result<(), String> {
        if !self.is_running() {
            return Ok(());
        }
        let next = !self.paused;
        let cmd = json!({ "command": ["set_property", "pause", next] });
        self.send_ipc_line(&cmd.to_string())?;
        self.paused = next;
        Ok(())
    }

    /// Seeks relative to the current playback position by `delta_seconds` (positive or negative).
    pub fn seek_relative(&mut self, delta_seconds: i32) -> Result<(), String> {
        if !self.is_running() {
            return Ok(());
        }
        let cmd = json!({ "command": ["seek", delta_seconds, "relative"] });
        self.send_ipc_line(&cmd.to_string())
    }

    /// Sets `mpv` playback volume clamped to `0..=100`.
    pub fn set_volume(&mut self, volume: i32) -> Result<(), String> {
        let clamped = volume.clamp(0, 100);
        self.volume = clamped;
        if !self.is_running() {
            return Ok(());
        }
        let cmd = json!({ "command": ["set_property", "volume", clamped] });
        self.send_ipc_line(&cmd.to_string())
    }

    /// Gracefully stops `mpv` (via IPC `quit`, falling back to `kill`) and removes any temp cookie file.
    pub fn stop(&mut self) {
        if self.is_running() {
            let _ = self.send_ipc_line(r#"{"command":["quit"]}"#);
            if let Some(mut child) = self.child.take() {
                // Give mpv a short window to exit cleanly before forcing termination.
                for _ in 0..8 {
                    if let Ok(Some(_)) = child.try_wait() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(40));
                }
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        self.current_title = None;
        self.paused = false;
        self.cleanup_temp_cookie();
    }

    /// Writes a single newline-delimited JSON command to `mpv`'s Windows Named Pipe.
    fn send_ipc_line(&self, json_line: &str) -> Result<(), String> {
        let mut last_err = String::new();
        for _ in 0..5 {
            match OpenOptions::new().write(true).open(&self.pipe_name) {
                Ok(mut pipe) => {
                    pipe.write_all(json_line.as_bytes())
                        .and_then(|_| pipe.write_all(b"\n"))
                        .and_then(|_| pipe.flush())
                        .map_err(|e| format!("Lỗi gửi lệnh tới mpv IPC: {e}"))?;
                    return Ok(());
                }
                Err(e) => {
                    last_err = e.to_string();
                    thread::sleep(Duration::from_millis(60));
                }
            }
        }
        Err(format!("Không kết nối được mpv IPC ({}): {last_err}", self.pipe_name))
    }

    /// Writes a temporary Netscape `cookies.txt` file when logged in, or deletes it when logged out.
    fn refresh_temp_cookie(&mut self, session: Option<&AuthSession>) -> Result<(), String> {
        let Some(auth) = session.filter(|s| s.is_authenticated()) else {
            self.cleanup_temp_cookie();
            return Ok(());
        };
        let path = std::env::temp_dir().join(format!("ytb-lite-cookies-{}.txt", std::process::id()));
        std::fs::write(&path, auth.to_netscape_cookies_txt())
            .map_err(|e| format!("Không thể tạo file cookie tạm cho yt-dlp: {e}"))?;
        self.temp_cookie_path = Some(path);
        Ok(())
    }

    /// Deletes the temporary Netscape cookie file from `%TEMP%` if present.
    fn cleanup_temp_cookie(&mut self) {
        if let Some(path) = self.temp_cookie_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for MpvController {
    fn drop(&mut self) {
        self.stop();
    }
}
