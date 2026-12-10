//! Network-level ad and telemetry blocker powered by Brave's `adblock` Rust engine.

use std::cell::Cell;

use adblock::lists::{FilterSet, ParseOptions};
use adblock::request::Request;
use adblock::Engine;

use crate::config::is_google_auth_url;

/// Built-in YouTube ad & tracking filter list compiled directly into the binary
/// so the app works offline with zero external file dependencies.
const EMBEDDED_FILTERS: &str = include_str!("../assets/filters.txt");

/// Single-threaded wrapper around Brave's `adblock::Engine` for WebView2's STA UI thread.
///
/// Designed to be shared via `Rc<AdBlocker>` between the `tao` event loop and
/// WebView2's `WebResourceRequested` COM callback with zero lock contention.
pub struct AdBlocker {
    engine: Engine,
    enabled: Cell<bool>,
    blocked_count: Cell<u64>,
}

impl AdBlocker {
    /// Creates an `AdBlocker` loaded with the built-in YouTube/Brave filter rules.
    ///
    /// Never panics even if a rule line is malformed because `FilterSet::add_filters`
    /// silently skips invalid lines.
    pub fn with_embedded_rules() -> Self {
        Self::from_rules_text(EMBEDDED_FILTERS)
    }

    /// Creates an `AdBlocker` from newline-separated EasyList/Brave filter syntax.
    ///
    /// If `rules_text` is empty or contains only comments, returns a valid engine that blocks nothing
    /// (or caller can fall back to `with_embedded_rules`).
    pub fn from_rules_text(rules_text: &str) -> Self {
        let mut filter_set = FilterSet::new(false);
        filter_set.add_filter_list(rules_text.to_string(), ParseOptions::default());

        let engine = Engine::new_with_filter_set(filter_set);
        Self {
            engine,
            enabled: Cell::new(true),
            blocked_count: Cell::new(0),
        }
    }

    /// Evaluates whether a network request should be blocked.
    ///
    /// - Returns `false` immediately if blocking is disabled or if `url` is a Google Auth endpoint.
    /// - Returns `false` safely on malformed URLs without panicking.
    /// - Increments the blocked counter when a match occurs.
    pub fn should_block(&self, url: &str, source_url: &str, resource_type: &str, method: &str) -> bool {
        if !self.enabled.get() {
            return false;
        }
        if url.is_empty() || is_google_auth_url(url) {
            return false;
        }

        // Default source_url to youtube.com when WebView2 reports an empty document URL
        // during early frame loads so third-party rules still evaluate accurately.
        let effective_source = if source_url.is_empty() {
            "https://m.youtube.com/"
        } else {
            source_url
        };

        let matched = Request::new(url, effective_source, resource_type, method)
            .map(|req| {
                let res = self.engine.check_network_request(&req);
                res.filter.is_some() && res.exception.is_none()
            })
            .unwrap_or(false);

        if matched {
            self.blocked_count.set(self.blocked_count.get().saturating_add(1));
        }
        matched
    }

    /// Toggles ad-blocking on or off and returns the new enabled state.
    pub fn toggle(&self) -> bool {
        let next = !self.enabled.get();
        self.enabled.set(next);
        next
    }

    /// Returns whether ad-blocking is currently active.
    pub fn is_enabled(&self) -> bool {
        self.enabled.get()
    }

    /// Returns the total number of requests blocked during this session.
    pub fn blocked_count(&self) -> u64 {
        self.blocked_count.get()
    }
}
