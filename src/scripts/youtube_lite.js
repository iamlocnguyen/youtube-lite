// YouTube Lite initialization script:
// 1) Prunes YouTube ad JSON fields before the player consumes them (Brave/uBO-style).
// 2) Hides cosmetic ad slots and heavy visual effects (ambient mode) to lower renderer RAM.
// 3) Forwards app keyboard shortcuts to Rust via window.ipc.postMessage.
(() => {
  "use strict";

  // Never run YouTube-specific hooks on Google Auth or non-YouTube pages.
  const host = (window.location && window.location.hostname) || "";
  const isYouTube = host === "youtube.com" || host.endsWith(".youtube.com");

  // Shared flag toggled from Rust via evaluate_script when user presses Ctrl+Shift+A.
  if (typeof window.__YTB_LITE_ADBLOCK__ === "undefined") {
    window.__YTB_LITE_ADBLOCK__ = true;
  }

  // --- 1. Keyboard shortcuts forwarded to Rust host ---
  window.addEventListener(
    "keydown",
    (e) => {
      if (!window.ipc || typeof window.ipc.postMessage !== "function") return;

      if (e.ctrlKey && e.shiftKey && !e.altKey) {
        const key = e.key.toLowerCase();
        if (key === "m") {
          e.preventDefault();
          window.ipc.postMessage("toggle_mode");
          return;
        }
        if (key === "a") {
          e.preventDefault();
          window.ipc.postMessage("toggle_adblock");
          return;
        }
      }

      if (e.key === "F5") {
        e.preventDefault();
        window.ipc.postMessage("reload");
        return;
      }

      if (e.altKey && !e.ctrlKey && !e.shiftKey) {
        if (e.key === "ArrowLeft") {
          e.preventDefault();
          window.ipc.postMessage("back");
        } else if (e.key === "ArrowRight") {
          e.preventDefault();
          window.ipc.postMessage("forward");
        }
      }
    },
    true
  );

  if (!isYouTube) return;

  // --- 2. JSON ad-payload pruning (playerAds, adPlacements, adSlots) ---
  const AD_KEYS = [
    "adPlacements",
    "playerAds",
    "adSlots",
    "adBreakHeartbeatParams",
    "adSafetyReason",
  ];

  const AD_RENDERER_KEYS = new Set([
    "adSlotRenderer",
    "promotedSparklesWebRenderer",
    "promotedSparklesTextSearchRenderer",
    "displayAdRenderer",
    "inFeedAdLayoutRenderer",
    "actionCompanionAdRenderer",
    "statementBannerRenderer",
  ]);

  function pruneAdsInObject(node, depth) {
    // Cap recursion depth to avoid wasting CPU/RAM on deeply nested unrelated trees.
    if (!node || typeof node !== "object" || depth > 14) return node;

    if (Array.isArray(node)) {
      for (let i = node.length - 1; i >= 0; i--) {
        const item = node[i];
        if (item && typeof item === "object") {
          let isAdItem = false;
          for (const key of AD_RENDERER_KEYS) {
            if (key in item) {
              isAdItem = true;
              break;
            }
          }
          if (isAdItem) {
            node.splice(i, 1);
            continue;
          }
          pruneAdsInObject(item, depth + 1);
        }
      }
      return node;
    }

    for (const key of AD_KEYS) {
      if (key in node) {
        delete node[key];
      }
    }

    // Only recurse into containers that commonly hold feed or player items.
    for (const k of Object.keys(node)) {
      const val = node[k];
      if (val && typeof val === "object") {
        pruneAdsInObject(val, depth + 1);
      }
    }
    return node;
  }

  // Hook ytInitialPlayerResponse before YouTube's player script reads it.
  let initialPlayerResp;
  try {
    Object.defineProperty(window, "ytInitialPlayerResponse", {
      configurable: true,
      get() {
        return initialPlayerResp;
      },
      set(val) {
        if (window.__YTB_LITE_ADBLOCK__ && val && typeof val === "object") {
          pruneAdsInObject(val, 0);
        }
        initialPlayerResp = val;
      },
    });
  } catch (_) {
    // Ignore if already non-configurable.
  }

  // Hook window.fetch for YouTube InnerTube API JSON responses.
  const originalFetch = window.fetch;
  if (typeof originalFetch === "function") {
    window.fetch = async function (input, init) {
      const response = await originalFetch.apply(this, arguments);
      if (!window.__YTB_LITE_ADBLOCK__) return response;

      try {
        const url =
          typeof input === "string"
            ? input
            : input && typeof input.url === "string"
              ? input.url
              : "";
        if (
          !url.includes("/youtubei/v1/player") &&
          !url.includes("/youtubei/v1/next") &&
          !url.includes("/youtubei/v1/browse") &&
          !url.includes("/youtubei/v1/search")
        ) {
          return response;
        }

        const contentType = response.headers.get("content-type") || "";
        if (!contentType.includes("application/json")) return response;

        const text = await response.clone().text();
        if (!text) return response;

        const data = JSON.parse(text);
        pruneAdsInObject(data, 0);

        const headers = new Headers(response.headers);
        headers.delete("content-length");
        return new Response(JSON.stringify(data), {
          status: response.status,
          statusText: response.statusText,
          headers,
        });
      } catch (_) {
        // On any parse or stream error, return the original response untouched.
        return response;
      }
    };
  }

  // --- 3. Cosmetic ad hiding + RAM-saving CSS (disables heavy ambient canvas) ---
  function injectStyles() {
    if (document.getElementById("ytb-lite-style")) return;
    const style = document.createElement("style");
    style.id = "ytb-lite-style";
    style.textContent = `
      /* Hide ad containers on both m.youtube.com and www.youtube.com */
      ytd-ad-slot-renderer,
      ytd-in-feed-ad-layout-renderer,
      ytd-banner-promo-renderer,
      ytd-statement-banner-renderer,
      ytd-promoted-sparkles-web-renderer,
      ytm-promoted-sparkles-web-renderer,
      ytm-companion-ad-renderer,
      ad-slot-renderer,
      #player-ads,
      #masthead-ad,
      .ytp-ad-module,
      .ytp-ad-overlay-container,
      .ytp-ad-text-overlay {
        display: none !important;
      }
      /* Disable ambient mode GPU canvas to lower memory & GPU usage */
      #cinematics,
      .ytp-cinematics-container,
      ytd-watch-flexy #cinematics-container {
        display: none !important;
      }
    `;
    (document.head || document.documentElement).appendChild(style);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", injectStyles, { once: true });
  } else {
    injectStyles();
  }

  // --- 4. Lightweight fallback skipper if an inline ad segment still triggers ---
  setInterval(() => {
    if (!window.__YTB_LITE_ADBLOCK__) return;
    const player = document.querySelector(".html5-video-player.ad-showing");
    if (!player) return;

    const skipBtn = document.querySelector(
      ".ytp-skip-ad-button, .ytp-ad-skip-button, .ytp-ad-skip-button-modern"
    );
    if (skipBtn) {
      skipBtn.click();
      return;
    }

    const video = player.querySelector("video");
    if (video && Number.isFinite(video.duration) && video.duration > 0) {
      video.muted = true;
      video.currentTime = video.duration;
    }
  }, 500);
})();
