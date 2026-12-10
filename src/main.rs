//! YouTube Lite — Lightweight, ad-free Rust desktop client for YouTube using Windows WebView2.
//!
//! Keyboard shortcuts:
//! - `Ctrl+Shift+M`: Toggle between Lite (`m.youtube.com`) and Desktop (`www.youtube.com`)
//! - `Ctrl+Shift+A`: Toggle AdBlock on/off
//! - `Alt+Left` / `Alt+Right`: Navigate back / forward
//! - `F5`: Reload current page

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod adblock_engine;
mod config;
mod webview_hooks;

use std::rc::Rc;
use std::time::{Duration, Instant};

use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::WindowBuilder;
use wry::http::Request;
use wry::{NewWindowResponse, WebContext, WebViewBuilder};
#[cfg(target_os = "windows")]
use wry::WebViewBuilderExtWindows;

use crate::adblock_engine::AdBlocker;
use crate::config::{
    DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, ViewMode, is_allowed_navigation_url,
    resolve_user_data_dir, switch_url_mode, webview2_low_ram_args,
};

/// Initialization script embedded at compile time to prune YouTube ad JSON and forward shortcuts.
const YOUTUBE_LITE_SCRIPT: &str = include_str!("scripts/youtube_lite.js");

/// Interval between automatic host-side memory trim passes while the app is running.
const MEMORY_TRIM_INTERVAL: Duration = Duration::from_secs(30);

/// Short delay after startup before the first post-load memory trim pass runs.
const INITIAL_TRIM_DELAY: Duration = Duration::from_secs(6);

/// Custom application events dispatched from WebView IPC or COM callbacks back to the main UI loop.
#[derive(Debug, Clone)]
enum AppEvent {
    ToggleMode,
    ToggleAdBlock,
    Reload,
    GoBack,
    GoForward,
    RefreshTitle,
}

/// Formats the native window title to show live ad-block stats and active mode without extra UI RAM.
fn format_window_title(mode: ViewMode, adblock_enabled: bool, blocked: u64) -> String {
    let shield = if adblock_enabled {
        format!("Shield ON ({blocked} blocked)")
    } else {
        "Shield OFF".to_string()
    };
    format!("YouTube Lite | {} | {} | Ctrl+Shift+M: Mode", mode.label(), shield)
}

/// Parses an IPC action string sent from `youtube_lite.js` into an `AppEvent`.
fn parse_ipc_action(body: &str) -> Option<AppEvent> {
    match body.trim() {
        "toggle_mode" => Some(AppEvent::ToggleMode),
        "toggle_adblock" => Some(AppEvent::ToggleAdBlock),
        "reload" => Some(AppEvent::Reload),
        "back" => Some(AppEvent::GoBack),
        "forward" => Some(AppEvent::GoForward),
        _ => None,
    }
}

/// Sends an `AppEvent` to the main event loop, ignoring errors if the loop is already shutting down.
fn send_event(proxy: &EventLoopProxy<AppEvent>, event: AppEvent) {
    let _ = proxy.send_event(event);
}

fn main() {
    let data_dir = match resolve_user_data_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("Fatal startup error: {err}");
            std::process::exit(1);
        }
    };

    let adblocker = Rc::new(AdBlocker::with_embedded_rules());
    let mut mode = ViewMode::Lite;

    let event_loop = EventLoopBuilder::<AppEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title(format_window_title(mode, true, 0))
        .with_inner_size(LogicalSize::new(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT))
        .build(&event_loop)
        .expect("Failed to create main application window");

    // Persist cookies/login state in %LOCALAPPDATA%\ytb-lite\webview2.
    let mut web_context = WebContext::new(Some(data_dir));

    let ipc_proxy = proxy.clone();
    let mut builder = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_url(mode.home_url())
        .with_initialization_script(YOUTUBE_LITE_SCRIPT)
        .with_navigation_handler(|url| is_allowed_navigation_url(&url))
        .with_new_window_req_handler(|url, _features| {
            // Prevent popup spam; only allow whitelisted auth/YouTube popups if strictly needed.
            if is_allowed_navigation_url(&url) {
                NewWindowResponse::Allow
            } else {
                NewWindowResponse::Deny
            }
        })
        .with_ipc_handler(move |req: Request<String>| {
            if let Some(event) = parse_ipc_action(req.body()) {
                send_event(&ipc_proxy, event);
            }
        });

    #[cfg(target_os = "windows")]
    {
        builder = builder.with_additional_browser_args(webview2_low_ram_args());
    }

    let webview = builder
        .build(&window)
        .expect("Failed to initialize WebView2. Ensure Microsoft Edge WebView2 Runtime is installed.");

    // Install COM-level network adblock + low-memory target level on Windows.
    let title_proxy = proxy.clone();
    if let Err(err) = webview_hooks::install_webview2_hooks(
        &webview,
        Rc::clone(&adblocker),
        Rc::new(move || send_event(&title_proxy, AppEvent::RefreshTitle)),
    ) {
        eprintln!("Warning: WebView2 hook initialization failed: {err}");
    }

    // Schedule the first memory trim shortly after initial page load completes.
    let mut next_trim = Instant::now() + INITIAL_TRIM_DELAY;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::WaitUntil(next_trim);

        match event {
            Event::NewEvents(StartCause::ResumeTimeReached { .. }) => {
                webview_hooks::trim_memory(&webview);
                next_trim = Instant::now() + MEMORY_TRIM_INTERVAL;
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::Focused(false),
                ..
            } => {
                // Reclaim working-set pages whenever the user switches away or minimizes.
                webview_hooks::trim_memory(&webview);
                next_trim = Instant::now() + MEMORY_TRIM_INTERVAL;
            }
            Event::UserEvent(app_event) => match app_event {
                AppEvent::ToggleMode => {
                    mode = mode.toggled();
                    let current = webview.url().unwrap_or_default();
                    let target_url = switch_url_mode(&current, mode);
                    let _ = webview.load_url(&target_url);
                    window.set_title(&format_window_title(
                        mode,
                        adblocker.is_enabled(),
                        adblocker.blocked_count(),
                    ));
                }
                AppEvent::ToggleAdBlock => {
                    let enabled = adblocker.toggle();
                    let js = format!("window.__YTB_LITE_ADBLOCK__ = {};", enabled);
                    let _ = webview.evaluate_script(&js);
                    window.set_title(&format_window_title(
                        mode,
                        enabled,
                        adblocker.blocked_count(),
                    ));
                }
                AppEvent::Reload => {
                    let _ = webview.evaluate_script("window.location.reload();");
                }
                AppEvent::GoBack => {
                    let _ = webview.evaluate_script("window.history.back();");
                }
                AppEvent::GoForward => {
                    let _ = webview.evaluate_script("window.history.forward();");
                }
                AppEvent::RefreshTitle => {
                    window.set_title(&format_window_title(
                        mode,
                        adblocker.is_enabled(),
                        adblocker.blocked_count(),
                    ));
                }
            },
            _ => {}
        }
    });
}
