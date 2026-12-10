//! Windows WebView2 COM hooks for network ad-blocking and low-memory operation.
//!
//! Uses `webview2-com` directly on `wry`'s underlying `ICoreWebView2Controller` to:
//! 1. Intercept all HTTPS requests via `WebResourceRequested` and block ad/tracker URLs
//!    using Brave's `adblock` engine before they leave the machine.
//! 2. Enable `ICoreWebView2_19::SetMemoryUsageTargetLevel(LOW)` to keep WebView2 RAM near ~100 MB.
//! 3. Trim the Rust host process working set on minimize.

#[cfg(target_os = "windows")]
mod win {
    use std::collections::HashSet;
    use std::rc::Rc;

    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST, ICoreWebView2, ICoreWebView2_2,
        ICoreWebView2_19,
    };
    use webview2_com::{WebResourceRequestedEventHandler, take_pwstr};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
    };
    use windows_core::{Interface, PWSTR, w};
    use wry::{WebView, WebViewExtWindows};

    use crate::adblock_engine::AdBlocker;

    /// Maps a WebView2 resource context enum to the corresponding EasyList/Brave resource type string.
    fn map_resource_type(ctx: COREWEBVIEW2_WEB_RESOURCE_CONTEXT) -> &'static str {
        if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT {
            "document"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_STYLESHEET {
            "stylesheet"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_IMAGE {
            "image"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_MEDIA {
            "media"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FONT {
            "font"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT {
            "script"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_XML_HTTP_REQUEST
            || ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_FETCH
        {
            "xmlhttprequest"
        } else if ctx == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_PING {
            "ping"
        } else {
            "other"
        }
    }

    /// Attaches network ad-blocking, hardens WebView2 settings, and activates low-memory mode.
    ///
    /// Returns an `Err` if the underlying `ICoreWebView2` handle cannot be queried or if
    /// registering the `WebResourceRequested` filter fails.
    pub fn install_webview2_hooks(
        webview: &WebView,
        adblocker: Rc<AdBlocker>,
        on_blocked: Rc<dyn Fn()>,
    ) -> Result<(), String> {
        let controller = webview.controller();
        let core: ICoreWebView2 = unsafe {
            controller
                .CoreWebView2()
                .map_err(|e| format!("Failed to acquire ICoreWebView2: {e}"))?
        };

        // Harden settings: hide bottom URL status bar and disable DevTools in release builds.
        if let Ok(settings) = unsafe { core.Settings() } {
            unsafe {
                let _ = settings.SetIsStatusBarEnabled(false);
                #[cfg(not(debug_assertions))]
                let _ = settings.SetAreDevToolsEnabled(false);
            }
        }

        // Start in LOW memory usage target level immediately to keep working set compact.
        set_low_memory_mode(&core, true);

        // Register a filter covering all HTTPS subresources; WebView2 never fires
        // WebResourceRequested unless at least one filter is registered.
        unsafe {
            core.AddWebResourceRequestedFilter(w!("https://*/*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)
                .map_err(|e| format!("AddWebResourceRequestedFilter failed: {e}"))?;
        }

        let handler = WebResourceRequestedEventHandler::create(Box::new(move |wv, args| {
            let (Some(wv), Some(args)) = (wv, args) else {
                return Ok(());
            };

            let request = unsafe { args.Request()? };
            let mut uri_raw = PWSTR::null();
            unsafe { request.Uri(&mut uri_raw)? };
            let uri = take_pwstr(uri_raw);

            let mut method_raw = PWSTR::null();
            let method = if unsafe { request.Method(&mut method_raw) }.is_ok() {
                take_pwstr(method_raw)
            } else {
                "GET".to_string()
            };

            let mut source_raw = PWSTR::null();
            let source = if unsafe { wv.Source(&mut source_raw) }.is_ok() {
                take_pwstr(source_raw)
            } else {
                String::new()
            };

            let mut ctx = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
            let _ = unsafe { args.ResourceContext(&mut ctx) };
            let resource_type = map_resource_type(ctx);

            if adblocker.should_block(&uri, &source, resource_type, &method) {
                // Return an empty 403 response immediately so the blocked request never touches the network.
                if let Ok(core2) = wv.cast::<ICoreWebView2_2>()
                    && let Ok(env) = unsafe { core2.Environment() }
                    && let Ok(resp) = unsafe {
                        env.CreateWebResourceResponse(
                            None,
                            403,
                            w!("Blocked"),
                            w!("Content-Type: text/plain\r\nAccess-Control-Allow-Origin: *"),
                        )
                    }
                {
                    let _ = unsafe { args.SetResponse(&resp) };
                }
                on_blocked();
            }

            Ok(())
        }));

        let mut token = 0i64;
        unsafe {
            core.add_WebResourceRequested(&handler, &mut token)
                .map_err(|e| format!("add_WebResourceRequested failed: {e}"))?;
        }

        Ok(())
    }

    /// Sets WebView2's memory usage target level (`LOW` vs `NORMAL`).
    ///
    /// Gracefully does nothing on older WebView2 Runtimes that do not implement `ICoreWebView2_19`.
    pub fn set_low_memory_mode(core: &ICoreWebView2, low: bool) {
        if let Ok(core19) = core.cast::<ICoreWebView2_19>() {
            let level = if low {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
            } else {
                COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
            };
            unsafe {
                let _ = core19.SetMemoryUsageTargetLevel(level);
            }
        }
    }

    /// Trims working-set pages for the current process and all descendant WebView2 processes
    /// (browser, renderer, utility) rooted at `root_pid`.
    ///
    /// Every Win32 handle opened during enumeration is explicitly closed before returning.
    fn trim_process_tree_working_sets(root_pid: u32) {
        unsafe {
            let _ = EmptyWorkingSet(GetCurrentProcess());
        }

        let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
            return;
        };

        let mut edges: Vec<(u32, u32)> = Vec::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok() {
            loop {
                edges.push((entry.th32ProcessID, entry.th32ParentProcessID));
                if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                    break;
                }
            }
        }
        unsafe {
            let _ = CloseHandle(snapshot);
        }

        // Collect all descendants of root_pid (our Rust process and its WebView2 subtree).
        let mut tree = HashSet::new();
        tree.insert(root_pid);
        let mut changed = true;
        while changed {
            changed = false;
            for &(pid, ppid) in &edges {
                if tree.contains(&ppid) && tree.insert(pid) {
                    changed = true;
                }
            }
        }

        for pid in tree {
            if pid == root_pid {
                continue;
            }
            if let Ok(handle) =
                unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            {
                unsafe {
                    let _ = EmptyWorkingSet(handle);
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    /// Re-applies low-memory mode on the WebView2 instance and trims working sets across
    /// both the Rust host process and its child `msedgewebview2.exe` processes.
    pub fn trim_memory(webview: &WebView) {
        let controller = webview.controller();
        if let Ok(core) = unsafe { controller.CoreWebView2() } {
            set_low_memory_mode(&core, true);
        }
        trim_process_tree_working_sets(std::process::id());
    }
}

#[cfg(target_os = "windows")]
pub use win::{install_webview2_hooks, trim_memory};

#[cfg(not(target_os = "windows"))]
pub fn install_webview2_hooks(
    _webview: &wry::WebView,
    _adblocker: std::rc::Rc<crate::adblock_engine::AdBlocker>,
    _on_blocked: std::rc::Rc<dyn Fn()>,
) -> Result<(), String> {
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn trim_memory(_webview: &wry::WebView) {}
