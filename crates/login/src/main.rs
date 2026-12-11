//! Isolated one-shot Google login helper (`ytb-login.exe`).
//!
//! Runs in a separate OS process so the main native GUI (`ytb-lite.exe`) never loads WebView2 DLLs.
//! Opens Google Sign-In, watches for YouTube session cookies (`LOGIN_INFO` + `SAPISID`), encrypts
//! them with Windows DPAPI into `%LOCALAPPDATA%\ytb-lite\auth.dpapi`, and exits cleanly.
//!
//! Exit codes:
//! - `0`: Login succeeded and encrypted cookies were saved.
//! - `2`: User closed the login window before completing authentication.
//! - `1`: Fatal initialization or storage error.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::time::Duration;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::WindowBuilder;
use wry::{NewWindowResponse, WebContext, WebViewBuilder};

use ytb_shared::config::{GOOGLE_LOGIN_URL, is_allowed_login_url, login_webview_data_dir};

/// Polling interval to check whether Google Sign-In has finished and written YouTube cookies.
const COOKIE_POLL_INTERVAL: Duration = Duration::from_millis(1200);

/// Custom events delivered from timer thread or WebView2 COM callbacks back to the `tao` event loop.
#[derive(Debug, Clone)]
enum LoginEvent {
    PollCookies,
    SavedAndExit,
    SaveError(String),
}

#[cfg(target_os = "windows")]
mod win_cookies {
    use std::cell::Cell;
    use std::rc::Rc;

    use tao::event_loop::EventLoopProxy;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2_2, ICoreWebView2CookieList,
    };
    use webview2_com::{GetCookiesCompletedHandler, take_pwstr};
    use windows_core::{BOOL, Interface, PCWSTR, PWSTR};
    use wry::{WebView, WebViewExtWindows};
    use ytb_shared::auth::{AuthSession, StoredCookie};

    use crate::LoginEvent;

    /// Returns `true` if `current_url` is on a `youtube.com` host (post-login redirect target).
    fn is_on_youtube_home(current_url: &str) -> bool {
        let lower = current_url.to_ascii_lowercase();
        lower.starts_with("https://www.youtube.com")
            || lower.starts_with("https://m.youtube.com")
            || lower.starts_with("https://youtube.com")
    }

    /// Reads all cookies from an `ICoreWebView2CookieList` into owned `StoredCookie` structs.
    fn extract_cookie_list(list: &ICoreWebView2CookieList) -> Vec<StoredCookie> {
        let mut count = 0u32;
        if unsafe { list.Count(&mut count) }.is_err() {
            return Vec::new();
        }

        let mut cookies = Vec::with_capacity(count as usize);
        for idx in 0..count {
            let Ok(cookie) = (unsafe { list.GetValueAtIndex(idx) }) else {
                continue;
            };

            let mut name_raw = PWSTR::null();
            let mut val_raw = PWSTR::null();
            let mut domain_raw = PWSTR::null();
            let mut path_raw = PWSTR::null();
            let mut expires = 0.0f64;
            let mut is_secure = BOOL(0);
            let mut is_http_only = BOOL(0);

            if unsafe { cookie.Name(&mut name_raw) }.is_err()
                || unsafe { cookie.Value(&mut val_raw) }.is_err()
                || unsafe { cookie.Domain(&mut domain_raw) }.is_err()
                || unsafe { cookie.Path(&mut path_raw) }.is_err()
            {
                continue;
            }
            let _ = unsafe { cookie.Expires(&mut expires) };
            let _ = unsafe { cookie.IsSecure(&mut is_secure) };
            let _ = unsafe { cookie.IsHttpOnly(&mut is_http_only) };

            let domain = take_pwstr(domain_raw);
            let domain_lower = domain.to_ascii_lowercase();
            // Keep only YouTube and Google cookies needed for InnerTube & yt-dlp playback.
            let is_relevant = domain_lower.contains("youtube.com") || domain_lower.contains("google.com");
            if !is_relevant {
                continue;
            }

            let expires_unix = if expires.is_finite() && expires > 0.0 {
                expires as i64
            } else {
                0
            };

            cookies.push(StoredCookie {
                domain,
                path: take_pwstr(path_raw),
                name: take_pwstr(name_raw),
                value: take_pwstr(val_raw),
                expires: expires_unix,
                secure: is_secure.as_bool(),
                http_only: is_http_only.as_bool(),
            });
        }
        cookies
    }

    /// Asynchronously queries WebView2's `CookieManager` if the user has landed on YouTube.
    ///
    /// Once `LOGIN_INFO` + `SAPISID` (or `__Secure-3PAPISID`) are present, saves the encrypted
    /// session via Windows DPAPI and notifies the event loop to exit cleanly.
    pub fn poll_and_export_if_logged_in(
        webview: &WebView,
        proxy: EventLoopProxy<LoginEvent>,
        in_flight: Rc<Cell<bool>>,
    ) {
        if in_flight.get() {
            return;
        }
        let Ok(current_url) = webview.url() else {
            return;
        };
        if !is_on_youtube_home(&current_url) {
            return;
        }

        let controller = webview.controller();
        let Ok(core): Result<ICoreWebView2, _> = (unsafe { controller.CoreWebView2() }) else {
            return;
        };
        let Ok(core2) = core.cast::<ICoreWebView2_2>() else {
            return;
        };
        let Ok(cookie_mgr) = (unsafe { core2.CookieManager() }) else {
            return;
        };

        in_flight.set(true);
        let flag = Rc::clone(&in_flight);
        let handler = GetCookiesCompletedHandler::create(Box::new(move |hr, list| {
            flag.set(false);
            if hr.is_err() {
                return Ok(());
            }
            if let Some(cookie_list) = list {
                let cookies = extract_cookie_list(&cookie_list);
                let session = AuthSession::new(cookies);
                if session.is_authenticated() {
                    match session.save_dpapi() {
                        Ok(()) => {
                            let _ = proxy.send_event(LoginEvent::SavedAndExit);
                        }
                        Err(err) => {
                            let _ = proxy.send_event(LoginEvent::SaveError(err));
                        }
                    }
                }
            }
            Ok(())
        }));

        // Passing PCWSTR::null() retrieves all cookies in the profile (including HttpOnly).
        if unsafe { cookie_mgr.GetCookies(PCWSTR::null(), &handler) }.is_err() {
            in_flight.set(false);
        }
    }
}

fn main() {
    let data_dir = match login_webview_data_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("Login helper startup error: {err}");
            std::process::exit(1);
        }
    };

    let event_loop = EventLoopBuilder::<LoginEvent>::with_user_event().build();
    let proxy: EventLoopProxy<LoginEvent> = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title("Đăng nhập Google — YouTube Lite (tự đóng sau khi hoàn tất)")
        .with_inner_size(LogicalSize::new(520.0, 680.0))
        .build(&event_loop)
        .expect("Failed to create Google login window");

    let mut web_context = WebContext::new(Some(data_dir));
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(GOOGLE_LOGIN_URL)
        .with_navigation_handler(|url| is_allowed_login_url(&url))
        .with_new_window_req_handler(|url, _| {
            if is_allowed_login_url(&url) {
                NewWindowResponse::Allow
            } else {
                NewWindowResponse::Deny
            }
        })
        .build(&window)
        .expect("Failed to initialize WebView2 for Google Sign-In");

    // Drive periodic cookie polling via `EventLoopProxy::send_event` (posts a real Win32 message)
    // so polling always fires reliably even while WebView2 holds window focus.
    let ticker_proxy = proxy.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(COOKIE_POLL_INTERVAL);
        if ticker_proxy.send_event(LoginEvent::PollCookies).is_err() {
            break;
        }
    });

    let poll_in_flight = std::rc::Rc::new(std::cell::Cell::new(false));
    let mut exit_code: i32 = 2;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::UserEvent(LoginEvent::PollCookies) => {
                if let Ok(url) = webview.url()
                    && let Some(host) = url
                        .strip_prefix("https://")
                        .and_then(|s| s.split('/').next())
                {
                    window.set_title(&format!("Đăng nhập Google — YouTube Lite ({host})"));
                }
                #[cfg(target_os = "windows")]
                win_cookies::poll_and_export_if_logged_in(
                    &webview,
                    proxy.clone(),
                    std::rc::Rc::clone(&poll_in_flight),
                );
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::ExitWithCode(exit_code);
            }
            Event::UserEvent(LoginEvent::SavedAndExit) => {
                exit_code = 0;
                *control_flow = ControlFlow::ExitWithCode(0);
            }
            Event::UserEvent(LoginEvent::SaveError(err)) => {
                eprintln!("Failed to persist Google cookies: {err}");
                exit_code = 1;
                *control_flow = ControlFlow::ExitWithCode(1);
            }
            _ => {}
        }
    });
}
