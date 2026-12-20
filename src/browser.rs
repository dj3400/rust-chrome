//! The Google Chrome Rust browser window: a frameless tao window whose top strip
//! is a WebView2 surface rendering the Chrome-style UI (`ui/`, served over
//! the `app://` custom protocol), with one WebView2 page surface per tab
//! below it. Internal pages (New Tab, History, Bookmarks, Extensions,
//! Downloads, Settings) are rendered by the UI surface itself, like
//! `chrome://` pages, while page webviews are hidden.
//!
//! State flow: Rust owns tabs/downloads/profile-sync and pushes full
//! snapshots to the UI (`window.__chrome.onState(...)`); the UI sends
//! JSON commands back over IPC. A background thread re-reads the Chrome
//! profile (see `profile_sync`) whenever its files change and pushes a
//! fresh snapshot, which is how bookmarks/history/extensions stay in sync
//! with real Chrome while it is running.

#[cfg(not(windows))]
pub fn run(_initial_urls: Vec<String>) -> Result<(), String> {
    Err("the Google Chrome Rust UI currently requires Windows (WebView2)".to_string())
}

#[cfg(windows)]
pub fn run(initial_urls: Vec<String>) -> Result<(), String> {
    imp::run(initial_urls)
}

#[cfg(windows)]
mod imp {
    use super::super::profile_sync::{
        self, LocalState, SyncSnapshot,
    };
    use std::borrow::Cow;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use serde::Serialize;
    use serde_json::{json, Value};
    use tao::dpi::{LogicalPosition, LogicalSize};
    use tao::event::{Event, MouseScrollDelta, StartCause, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
    use tao::window::{
        CursorIcon, Fullscreen, ResizeDirection, Window, WindowBuilder,
    };
    use webview2_com::ContainsFullScreenElementChangedEventHandler;
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    use webview2_com::BytesReceivedChangedEventHandler;
    use webview2_com::ClearBrowsingDataCompletedHandler;
    use webview2_com::DownloadStartingEventHandler;
    use webview2_com::StateChangedEventHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2DownloadOperation, ICoreWebView2Profile2, ICoreWebView2_13,
        ICoreWebView2_4,
        COREWEBVIEW2_DOWNLOAD_STATE,
        COREWEBVIEW2_BROWSING_DATA_KINDS,
        COREWEBVIEW2_BROWSING_DATA_KINDS_COOKIES, COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE,
    };
    use windows_core::Interface as _;
    use wry::http::{header::CONTENT_TYPE, Request, Response};
    use wry::{
        NewWindowFeatures, NewWindowResponse, PageLoadEvent, Rect, WebView,
        WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows,
    };

    const INDEX_HTML: &str = include_str!("../ui/index.html");
    const STYLES_CSS: &str = include_str!("../ui/styles.css");
    const APP_JS: &str = include_str!("../ui/app.js");

    /// Prime this webview's audio service (host-evaluated on page
    /// load Finished — the post-load conditions where muted
    /// autoplay reliably starts): a silent looping clip starts
    /// muted (autoplay-safe), then switches to volume=0 real
    /// output on 'playing'. That forces Chromium to spawn its
    /// audio-service process + WASAPI session for this webview
    /// immediately, so per-app capture tools (Discord application
    /// share, which snapshots the shared window's process tree /
    /// audio sessions when sharing starts) see this webview's
    /// audio path from the first second — otherwise the audio
    /// service only appears on first media playback and a share
    /// started earlier comes up mute on the far end even though
    /// local playback is fine. Verified by measurement: muted-
    /// forever playback never creates a session (null sink);
    /// muted->volume=0 creates one within ~2s; a play() issued
    /// at DOMContentLoaded from document-start is rejected
    /// (element stays paused), hence host-evaluating this after
    /// load instead. Perfectly silent either way.
    const AUDIO_PRIME_SCRIPT: &str = r#"
      (() => {
        try {
          if (window.__rcAudioPrimed || window.top !== window) return;
          window.__rcAudioPrimed = true;
          const sr = 8000, n = 800;
          const buf = new ArrayBuffer(44 + n * 2);
          const dv = new DataView(buf);
          const wstr = (o, s) => { for (let i = 0; i < s.length; i++) dv.setUint8(o + i, s.charCodeAt(i)); };
          wstr(0, 'RIFF'); dv.setUint32(4, 36 + n * 2, true); wstr(8, 'WAVE');
          wstr(12, 'fmt '); dv.setUint32(16, 16, true); dv.setUint16(20, 1, true);
          dv.setUint16(22, 1, true); dv.setUint32(24, sr, true);
          dv.setUint32(28, sr * 2, true); dv.setUint16(32, 2, true); dv.setUint16(34, 16, true);
          wstr(36, 'data'); dv.setUint32(40, n * 2, true);
          const a = document.createElement('audio');
          a.muted = true; a.loop = true;
          a.style.display = 'none';
          a.src = URL.createObjectURL(new Blob([buf], { type: 'audio/wav' }));
          a.addEventListener('playing', () => { a.muted = false; a.volume = 0; }, { once: true });
          a.addEventListener('canplay', () => { if (a.paused) a.play().catch(() => {}); });
          document.body.appendChild(a);
          a.play().catch(() => {});
        } catch (e) {}
      })();
    "#;

    /// Merge Chromium switch tokens with any user-supplied
    /// WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS, guaranteeing the audio
    /// service runs IN the browser process (--disable-features=
    /// AudioServiceOutOfProcess). Windows process-loopback capture
    /// (how Discord's application-audio sharing hears us) only
    /// reaches the target process and its DIRECT children: with the
    /// out-of-process audio service at depth 2 from our window pid,
    /// capture from the window pid returns pure silence while media
    /// plays fine locally. In-process audio puts the session at
    /// depth 1 (the browser child) — the same depth real Chrome has
    /// — and window-pid capture then receives the full signal.
    /// Verified by measurement with a process-loopback probe.
    /// Screen-sharing stability: Chromium treats a covered or unfocused
    /// window as occluded/backgrounded, which pauses compositor updates
    /// and turns video black in Discord's window capture. Disable native
    /// Windows occlusion calculation and backgrounding so the shared
    /// window keeps painting while another window (Discord) is in front.
    const ALWAYS_DISABLED_FEATURES: &[&str] = &[
        "AudioServiceOutOfProcess",
        "CalculateNativeWinOcclusion",
    ];
    const ALWAYS_BROWSER_SWITCHES: &[&str] = &[
        "--disable-backgrounding-occluded-windows",
        "--disable-renderer-backgrounding",
        "--disable-background-timer-throttling",
    ];
    /// Duplicate --disable-features switches are unioned into one
    /// token because Chromium keeps only the last occurrence.
    fn split_browser_args(s: &str) -> Vec<String> {
        // Chromium parses AdditionalBrowserArguments as a command line:
        // quoted values keep their spaces (e.g.
        // --auto-select-desktop-capture-source="Entire screen").
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut in_quotes = false;
        let mut has_token = false;
        for ch in s.chars() {
            match ch {
                '"' => {
                    in_quotes = !in_quotes;
                    has_token = true;
                }
                c if c.is_whitespace() && !in_quotes => {
                    if has_token {
                        out.push(std::mem::take(&mut cur));
                        has_token = false;
                    }
                }
                c => {
                    cur.push(c);
                    has_token = true;
                }
            }
        }
        if has_token {
            out.push(cur);
        }
        out
    }

    fn merge_browser_args(extra: &[String]) -> String {
        let user = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").ok();
        merge_browser_args_from(user.as_deref(), extra)
    }

    fn merge_browser_args_from(user: Option<&str>, extra: &[String]) -> String {
        let mut tokens: Vec<String> = Vec::new();
        if let Some(v) = user {
            tokens.extend(split_browser_args(v));
        }
        for t in extra {
            if !tokens.iter().any(|x| x == t) {
                tokens.push(t.clone());
            }
        }
        for required in ALWAYS_BROWSER_SWITCHES {
            if !tokens.iter().any(|x| x == required) {
                tokens.push((*required).to_string());
            }
        }
        let mut disabled: Vec<String> = Vec::new();
        tokens.retain(|t| {
            if let Some(v) = t.strip_prefix("--disable-features=") {
                for f in v.split(',') {
                    let f = f.trim();
                    if !f.is_empty() && !disabled.iter().any(|x| x == f) {
                        disabled.push(f.to_string());
                    }
                }
                false
            } else {
                true
            }
        });
        for required in ALWAYS_DISABLED_FEATURES {
            if !disabled.iter().any(|x| x == required) {
                disabled.push((*required).to_string());
            }
        }
        tokens.push(format!("--disable-features={}", disabled.join(",")));
        tokens
            .iter()
            .map(|t| {
                if t.contains(' ') {
                    format!("\"{t}\"")
                } else {
                    t.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Injected into every web page: forward browser shortcuts that fire
    /// while a page (not the UI surface) has focus.
    const PAGE_KEY_SCRIPT: &str = r#"
      (() => {
      if (window.__rcKeysInstalled) return;
      window.__rcKeysInstalled = true;
      // wry's own window.ipc bridge is registered via
      // AddScriptToExecuteOnDocumentCreated at webview creation;
      // for a webview born with with_url(url) that registration
      // can miss the FIRST document (restored/opened tabs then
      // have no page shortcuts/IPC until an in-page navigation).
      // Recreate wry's bridge identically when it is missing;
      // the host WebMessageReceived handler is registered at
      // creation, so posts flow either way. wry freezes this object,
      // so it cannot be wrapped in JS: the vendored wry patch accepts
      // non-http page URLs (file://, data:, blob:) without panicking.
      // Audio-service priming lives in AUDIO_PRIME_SCRIPT
      // (evaluated by the host on load Finished): this
      // document-start script can't reliably start playback.
      window.__rcSavePage = () => {
        try {
          window.ipc.postMessage(JSON.stringify({ cmd: 'save-page-html', html: '<!DOCTYPE html>\n' + document.documentElement.outerHTML }));
        } catch (e) {}
      };
      document.addEventListener('keydown', (e) => {
        if (e.key === 'F11') {
          // Chrome: F11 toggles browser (tab) fullscreen via the
          // host. (The old element requestFullscreen here silently
          // failed without user activation, so page F11 did nothing.)
          e.preventDefault();
          window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'toggle-fullscreen' }));
          return;
        }
        if (e.key === 'F5') {
          e.preventDefault();
          window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: e.shiftKey ? 'hard-reload' : 'reload' }));
          return;
        }
        if (e.key === 'F6') {
          e.preventDefault();
          window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'focus-omnibox' }));
          return;
        }
        if (e.key === 'F12') {
          e.preventDefault();
          window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'devtools' }));
          return;
        }
        if (e.key === 'Escape' && !document.getElementById('rc-ctx-menu')) {
          // Chrome: Esc stops the page load (unless our own
          // context menu is open, where Esc just closes it).
          window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'stop' }));
        }
        if (e.ctrlKey && e.shiftKey && e.key === 'Delete') {
          e.preventDefault();
          window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'clear-data' }));
        }
        if (e.altKey && !e.ctrlKey && !e.metaKey) {
          if (e.key === 'ArrowLeft') { e.preventDefault(); window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'back' })); }
          else if (e.key === 'ArrowRight') { e.preventDefault(); window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'forward' })); }
          else if (e.key.toLowerCase() === 'd') { e.preventDefault(); window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'focus-omnibox' })); }
          else if (e.key.toLowerCase() === 'f') { e.preventDefault(); window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'open-menu' })); }
          else if (e.key === 'Home') { e.preventDefault(); window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: 'home' })); }
          return;
        }
        if (!(e.ctrlKey || e.metaKey)) return;
        const k = e.key.toLowerCase();
        const map = {
          t: 'new-tab', w: 'close-tab', l: 'focus-omnibox', f: 'find',
          d: 'bookmark', r: 'reload', p: 'print', h: 'history', j: 'downloads', s: 'save-page',
          u: 'view-source', e: 'focus-omnibox', k: 'focus-omnibox', g: 'find-next', m: 'mute-tab',
        };
        let action = map[k];
        if (e.ctrlKey && e.shiftKey && k === 't') action = 'reopen-closed';
        if (e.ctrlKey && e.shiftKey && k === 'n') action = 'new-incognito';
        if (e.ctrlKey && e.shiftKey && k === 'g') action = 'find-prev';
        if (e.ctrlKey && e.shiftKey && k === 'w') action = 'close-window';
        if (e.ctrlKey && e.shiftKey && k === 'q') action = 'quit';
        if (e.ctrlKey && e.shiftKey && (k === 'i' || k === 'j' || k === 'c')) action = 'devtools';
        if (e.ctrlKey && e.shiftKey && k === 'b') action = 'toggle-bookmark-bar';
        if (e.ctrlKey && e.shiftKey && k === 'a') action = 'tab-search';
        if (e.ctrlKey && e.shiftKey && k === 'r') action = 'hard-reload';
        if (e.shiftKey && k === 'o') action = 'bookmarks';
        if (e.key === 'PageDown') action = 'next-tab';
        if (e.key === 'PageUp') action = 'prev-tab';
        if ((k === '=' || k === '+')) action = 'zoom-in';
        if (k === '-') action = 'zoom-out';
        if (k === '0') action = 'zoom-reset';
        if (e.key === 'Tab') action = e.shiftKey ? 'prev-tab' : 'next-tab';
        if (/^[1-9]$/.test(k)) action = 'switch-tab-' + k;
        if (action) {
          e.preventDefault();
          window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action }));
        }
      }, true);
      // Chrome link behaviour: Ctrl/Cmd+click and middle-click open in
      // a background tab instead of navigating this tab.
      const linkHref = (t) => {
        const a = t && t.closest ? t.closest('a[href]') : null;
        return a && a.href && !a.href.startsWith('javascript:') ? a.href : null;
      };
      // Chrome: hovering a link shows its target in the status bar
      // (bottom-left). Render it inside this page's document (closed
      // shadow root, fixed overlay) instead of forwarding to the
      // strip-height UI surface, where it painted over the toolbar /
      // bookmark bar instead of the window bottom.
      let __rcHoverUrl = '';
      let __rcStatusHost = null;
      let __rcStatusEl = null;
      const __rcShowStatus = (url) => {
        if (!url) {
          if (__rcStatusHost) __rcStatusHost.style.setProperty('display', 'none', 'important');
          return;
        }
        if (!__rcStatusHost) {
          try {
            const root = document.documentElement || document.body;
            if (!root) return;
            __rcStatusHost = document.createElement('div');
            __rcStatusHost.style.cssText = 'all:initial;position:fixed;left:0;top:0;width:100vw;height:100vh;pointer-events:none;z-index:2147483645;display:block;';
            const sh = __rcStatusHost.attachShadow({ mode: 'closed' });
            const dark = !window.matchMedia || window.matchMedia('(prefers-color-scheme: dark)').matches;
            __rcStatusEl = document.createElement('div');
            __rcStatusEl.style.cssText = 'position:fixed;left:0;bottom:0;max-width:70vw;padding:3px 10px;border-radius:0 8px 0 0;font:12px/1.45 system-ui,"Segoe UI",Roboto,Arial,sans-serif;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;pointer-events:none;user-select:none;box-shadow:0 2px 10px rgba(0,0,0,0.35);background:' + (dark ? '#202124' : '#f1f3f4') + ';color:' + (dark ? '#e8eaed' : '#202124') + ';';
            sh.appendChild(__rcStatusEl);
            root.appendChild(__rcStatusHost);
          } catch (err) { __rcStatusHost = null; __rcStatusEl = null; return; }
        }
        if (!__rcStatusEl) return;
        if (!__rcStatusHost.isConnected) {
          (document.documentElement || document.body).appendChild(__rcStatusHost);
        }
        if (__rcStatusEl.textContent !== url) __rcStatusEl.textContent = url;
        __rcStatusHost.style.setProperty('display', 'block', 'important');
      };
      const __rcClearStatus = () => {
        if (__rcHoverUrl) {
          __rcHoverUrl = '';
          __rcShowStatus('');
        }
      };
      document.addEventListener('mouseover', (e) => {
        const a = e.target && e.target.closest ? e.target.closest('a[href], area[href]') : null;
        const url = a ? a.href : '';
        if (url !== __rcHoverUrl) {
          __rcHoverUrl = url;
          __rcShowStatus(url);
        }
      }, true);
      document.addEventListener('mouseleave', __rcClearStatus, true);
      window.addEventListener('blur', __rcClearStatus);
      document.addEventListener('contextmenu', (e) => {
        // Replace WebView2's default menu (unreliable here: it could
        // swallow the right-click / activate its first item) with our
        // own Chrome-style menu rendered in this page (the page surface
        // is always topmost in its own compositor, unlike the UI layer
        // which renders under page webviews in DComp order).
        e.preventDefault();
        try { __rcShowStatus(''); } catch (err) {}
        const vidEl = e.target && e.target.closest ? e.target.closest('video') : null;
        window.__rcCtxVideo = vidEl || null;
        const videoSrc = vidEl ? String(vidEl.currentSrc || vidEl.src || '') : '';
        const videoControls = vidEl ? !!vidEl.controls : false;
        let image = '';
        const imgEl = e.target && e.target.closest ? e.target.closest('img') : null;
        if (imgEl && imgEl.src) image = String(imgEl.src);
        if (!image) {
          // Thumbnail overlays / inline-preview <video> sit on top of
          // the <img>: fall back to the linked image inside the anchor.
          const a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
          const tim = a ? a.querySelector('img') : null;
          if (tim && tim.src) image = String(tim.src);
        }
        if (!image) {
          const vid = e.target && e.target.closest ? e.target.closest('video') : null;
          if (vid) {
            // Inline-preview <video> covering a thumbnail: look for
            // the thumbnail <img> nearby in the ancestor chain.
            let n = vid.parentElement;
            for (let i = 0; i < 5 && n && !image; i++) {
              const im = n.querySelector ? n.querySelector('img[src]') : null;
              if (im && im.src) image = String(im.src);
              n = n.parentElement;
            }
            if (!image && vid.poster) image = String(vid.poster);
          }
        }
        let sel = '';
        try { sel = window.getSelection ? String(window.getSelection()) : ''; } catch (err) {}
        window.ipc.postMessage(JSON.stringify({ cmd: 'context-menu', x: e.clientX, y: e.clientY, href: linkHref(e.target) || '', image, text: sel.slice(0, 4000), video: !!vidEl, videoSrc, videoControls }));
      }, true);
      window.__rustChromePageMenu = (x, y, items) => {
        const MENU_ID = 'rc-ctx-menu';
        // Retire any previous menu through its close() so its
        // capture listeners are unregistered. prev.remove() alone
        // LEAKED them: the zombie onDown then armed the
        // click-swallow on unrelated later clicks (phantom clicks
        // eating menu-item and page activations).
        try { if (window.__rcPageMenuClose) window.__rcPageMenuClose(); } catch (e) {}
        try {
          if (window.__rcArmedSwallow) {
            document.removeEventListener('click', window.__rcArmedSwallow, true);
            window.__rcArmedSwallow = null;
          }
        } catch (e) {}
        const menu = document.createElement('div');
        menu.id = MENU_ID;
        menu.style.cssText = 'position:fixed;z-index:2147483647;background:#2b2b2e;color:#e8eaed;border:1px solid rgba(255,255,255,0.14);border-radius:8px;box-shadow:0 8px 24px rgba(0,0,0,0.5);padding:6px 0;font:13px/1.4 system-ui,Segoe UI,sans-serif;min-width:230px;user-select:none;';
        const swallowClick = (e) => {
          // The click that dismissed the menu must never also activate
          // whatever sits under the cursor (link/navigation/tab).
          e.preventDefault();
          e.stopPropagation();
          e.stopImmediatePropagation();
          document.removeEventListener('click', swallowClick, true);
          window.__rcArmedSwallow = null;
        };
        const close = () => {
          menu.remove();
          document.removeEventListener('mousedown', onDown, true);
          document.removeEventListener('keydown', onKey, true);
          document.removeEventListener('click', swallowClick, true);
        };
        const onDown = (e) => {
          if (menu.contains(e.target)) return;
          const leftClick = e.button === 0;
          close();
          window.ipc.postMessage(JSON.stringify({ cmd: 'context-menu-dismiss', swallow: leftClick }));
          if (leftClick) { window.__rcArmedSwallow = swallowClick; document.addEventListener('click', swallowClick, true); }
        };
        const onKey = (e) => {
          if (e.key !== 'Escape') return;
          close();
          window.ipc.postMessage(JSON.stringify({ cmd: 'context-menu-dismiss', swallow: false }));
        };
        for (const it of items) {
          if (it.sep) {
            const s = document.createElement('div');
            s.style.cssText = 'height:1px;background:rgba(255,255,255,0.12);margin:6px 0;';
            menu.appendChild(s);
            continue;
          }
          const row = document.createElement('div');
          row.textContent = it.label;
          if (it.disabled) {
            row.style.cssText = 'padding:6px 18px;color:#7d838a;';
          } else {
            row.style.cssText = 'padding:6px 18px;cursor:pointer;display:flex;justify-content:space-between;gap:20px;';
            row.addEventListener('mouseenter', () => { row.style.background = '#3c4043'; });
            row.addEventListener('mouseleave', () => { row.style.background = ''; });
            row.addEventListener('click', (e) => {
              if (e.button !== 0) return; // right-click must never activate a menu item
              e.stopPropagation();
              close();
              if (it.action === 'pip' || it.action === 'video-controls') {
                const v = window.__rcCtxVideo;
                let state = 'none';
                try {
                  if (it.action === 'video-controls') {
                    if (v) { v.controls = !v.controls; state = 'controls=' + v.controls; }
                  } else if (document.pictureInPictureElement) {
                    document.exitPictureInPicture();
                    state = 'exit';
                  } else if (v) {
                    const pr = v.requestPictureInPicture();
                    if (pr && pr.catch) pr.catch(() => {});
                    state = 'request';
                  }
                } catch (err) { state = 'err:' + err; }
                window.ipc.postMessage(JSON.stringify({ cmd: 'fs-debug', msg: 'video-menu ' + it.action + ' ' + state }));
                return;
              }
              window.ipc.postMessage(JSON.stringify({ cmd: 'context-menu-item', action: it.action, arg: it.arg === undefined ? null : it.arg }));
            });
          }
          if (it.shortcut && !it.disabled) {
            const sp = document.createElement('span');
            sp.textContent = it.shortcut;
            sp.style.color = '#9aa0a6';
            row.appendChild(sp);
          }
          menu.appendChild(row);
        }
        window.__rcPageMenuClose = close;
        document.documentElement.appendChild(menu);
        const mw = menu.offsetWidth, mh = menu.offsetHeight;
        menu.style.left = Math.max(4, Math.min(x, window.innerWidth - mw - 4)) + 'px';
        menu.style.top = Math.max(4, Math.min(y, window.innerHeight - mh - 4)) + 'px';
        document.addEventListener('mousedown', onDown, true);
        document.addEventListener('keydown', onKey, true);
      };
      document.addEventListener('click', (e) => {
        // Middle-click activation keys off mouseup (handled below);
        // belt-and-suspenders: never let a button-1 click default.
        if (e.button === 1 && linkHref(e.target)) e.preventDefault();
        if (!e.ctrlKey && !e.metaKey) return;
        const href = linkHref(e.target);
        if (href) {
          e.preventDefault();
          window.ipc.postMessage(JSON.stringify({ cmd: 'open-tab-bg', url: href }));
        }
      }, true);
      document.addEventListener('mousedown', (e) => {
        if (e.button !== 1) return;
        const href = linkHref(e.target);
        if (href) {
          e.preventDefault();
          e.stopPropagation();
          window.ipc.postMessage(JSON.stringify({ cmd: 'open-tab-bg', url: href }));
        }
      }, true);
      // Chromium activates middle-clicks on mouseup, so preventing
      // mousedown alone was not enough: the mouseup default opened a
      // SECOND (foreground) tab via NewWindowRequested. Prevent the
      // mouseup default too (capture phase, no stopPropagation so
      // page mouseup handlers still run).
      document.addEventListener('mouseup', (e) => {
        if (e.button !== 1) return;
        if (linkHref(e.target)) e.preventDefault();
      }, true);
      // The native middle-click new-tab activation rides the
      // auxclick event (no click fires for button 1) — cancel it
      // here or WebView2 opens a second, foreground tab.
      document.addEventListener('auxclick', (e) => {
        if (e.button !== 1) return;
        if (linkHref(e.target)) e.preventDefault();
      }, true);
      // Chrome: mouse side buttons (X1=3 back, X2=4 forward).
      // Bubble phase (not capture) so page handlers get first claim;
      // if one already preventDefaulted, respect it.
      document.addEventListener('mousedown', (e) => {
        if (e.defaultPrevented) return;
        if (e.button === 3 || e.button === 4) {
          e.preventDefault();
          window.ipc.postMessage(JSON.stringify({ cmd: 'shortcut', action: e.button === 3 ? 'back' : 'forward' }));
        }
      });
      // Track last cursor position in page coords so the host can
      // forward wheel events to the scroll container under the cursor.
      window.__rustChromeMouse = { x: innerWidth / 2, y: innerHeight / 2 };
      document.addEventListener('mousemove', (e) => {
        window.__rustChromeMouse = { x: e.clientX, y: e.clientY };
      }, true);
      // Fullscreen state changes (YouTube etc.): tell the host so it can
      // go true borderless fullscreen with the Chrome UI hidden. (The
      // WebView2 ContainsFullScreenElementChanged host event does not
      // fire reliably for child webviews, so the page event is the
      // trigger; the protocol guard above keeps it crash-safe.)
      document.addEventListener('fullscreenchange', () => {
        window.ipc.postMessage(JSON.stringify({ cmd: 'fullscreen', active: !!document.fullscreenElement }));
      });
      // Chrome shows a "site - To exit full screen, press Esc"
      // bubble at the top of the screen while a page is in HTML5
      // fullscreen (Chromium's exclusive-access hint). WebView2
      // has no browser UI to draw it, so render the same hint
      // inside the fullscreen element; it auto-hides after 4s and
      // disappears as soon as fullscreen ends.
      (() => {
        let toast = null;
        let timer = 0;
        const hide = () => {
          clearTimeout(timer);
          timer = 0;
          if (toast) {
            try { toast.remove(); } catch (e) {}
            toast = null;
          }
        };
        const show = () => {
          let isTop = false;
          try { isTop = window.top === window; } catch (e) {}
          if (!isTop) return;
          const fsEl = document.fullscreenElement;
          if (!fsEl) { hide(); return; }
          hide();
          toast = document.createElement('div');
          toast.id = 'rc-fs-toast';
          toast.style.cssText = 'position:fixed;top:10px;left:50%;transform:translateX(-50%);z-index:2147483647;display:block;background:rgba(32,33,36,0.92);color:#e8eaed;font:12.5px/1.4 system-ui,"Segoe UI",Roboto,sans-serif;padding:5px 12px;border-radius:4px;box-shadow:0 1px 4px rgba(0,0,0,0.4);white-space:nowrap;pointer-events:none;user-select:none;';
          const label = document.createElement('span');
          const host = location.hostname || String(location.protocol || '').replace(/:$/, '');
          label.textContent = (host || 'This page') + ' - To exit full screen, press ';
          toast.appendChild(label);
          const key = document.createElement('span');
          key.textContent = 'Esc';
          key.style.cssText = 'display:inline-block;padding:0 5px;border:1px solid #9aa0a6;border-radius:3px;font-size:11px;line-height:16px;vertical-align:middle;';
          toast.appendChild(key);
          try { fsEl.appendChild(toast); } catch (e) { document.documentElement.appendChild(toast); }
          timer = setTimeout(hide, 4000);
        };
        document.addEventListener('fullscreenchange', show);
      })();
      // Fullscreen diagnostics (host log only): report requests,
      // changes, and rejections so failures (e.g. Netflix) are
      // diagnosable from CHROME_RUST_LOG.
      document.addEventListener('fullscreenerror', () => {
        window.ipc.postMessage(JSON.stringify({ cmd: 'fs-debug', msg: 'fullscreenerror enabled=' + document.fullscreenEnabled + ' el=' + !!document.fullscreenElement }));
      });
      document.addEventListener('fullscreenchange', () => {
        const el = document.fullscreenElement;
        window.ipc.postMessage(JSON.stringify({ cmd: 'fs-debug', msg: 'change active=' + !!el + (el ? ' tag=' + el.tagName + ' cls=' + String(el.className).slice(0, 80) : '') }));
      });
      (() => {
        const origRF = Element.prototype.requestFullscreen;
        if (origRF) {
          Element.prototype.requestFullscreen = function (...a) {
            window.ipc.postMessage(JSON.stringify({ cmd: 'fs-debug', msg: 'requestFullscreen tag=' + this.tagName + ' cls=' + String(this.className).slice(0, 80) }));
            const p = origRF.apply(this, a);
            if (p && p.catch) p.catch((e) => {
              window.ipc.postMessage(JSON.stringify({ cmd: 'fs-debug', msg: 'requestFullscreen rejected: ' + (e && e.name) + ': ' + (e && e.message) }));
            });
            return p;
          };
        }
      })();
      // Same-document history tracking: SPA navigations (YouTube, X)
      // use history.pushState and never fire host navigation events, so
      // without this the host's back/forward stack stays empty and the
      // buttons do nothing. Report push/replace/pop so the host stack
      // mirrors the browser's.
      (() => {
        // Report the TOP document's URL (this script also runs in
        // about:blank realms — the initial document and YouTube's
        // hidden about:blank iframe — whose location is useless).
        const notify = (kind) => {
          try {
            let u = location.href;
            try { if (u === 'about:blank' && window.top) u = window.top.location.href; } catch (e) {}
            if (!u || u === 'about:blank') return;
            const ipc = (window.top && window.top.ipc) || window.ipc;
            if (ipc && ipc.postMessage) ipc.postMessage(JSON.stringify({ cmd: 'url-change', kind, url: u }));
          } catch (e) {}
        };
        // YouTube's router captures history.pushState at boot — in
        // WebView2 that captured wrapper can belong to an about:blank
        // realm (initial document / hidden iframe), where ANY native
        // pushState of an absolute URL throws SecurityError. That
        // silently broke every SPA left-click (History, sidebar,
        // thumbnails) while right-click "open in new tab" worked.
        // Fix: when called from an about:blank realm, forward the
        // call to the top document's history (same-origin required;
        // failures fall through to this realm's history). Normal
        // realms use their own history via the prototype native —
        // never a bind() captured at init time.
        if (window.__rcHistoryWrapped) return;
        window.__rcHistoryWrapped = true;
        const nativePush = History.prototype.pushState;
        const nativeReplace = History.prototype.replaceState;
        const callNative = (native, a) => {
          let receiver = history;
          try {
            if (document.URL === 'about:blank' && window.top && window.top.history) receiver = window.top.history;
          } catch (e) {}
          return native.apply(receiver, a);
        };
        history.pushState = (...a) => { const r = callNative(nativePush, a); notify('push'); return r; };
        history.replaceState = (...a) => { const r = callNative(nativeReplace, a); notify('replace'); return r; };
        addEventListener('popstate', () => notify('pop'));
      })();
      // Audible-media indicator (Chrome's speaker icon): report
      // audible + muted state on change, polled once a second.
      // Starts from null so the first check always posts (a fresh
      // document must clear any stale host-side muted flag).
      (() => {
        let lastA = null, lastM = null;
        const check = () => {
          let audible = false, muted = false;
          try {
            const els = document.querySelectorAll('video, audio');
            for (const el of els) {
              if (!el.paused && el.readyState > 2) {
                if (!el.muted && el.volume > 0) audible = true;
                if (el.muted || el.volume === 0) muted = true;
              }
            }
          } catch (e) {}
          if (audible !== lastA || muted !== lastM) {
            lastA = audible; lastM = muted;
            try { window.ipc.postMessage(JSON.stringify({ cmd: 'tab-audio', audible, muted })); } catch (e) {}
          }
        };
        setInterval(check, 1000);
        document.addEventListener('visibilitychange', check);
      })();
      // YouTube empty first-visit home: a cookieless visitor gets a
      // feed-nudge empty state instead of videos (real Chrome does
      // the same; signed-in profiles never see it). Real Chrome
      // carries the user's sign-in over; RustChrome cannot import
      // it (app-bound cookie encryption), so offer a one-click
      // sign-in right in the tab. Page script only observes and
      // posts IPC; the host marks dismissal persistently.
      (() => {
        try {
          if (!/(^|\.)youtube\.com$/.test(location.hostname)) return;
          if (window.self !== window.top) return;
          if (window.__rcYtNudgeWatch) return;
          window.__rcYtNudgeWatch = true;
          const show = () => {
            try {
              if (window.__rcYtDismissed) return;
              if (document.getElementById('rc-yt-banner')) return;
              try { if (sessionStorage.getItem('__rcYtBanner')) return; } catch (e) {}
              const bar = document.createElement('div');
              bar.id = 'rc-yt-banner';
              bar.setAttribute('style', 'position:relative;z-index:99999;display:flex;align-items:center;gap:12px;padding:10px 16px;background:#202124;color:#e8eaed;font:13px Roboto,Arial,sans-serif;border-bottom:1px solid #3c4043');
              const txt = document.createElement('div');
              txt.setAttribute('style', 'flex:1;line-height:1.45');
              txt.textContent = 'YouTube is showing its empty first-visit home. Sign in to Google once in Google Chrome Rust and your home feed will load here. (Real Chrome carries your sign-in over automatically; Google Chrome Rust cannot import it.)';
              const b1 = document.createElement('button');
              b1.textContent = 'Sign in';
              b1.setAttribute('style', 'background:#1a73e8;color:#fff;border:0;border-radius:4px;padding:7px 16px;font:500 13px Roboto,Arial,sans-serif;cursor:pointer');
              const b2 = document.createElement('button');
              b2.textContent = 'Dismiss';
              b2.setAttribute('style', 'background:transparent;color:#e8eaed;border:1px solid #5f6368;border-radius:4px;padding:7px 14px;font:13px Roboto,Arial,sans-serif;cursor:pointer');
              b1.onclick = () => { try { sessionStorage.setItem('__rcYtBanner', '1'); } catch (e) {} bar.remove(); try { window.ipc.postMessage(JSON.stringify({ cmd: 'yt-signin' })); } catch (e) {} };
              b2.onclick = () => { try { sessionStorage.setItem('__rcYtBanner', '1'); } catch (e) {} bar.remove(); try { window.ipc.postMessage(JSON.stringify({ cmd: 'yt-nudge-dismiss' })); } catch (e) {} };
              bar.appendChild(txt); bar.appendChild(b1); bar.appendChild(b2);
              const r = document.body || document.documentElement;
              if (r.firstChild) r.insertBefore(bar, r.firstChild); else r.appendChild(bar);
            } catch (e) {}
          };
          const check = () => {
            try {
              if (location.pathname !== '/') return;
              if (document.querySelector('ytd-rich-item-renderer')) return;
              if (document.querySelector('#avatar-btn')) return;
              if (!document.querySelector('ytd-feed-nudge-renderer')) return;
              show();
            } catch (e) {}
          };
          setInterval(check, 4000);
          setTimeout(check, 3000);
          addEventListener('popstate', () => setTimeout(check, 600));
        } catch (e) {}
      })();
          })();
"#;

    fn percent_encode(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(b as char)
                }
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }

    /// Search-suggestion endpoint for the configured search engine.
    /// Returns (url, is_duckduckgo_shape).
    fn suggest_endpoint(template: &str, q: &str) -> (String, bool) {
        let enc = percent_encode(q);
        let t = template.to_lowercase();
        if t.contains("duckduckgo") {
            (format!("https://duckduckgo.com/ac/?q={enc}"), true)
        } else if t.contains("bing") {
            (format!("https://www.bing.com/OSJSON.aspx?query={enc}"), false)
        } else {
            (
                format!(
                    "https://suggestqueries.google.com/complete/search?client=firefox&q={enc}"
                ),
                false,
            )
        }
    }

    fn parse_live_suggestions(body: &str, ddg: bool, query: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let Ok(v) = serde_json::from_str::<Value>(body) else {
            return out;
        };
        let Some(arr) = v.as_array() else {
            return out;
        };
        let push = |out: &mut Vec<String>, s: &str| {
            let s = s.trim();
            if s.is_empty() || s.eq_ignore_ascii_case(query) {
                return;
            }
            if out.iter().any(|x| x.eq_ignore_ascii_case(s)) {
                return;
            }
            out.push(s.to_string());
        };
        if ddg {
            for it in arr {
                if let Some(p) = it.get("phrase").and_then(|x| x.as_str()) {
                    push(&mut out, p);
                }
            }
        } else if let Some(list) = arr.get(1).and_then(|x| x.as_array()) {
            for it in list {
                if let Some(s) = it.as_str() {
                    push(&mut out, s);
                }
            }
        }
        out.truncate(6);
        out
    }

    #[derive(Debug)]
    enum UserEvent {
        Ipc(String),
        PageShortcut(u64, String),
        FullscreenChanged(u64, bool),
        UiLoaded,
        TabTitle(u64, String),
        TabNavigated(u64, String),
        TabLoad {
            id: u64,
            finished: bool,
            url: String,
        },
        OpenTab(String),
        /// Periodic geometry watchdog: re-applies the surface layout
        /// when the window's physical size or DPI scale changed without
        /// a matching window event reaching us. Carries the send
        /// timestamp (ms) so the handler can measure queue lag.
        GeomTick(u64),
        DownloadStarted {
            url: String,
            path: PathBuf,
        },
        DownloadDone {
            url: String,
            path: Option<PathBuf>,
            success: bool,
        },
        /// Live progress from a WebView2 download operation
        /// (StateChanged / BytesReceivedChanged callbacks).
        DownloadProgress {
            url: String,
            path: String,
            state: String,
            received: u64,
            total: u64,
        },
        /// Live omnibox search suggestions fetched for the UI.
        LiveSuggestions {
            id: u64,
            items: Vec<String>,
        },
        ProfileSync(SyncSnapshot, String),
        ExtRestaged(Option<PathBuf>),
        PageScroll(u64, i64),
        /// Fallback timer for the extension-toggle scroll collection:
        /// starts phase 1 even if a page never answers (crashed/loading
        /// webview or closed tab), so the toggle can never hang with
        /// every page webview dropped.
        ExtScrollTimeout(u64),
        ExtRecreateNow,
        IdleTick,
        /// Hide the previous web page kept visible behind the active page
        /// until the new page surface has actually been presented.
        SweepSurfaces,
        /// Delayed reveal of a web->internal tab switch: the UI surface
        /// has had time to paint the full-window internal DOM while the
        /// strip-clipped UI stayed above the outgoing web page backdrop.
        RevealInternal { id: u64, gen: u64 },
        ShowMainWindow,
        /// SMTC media key / OS media overlay play-pause press.
        MediaToggle,
    }

    #[derive(Debug, Clone, Serialize)]
    struct DownloadEntry {
        name: String,
        url: String,
        path: Option<String>,
        status: String,
        paused: bool,
        received: u64,
        total: u64,
    }

    struct Tab {
        id: u64,
        webview: Option<WebView>,
        /// HWND of this tab's WebView2 child window.
        hwnd: Option<isize>,
        title: String,
        url: String,
        loading: bool,
        internal: Option<String>,
        history: Vec<String>,
        hist_index: Option<usize>,
        pending_hist: Option<usize>,
        zoom: f64,
        fs_core: Option<ICoreWebView2>,
        fs_token: Option<i64>,
        /// Scroll offset to restore after an extension-toggle reload.
        pending_scroll: Option<i64>,
        /// Last activation time (unix seconds) for Memory Saver.
        last_active_unix: u64,
        /// Last JS fullscreenchange report (state + unix time); the
        /// COM handler defers to it for a couple of seconds after a
        /// page report so a stale re-query can't undo the page's
        /// enter/exit (the race behind Netflix fullscreen flakiness).
        fs_js_state: Option<bool>,
        fs_js_unix: u64,
        /// Last bounds/visibility actually applied by layout(); used
        /// to skip redundant set_bounds calls (each one repaints and
        /// was a visible flicker source). Reset whenever the webview
        /// object is replaced.
        applied_rect: Option<(i32, i32, i32, i32)>,
        applied_visible: Option<bool>,
        applied_dsf: f64,
        /// Pinned tab (icon-only, kept at the left, unclosable).
        pinned: bool,
        /// Page currently plays audible media (speaker indicator).
        audible: bool,
        /// Playing media is muted (speaker-with-slash indicator;
        /// clicking it toggles tab mute like Chrome).
        muted: bool,
        /// Incognito tab: lives in the ephemeral WebContext, is
        /// never persisted to the session/closed stack, and its
        /// navigations are not recorded in history (Chrome).
        incognito: bool,
        /// Current document is a view-source: rendering of `url`'s
        /// underlying page. WebView2 load events report the stripped
        /// underlying URL, so this flag (set at navigation initiation)
        /// is what keeps the omnibox `view-source:` prefix matching
        /// Chrome; cleared by any navigation to a different URL.
        view_source: bool,
    }

    #[derive(Clone)]
    struct ClosedTab {
        url: String,
        title: String,
        internal: Option<String>,
        /// Tabs sharing a group id closed together and restore
        /// together as one entry (a closed window/previous session).
        group: u32,
        /// Tab that was active in its group.
        active: bool,
        /// Group came from the previous browsing session.
        session: bool,
        /// Restored tab properties (Chrome preserves these).
        pinned: bool,
        zoom: f64,
    }

    struct App {
        window: Window,
        ui: Option<WebView>,
        /// HWND of the UI surface's WebView2 child window (the surface
        /// itself has to be resized in physical pixels, which wry
        /// cannot do).
        ui_hwnd: Option<isize>,
        tabs: Vec<Tab>,
        active_id: u64,
        next_id: u64,
        snapshot: SyncSnapshot,
        /// Chrome-only base snapshot; `snapshot` is the local overlay
        /// merged over it (cheap, rebuilt on every preference edit).
        base_snapshot: SyncSnapshot,
        snapshot_version: u64,
        last_push_sig: std::cell::RefCell<String>,
        /// Snapshot version last sent FULL to the UI; pushes at the
        /// same version are sent light (volatile fields only).
        last_sent_snap_ver: std::cell::Cell<u64>,
        /// Recorded-history edits await a throttled save + lazy
        /// snapshot refresh (merging/saving/repushing the whole
        /// overlay on every navigation made long sessions crawl).
        history_dirty: bool,
        last_state_save_unix: i64,
        /// Last Resized-arm push_state time (drag-resize throttle).
        last_resize_push_ms: u64,
        /// Last session-persist disk write (url-only churn throttle:
        /// SPA replaceState sites can fire url-change at input rate,
        /// and each pass used to rewrite the whole overlay file).
        last_persist_write_ms: u64,
        /// Session fields were updated in memory but not yet written to
        /// disk (throttled URL/title drift); flushed by the idle tick once
        /// the throttle window elapses.
        session_dirty: bool,
        /// Cached bound_factor (value, computed-at ms): resolving it
        /// enumerates child windows + class names, which ran on
        /// every Resized event during drags. 1s TTL is ample: child
        /// DPI only changes on monitor moves, and the geometry
        /// watchdog re-checks within its 500ms cadence regardless.
        bound_cache: std::cell::Cell<(f64, u64)>,
        /// Last cursor shape pushed to the OS (0=default, 1=E/W,
        /// 2=N/S, 3=NW/SE, 4=NE/SW): hit-test moves arrive at UI
        /// frame rate and must not re-SetCursor when unchanged.
        cursor_icon_code: std::cell::Cell<u8>,
        /// True while a popup/context menu holds the UI layer expanded
        /// full-window; layout() must not collapse it meanwhile.
        ui_expanded: bool,
        /// Bounded expansion height in CSS px from the window top
        /// (0 = full window). Suggestions dropdown / find bar only
        /// need a slice below the strip; expanding full-window for
        /// them made the transparent UI surface eat page clicks
        /// over the whole viewport while they were open.
        ui_expand_css_h: std::cell::Cell<f64>,
        bg_dark_applied: bool,
        /// Last bounds/visibility applied to the UI surface (see Tab).
        ui_applied_rect: Option<(i32, i32, i32, i32)>,
        ui_applied_visible: Option<bool>,
        ui_applied_dsf: f64,
        /// Overlay rectangles (CSS px in the UI viewport: left, top,
        /// width, height) currently painted by chrome popups. The UI
        /// webview is permanently full-window and clipped with
        /// SetWindowRgn to the chrome strip union these rectangles, so
        /// opening/closing popups never resizes a transparent overlay
        /// over the page.
        ui_overlay_rects_css: Vec<(f64, f64, f64, f64)>,
        /// Cache key of the last UI window region successfully applied.
        ui_region_key: Option<String>,
        /// Active internal tab waiting for the UI to confirm it painted
        /// the internal DOM before the UI window region is expanded to
        /// full-window. While set, the outgoing web page stays visible
        /// behind the strip-clipped UI.
        internal_reveal_pending: Option<u64>,
        /// Generation counter invalidating stale delayed-reveal timers.
        internal_reveal_gen: u64,
        /// Startup creates the window hidden so the user never sees an
        /// empty/unpainted UI strip or a white flash before WebView2 has
        /// rendered the first state; UiLoaded reveals it. Cleared as soon
        /// as the window has been shown or deliberately hidden to tray.
        show_on_ui_loaded: bool,
        /// A page context menu is currently rendered in the active
        /// page surface.
        /// Background tab currently pre-warmed behind the active page
        /// (its HWND is visible but covered by the active page so its
        /// compositor surface is ready before a click).
        prewarm_id: Option<u64>,
        /// Last active web tab id seen by layout; when it changes the
        /// previous web page is kept visible underneath the new one for
        /// a short grace window so no frame is ever presented with zero
        /// page surfaces (WebView2 visibility/paint is asynchronous).
        last_active_web: Option<u64>,
        outgoing_keep_id: Option<u64>,
        outgoing_keep_until_ms: u64,
        /// True while switching from an internal page to a web page:
        /// hold the full-window UI region until the web page has painted
        /// behind it, then shrink to the strip (no blank/dark frame).
        prev_active_internal: bool,
        web_shrink_pending: bool,
        web_shrink_at_ms: u64,
        /// A state push arrived while the full-window UI was still
        /// covering an internal->web transition; it is sent once the
        /// region has shrunk to the strip so the UI never paints an
        /// empty full-window body (dark flash) during the hold.
        state_push_deferred: std::cell::Cell<bool>,
        /// True while the startup window should be shown maximized. We
        /// must not call set_maximized(true) before WebView2/UI is ready:
        /// tao implements it with ShowWindow(SW_MAXIMIZE), which would
        /// reveal a blank window on top of the loading screen.
        pending_maximized: bool,
        /// Last time we probed hidden background surfaces' real
        /// visibility; avoids per-tab COM IsVisible calls on every
        /// layout during drag-resizing.
        hidden_probe_ms: std::cell::Cell<u64>,
        /// Web tab left visible behind the full-window UI internal page
        /// until the UI confirms the internal DOM painted (masks the
        /// blank window-background frame on web -> newtab/bookmarks/
        /// settings switches).
        internal_backdrop: Option<u64>,
        /// Same-tab converted page surface kept alive behind the UI
        /// internal page until the UI acks (`convert_active_to_internal`,
        /// e.g. typing chrome://settings into the omnibox).
        internal_backdrop_retired: Option<(WebView, Option<isize>)>,
        /// Last normal (non-maximized) window placement, physical
        /// outer rect; persisted so the next launch reopens where
        /// the window was closed, like Chrome.
        win_rect_phys: Option<(i32, i32, i32, i32)>,
        win_maximized_cached: bool,
        win_dirty: bool,
        page_menu_open: bool,
        /// The last page-menu dismissal was an outside left-click:
        /// swallow the next page navigation IPC so the dismissing
        /// click cannot also activate the link under the cursor
        /// (the page-side swallow listener is the first layer; this
        /// is the host-side backstop).
        /// Deadline for the post-dismiss swallow backstop; a stale
        /// swallow must never eat a later legitimate page IPC.
        swallow_next_page_click: Option<std::time::Instant>,
        local: LocalState,
        profile_dir: Option<PathBuf>,
        extensions_path: Option<PathBuf>,
        ext_restaging: bool,
        ext_restage_pending: bool,
        ext_scroll_pending: std::collections::HashSet<u64>,
        ext_scroll_y: std::collections::HashMap<u64, i64>,
        /// Generation for the extension-toggle scroll timeout thread;
        /// stale timers from a superseded toggle are ignored.
        ext_scroll_gen: u64,
        /// Some(jobs) while an extension-toggle reload is in flight:
        /// webviews are dropped and the old WebView2 environment is
        /// closing; new page webviews must wait for ExtRecreateNow.
        ext_recreate_pending: Option<Vec<(u64, String, i64)>>,
        downloads: Vec<DownloadEntry>,
        /// Live WebView2 download operations keyed by result path
        /// (and by URI until the path is known), for pause/resume/
        /// cancel from the downloads page.
        dl_ops: std::sync::Arc<
            std::sync::Mutex<std::collections::HashMap<String, ICoreWebView2DownloadOperation>>,
        >,
        /// Last progress-driven push_state time (throttles the
        /// BytesReceivedChanged flood to ~2.5 pushes/sec).
        dl_push_at: std::time::Instant,
        closed_tabs: Vec<ClosedTab>,
        /// Next unique group id for newly closed tabs/sessions.
        next_closed_group: u32,
        /// True while the user is editing in the omnibox. Set on
        /// omnibox-focus, cleared only on an in-window blur
        /// (NOT on Alt-Tab window blur): the host's Focused(true)
        /// handler uses it to return keyboard focus to the UI
        /// surface instead of stealing it to the page webview,
        /// so an Alt-Tab round-trip keeps the omnibox edit
        /// focused like Chrome (previously the unconditional
        /// page focus() raced the UI's own refocus).
        omni_editing: bool,
        /// Last known cursor position in logical coords (for gating
        /// wheel forwarding to the page area only).
        cursor_logical: Option<(f64, f64)>,
        /// Last drift-triggered layout time (unix ms); caps
        /// drift-only GeomTick layouts at one per 2s so a surface
        /// wry's subclass keeps resetting cannot storm layouts.
        last_drift_layout_ms: u64,
        fullscreen_tab: Option<u64>,
        /// Live download preferences (dir, ask-where) shared with the
        /// download handler closures of every page webview.
        dl_prefs: std::sync::Arc<std::sync::RwLock<(Option<PathBuf>, bool)>>,
        ui_zoom_applied: f64,
        width: u32,
        height: u32,
        /// Physical client size of the browser window (px) and the DPI
        /// scale factor of the monitor it currently lives on. The
        /// WebView2 surfaces are sized in *physical* pixels (wry
        /// converts the logical bounds we hand it with the child
        /// window's DPI), so the geometry has to be re-derived from
        /// these whenever the window is resized, maximised or dragged
        /// to a monitor with a different DPI.
        phys_w: u32,
        phys_h: u32,
        scale: f64,
        /// Scale factor (child DPI / 96) the surfaces were last laid
        /// out with; a change means the window moved to a monitor
        /// with a different scale and the surfaces need new bounds.
        bound_scale: f64,
        bookmark_bar_visible: bool,
        /// Find-bar match status text ("3/12" / "No results"),
        /// pushed to the UI with every state snapshot.
        find_status: String,
        last_find_query: String,
        /// SMTC (media keys / OS media overlay) registration for
        /// the main window; None when registration failed.
        smtc: Option<windows::Media::SystemMediaTransportControls>,
        /// Last (any-audible, title) pushed to SMTC. RefCell
        /// because update_smtc runs from push_state (&self).
        smtc_last: std::cell::RefCell<Option<(bool, String)>>,
        proxy: EventLoopProxy<UserEvent>,
        initialized: bool,
        pending_urls: Vec<String>,
        /// WebContext for the UI surface (its own WebView2 data folder).
        web_context: std::cell::RefCell<wry::WebContext>,
        /// WebContext for page webviews, with a *different* data folder:
        /// creating a second environment with different options (browser
        /// extensions enabled) against the UI environment's folder hangs
        /// on this machine.
        page_web_context: std::cell::RefCell<wry::WebContext>,
        /// Fallback-context for extension-less retries on a separate data
        /// folder (see profile_sync::webview_fallback_data_dir).
        page_web_context_fallback: std::cell::RefCell<wry::WebContext>,
        /// Ephemeral WebContext for incognito tabs (temp-dir data
        /// folder, deleted when the last incognito tab closes).
        incognito_context: std::cell::RefCell<Option<wry::WebContext>>,
        incognito_dir: std::cell::RefCell<Option<std::path::PathBuf>>,
    }

    /// Remove leftover incognito temp profile dirs from
    /// crashed/exited runs older than an hour.
    fn sweep_stale_incognito_dirs() {
        let Ok(entries) = std::env::temp_dir().read_dir() else { return };
        let now = unix_now_ms();
        for ent in entries.flatten() {
            if !ent.file_name().to_string_lossy().starts_with("RustChromeIncognito-") {
                continue;
            }
            let Some(mtime) = ent.metadata().ok().and_then(|m| m.modified().ok()) else { continue };
            let age_ms = mtime
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| now.saturating_sub(d.as_millis() as u64))
                .unwrap_or(u64::MAX);
            if age_ms > 3_600_000 {
                let _ = std::fs::remove_dir_all(ent.path());
            }
        }
    }

    fn unix_now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    // -- Single instance (background mode): a second launch signals the
    // first instance to unhide its window instead of opening another.
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *const std::ffi::c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn CreateEventW(
            lp_event_attributes: *const std::ffi::c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn OpenEventW(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            lp_name: *const u16,
        ) -> *mut std::ffi::c_void;
        fn SetEvent(h_event: *const std::ffi::c_void) -> i32;
        fn WaitForSingleObject(h_handle: *const std::ffi::c_void, dw_milliseconds: u32) -> u32;
        fn GetLastError() -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut std::ffi::c_void;
        fn GlobalLock(h_mem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn GlobalUnlock(h_mem: *mut std::ffi::c_void) -> i32;
        fn GlobalFree(h_mem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn CreateRectRgn(
            left: i32,
            top: i32,
            right: i32,
            bottom: i32,
        ) -> *mut std::ffi::c_void;
        fn CombineRgn(
            hrgn_dst: *mut std::ffi::c_void,
            hrgn_src1: *mut std::ffi::c_void,
            hrgn_src2: *mut std::ffi::c_void,
            i_mode: i32,
        ) -> i32;
        fn DeleteObject(h_object: *mut std::ffi::c_void) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut std::ffi::c_void) -> i32;
        fn LockWindowUpdate(hwnd: *mut std::ffi::c_void) -> i32;
        fn GetWindow(hwnd: *mut std::ffi::c_void, u_cmd: u32) -> *mut std::ffi::c_void;
        fn GetWindowRect(hwnd: *mut std::ffi::c_void, lp_rect: *mut std::ffi::c_void) -> i32;
        fn GetClassNameW(hwnd: *mut std::ffi::c_void, lp_class_name: *mut u16, n_max_count: i32) -> i32;
        fn ClientToScreen(hwnd: *mut std::ffi::c_void, lp_point: *mut std::ffi::c_void) -> i32;
        fn GetCursorPos(lp_point: *mut std::ffi::c_void) -> i32;
        fn ScreenToClient(hwnd: *mut std::ffi::c_void, lp_point: *mut std::ffi::c_void) -> i32;
        fn SetWindowPos(
            hwnd: *mut std::ffi::c_void,
            hwnd_insert_after: *mut std::ffi::c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(
            u_format: u32,
            h_mem: *mut std::ffi::c_void,
        ) -> *mut std::ffi::c_void;
        fn CloseClipboard() -> i32;
        fn SetWindowRgn(
            hwnd: *mut std::ffi::c_void,
            hrgn: *mut std::ffi::c_void,
            b_redraw: i32,
        ) -> i32;
        fn GetDpiForWindow(hwnd: *mut std::ffi::c_void) -> u32;
        fn SendMessageTimeoutW(
            hwnd: *mut std::ffi::c_void,
            msg: u32,
            wparam: usize,
            lparam: isize,
            flags: u32,
            timeout_ms: u32,
            result: *mut usize,
        ) -> isize;
        fn EnumDisplayMonitors(
            hdc: *mut std::ffi::c_void,
            lprc_clip: *mut std::ffi::c_void,
            lpfn_enum: Option<MonitorEnumProc>,
            dw_data: isize,
        ) -> i32;
        fn GetMonitorInfoW(
            hmonitor: *mut std::ffi::c_void,
            lpmi: *mut std::ffi::c_void,
        ) -> i32;
    }

    type MonitorEnumProc = unsafe extern "system" fn(
        hmonitor: *mut std::ffi::c_void,
        hdc: *mut std::ffi::c_void,
        lprc_clip: *mut RectI,
        dw_data: isize,
    ) -> i32;

    /// Put text on the Windows clipboard (CF_UNICODETEXT) for the
    /// context-menu Copy actions.
    fn set_clipboard_text(text: &str) {
        const GMEM_MOVEABLE: u32 = 0x0002;
        const CF_UNICODETEXT: u32 = 13;
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return;
            }
            let _ = EmptyClipboard();
            let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
            if !mem.is_null() {
                let dst = GlobalLock(mem) as *mut u16;
                if !dst.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                    GlobalUnlock(mem);
                    // On success the clipboard owns the memory.
                    if SetClipboardData(CF_UNICODETEXT, mem).is_null() {
                        GlobalFree(mem);
                    }
                } else {
                    GlobalFree(mem);
                }
            }
            CloseClipboard();
        }
    }

    /// File a second launch uses to hand its URL arguments to the
    /// primary instance (picked up by the waiter thread on signal).
    fn second_launch_path() -> std::path::PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        base.join(r"RustChrome\second-launch.txt")
    }

    /// Claim single-instance ownership. Some(event) = primary instance
    /// (spawn the waiter thread with it); None = another instance was
    /// signalled to unhide, this process should exit right away.
    fn claim_single_instance(initial_urls: &[String]) -> Option<usize> {
        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }
        // Optional suffix isolates a test instance (separate
        // LOCALAPPDATA profile) from the user's live browser.
        let suffix = std::env::var("CHROME_RUST_MUTEX_SUFFIX").unwrap_or_default();
        let mutex_name = wide(&format!("RustChromeSingleInstanceMutex-v1{suffix}"));
        let event_name = wide(&format!("RustChromeSingleInstanceEvent-v1{suffix}"));
        // The mutex handle intentionally lives for the process lifetime
        // (never closed), which is what makes ownership meaningful.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mutex_name.as_ptr()) };
        let already_exists = !mutex.is_null() && unsafe { GetLastError() } == 183;
        if already_exists {
            // Hand any URL arguments to the running instance so
            // `google-chrome https://example.com` opens a tab there
            // instead of just unhiding (Chrome behavior).
            let urls: Vec<&String> = initial_urls.iter().filter(|u| !u.is_empty()).collect();
            if !urls.is_empty() {
                use std::io::Write as _;
                let path = second_launch_path();
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                {
                    for u in urls.iter().take(20) {
                        let _ = writeln!(f, "{u}");
                    }
                }
            }
            let ev = unsafe { OpenEventW(2, 0, event_name.as_ptr()) };
            if !ev.is_null() {
                unsafe { SetEvent(ev) };
            }
            return None;
        }
        // Auto-reset: each signal is consumed by exactly one wait, so
        // the waiter thread blocks instead of spinning after a signal.
        let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr()) };
        Some(ev as usize)
    }

    /// Install an always-on panic hook that records the panic location and
    /// message in popup-debug.log. Without this, a release build (GUI
    /// subsystem, no console, panic=unwind crossing an FFI callback) dies
    /// with 0xc0000409 and leaves no clue about which unwrap fired.
    pub(crate) fn install_panic_hook() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            std::panic::set_hook(Box::new(|info| {
                let loc = info
                    .location()
                    .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                    .unwrap_or_else(|| "unknown".to_string());
                let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = info.payload().downcast_ref::<String>() {
                    s.clone()
                } else {
                    "non-string panic payload".to_string()
                };
                let thread = std::thread::current();
                let name = thread.name().unwrap_or("unnamed");
                popup_log(&format!("PANIC thread={name} at {loc}: {payload}"));
            }));
        });
    }

    /// Always-on diagnostics for popup/menu issues (tiny, popup events
    /// only) so menu problems can be checked after normal launches
    /// without the CHROME_RUST_LOG env var.
    fn popup_log(msg: &str) {
        use std::io::Write as _;
        let path = profile_sync::local_state_path();
        let Some(dir) = path.parent() else { return };
        let _ = std::fs::create_dir_all(dir);
        let log = dir.join("popup-debug.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log) {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "[{ts}] {msg}");
        }
    }

    /// Set when the user dismisses the YouTube first-visit-home
    /// sign-in banner. New page webviews get `__rcYtDismissed`
    /// from an init script so the banner never reappears.
    fn yt_nudge_dismissed_marker() -> bool {
        let Some(dir) = profile_sync::local_state_path().parent().map(|p| p.to_path_buf()) else {
            return false;
        };
        dir.join("yt-nudge-dismissed").exists()
    }

    fn write_yt_nudge_dismissed_marker() {
        let Some(dir) = profile_sync::local_state_path().parent().map(|p| p.to_path_buf()) else {
            return;
        };
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("yt-nudge-dismissed"), b"1");
    }

    /// Stall watchdog breadcrumbs: the UI thread stamps HEARTBEAT_MS
    /// on every event-loop pass and records the phase it is
    /// executing. A background thread checks the heartbeat; if the
    /// main loop has not moved for >4s it logs which phase the UI
    /// thread is stuck in — turning "the window froze" into a
    /// pinpointed log line (layout, webview build, a COM call into
    /// a wedged WebView2 process, ...). Phases are reset to IDLE at
    /// the top of every loop pass, so the recorded phase is always
    /// the innermost blocking operation in flight.
    static HEARTBEAT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    /// Completed event-loop passes (storm-detector input: a flood
    /// of cheap callbacks keeps HEARTBEAT_MS fresh while starving
    /// the window, so block detection alone never fires).
    static CALLBACK_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    /// Per-kind callback counters (storm-detector input): when a
    /// flood episode fires, the log names the dominant event kind
    /// instead of only the aggregate rate.
    static KIND_RESIZED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static KIND_MOVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static KIND_CURSOR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static KIND_WHEEL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static KIND_USER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static KIND_FOCUS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static KIND_OTHER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    const KIND_NAMES: [&str; 7] = ["resized", "moved", "cursor", "wheel", "user", "focus", "other"];
    /// Last measured GeomTick queue lag (ms between the watchdog
    /// thread sending a tick and the main loop handling it): the
    /// direct starvation signal. Raw callback rate false-fires on
    /// benign fast input (tao expands each OS message into several
    /// callbacks), so the flood detector keys off lag instead.
    static GEOMTICK_LAG_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static PHASE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    const PHASE_IDLE: u64 = 0;
    const PHASE_LAYOUT: u64 = 1;
    const PHASE_BUILD_TAB: u64 = 2;
    const PHASE_BUILD_UI: u64 = 3;
    const PHASE_REVIVE: u64 = 4;
    const PHASE_IPC: u64 = 5;
    const PHASE_PAGE_IPC: u64 = 6;
    const PHASE_WHEEL: u64 = 7;
    const PHASE_PUSH: u64 = 8;
    const PHASE_DISCARD: u64 = 9;
    const PHASE_GEOM: u64 = 10;
    const PHASE_CTX_MENU: u64 = 11;

    fn set_phase(p: u64) {
        PHASE.store(p, std::sync::atomic::Ordering::Relaxed);
    }

    fn phase_name(p: u64) -> &'static str {
        match p {
            PHASE_IDLE => "idle",
            PHASE_LAYOUT => "layout",
            PHASE_BUILD_TAB => "build-tab",
            PHASE_BUILD_UI => "build-ui",
            PHASE_REVIVE => "revive-build",
            PHASE_IPC => "ipc",
            PHASE_PAGE_IPC => "page-ipc",
            PHASE_WHEEL => "wheel",
            PHASE_PUSH => "push-state",
            PHASE_DISCARD => "discard-tab",
            PHASE_GEOM => "geom-sync",
            PHASE_CTX_MENU => "ctx-menu",
            _ => "idle",
        }
    }

    fn heartbeat() {
        HEARTBEAT_MS.store(unix_now_ms(), std::sync::atomic::Ordering::Relaxed);
    }

    #[repr(C)]
    struct RectI {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct PointI {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct MonitorInfoExW {
        cb_size: u32,
        rc_monitor: RectI,
        rc_work: RectI,
        dw_flags: u32,
        sz_device: [u16; 32],
    }

    #[derive(Clone)]
    struct DisplayMonitor {
        name: String,
        // Physical monitor bounds and work area: (x, y, width, height).
        rect: (i32, i32, i32, i32),
        work: (i32, i32, i32, i32),
        primary: bool,
    }

    #[derive(Clone, Copy)]
    struct StartupPlacement {
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        maximized: bool,
    }

    unsafe extern "system" fn monitor_enum_proc(
        hmonitor: *mut std::ffi::c_void,
        _hdc: *mut std::ffi::c_void,
        _clip: *mut RectI,
        data: isize,
    ) -> i32 {
        if data != 0 {
            let out = &mut *(data as *mut Vec<DisplayMonitor>);
            let mut info: MonitorInfoExW = std::mem::zeroed();
            info.cb_size = std::mem::size_of::<MonitorInfoExW>() as u32;
            if GetMonitorInfoW(
                hmonitor,
                &mut info as *mut MonitorInfoExW as *mut std::ffi::c_void,
            ) != 0
            {
                let n = info
                    .sz_device
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.sz_device.len());
                let name = String::from_utf16_lossy(&info.sz_device[..n]);
                out.push(DisplayMonitor {
                    name,
                    rect: (
                        info.rc_monitor.left,
                        info.rc_monitor.top,
                        (info.rc_monitor.right - info.rc_monitor.left).max(1),
                        (info.rc_monitor.bottom - info.rc_monitor.top).max(1),
                    ),
                    work: (
                        info.rc_work.left,
                        info.rc_work.top,
                        (info.rc_work.right - info.rc_work.left).max(1),
                        (info.rc_work.bottom - info.rc_work.top).max(1),
                    ),
                    primary: (info.dw_flags & 1) != 0,
                });
            }
        }
        1
    }

    fn enumerate_display_monitors() -> Vec<DisplayMonitor> {
        let mut out: Vec<DisplayMonitor> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                Some(monitor_enum_proc),
                &mut out as *mut Vec<DisplayMonitor> as isize,
            );
        }
        out
    }

    fn display_number(name: &str) -> Option<u32> {
        let upper = name.to_ascii_uppercase();
        let idx = upper.rfind("DISPLAY")? + "DISPLAY".len();
        upper[idx..].trim().parse::<u32>().ok()
    }

    /// Pick monitor 2 for startup. Never return the primary display when
    /// any non-primary display exists. Among non-primary displays prefer
    /// the device explicitly named DISPLAY2, then stable left-to-right
    /// order (then display number/name) so "monitor 2" means the second
    /// physical monitor consistently.
    fn pick_monitor2(monitors: Vec<DisplayMonitor>) -> Option<DisplayMonitor> {
        if monitors.is_empty() {
            return None;
        }
        let mut secondaries: Vec<DisplayMonitor> = monitors
            .iter()
            .filter(|m| !m.primary)
            .cloned()
            .collect();
        if secondaries.is_empty() {
            // No secondary exists at all: keep the app usable.
            let primary = monitors.iter().find(|m| m.primary).cloned();
            return primary.or_else(|| monitors.into_iter().next());
        }
        secondaries.sort_by(|a, b| {
            let a_named2 = display_number(&a.name) == Some(2);
            let b_named2 = display_number(&b.name) == Some(2);
            b_named2
                .cmp(&a_named2)
                .then(a.rect.0.cmp(&b.rect.0))
                .then(a.rect.1.cmp(&b.rect.1))
                .then(display_number(&a.name).unwrap_or(u32::MAX).cmp(&display_number(&b.name).unwrap_or(u32::MAX)))
                .then(a.name.cmp(&b.name))
        });
        Some(secondaries.remove(0))
    }

    /// Compute the initial normal rect for monitor 2 (physical pixels),
    /// clamped to its work area. A saved rect that was already on monitor
    /// 2 keeps its position (clamped); a saved rect from another monitor
    /// keeps its size but is centered on monitor 2 so the window never
    /// first opens on the primary display.
    fn plan_monitor2_placement(
        saved_rect: Option<[i32; 4]>,
        saved_maximized: bool,
        target: &DisplayMonitor,
        target_scale: f64,
    ) -> StartupPlacement {
        let scale = if target_scale.is_finite() && target_scale > 0.25 {
            target_scale
        } else {
            1.0
        };
        let (wx, wy, ww, wh) = target.work;
        let max_w = ww.max(1);
        let max_h = wh.max(1);
        let min_w = ((640.0 * scale).round() as i32).clamp(1, max_w);
        let min_h = ((420.0 * scale).round() as i32).clamp(1, max_h);
        let default_w = ((1366.0 * scale).round() as i32).clamp(min_w, max_w);
        let default_h = ((840.0 * scale).round() as i32).clamp(min_h, max_h);
        let saved = saved_rect.filter(|r| r[2] >= 400 && r[3] >= 300);
        let on_target = saved
            .map(|[x, y, w, h]| {
                let cx = x.saturating_add(w / 2);
                let cy = y.saturating_add(h / 2);
                cx >= target.rect.0
                    && cx < target.rect.0.saturating_add(target.rect.2)
                    && cy >= target.rect.1
                    && cy < target.rect.1.saturating_add(target.rect.3)
            })
            .unwrap_or(false);
        let raw_w = saved.map(|r| r[2]).unwrap_or(default_w);
        let raw_h = saved.map(|r| r[3]).unwrap_or(default_h);
        let w = raw_w.clamp(min_w, max_w);
        let h = raw_h.clamp(min_h, max_h);
        let (x, y) = match saved {
            Some([sx, sy, _, _]) if on_target => (
                sx.clamp(wx, wx.saturating_add(max_w - w)),
                sy.clamp(wy, wy.saturating_add(max_h - h)),
            ),
            _ => (
                wx.saturating_add((max_w - w) / 2),
                wy.saturating_add((max_h - h) / 2),
            ),
        };
        StartupPlacement {
            x,
            y,
            w: w.max(1) as u32,
            h: h.max(1) as u32,
            maximized: saved_maximized,
        }
    }

    /// Raise the UI webview HWND above the page webviews. Page
    /// webviews are created after the UI layer and sit above it in
    /// Win32 z-order, so a full-window-expanded UI (context menus!)
    /// Move a specific child HWND to the top of its siblings' z-order.
    /// Used for the always-on-top, region-clipped UI surface: only
    /// touches z-order when the child is not already first (avoids
    /// needless repaints on every layout).
    fn raise_specific_child_to_top(parent: isize, child: isize) -> bool {
        const GW_CHILD: u32 = 5;
        const SWP_NOSIZE: u32 = 0x0001;
        const SWP_NOMOVE: u32 = 0x0002;
        const SWP_NOACTIVATE: u32 = 0x0010;
        const SWP_NOOWNERZORDER: u32 = 0x0200;
        unsafe {
            let parent_h = parent as *mut std::ffi::c_void;
            let child_h = child as *mut std::ffi::c_void;
            if GetWindow(parent_h, GW_CHILD) == child_h {
                return true;
            }
            SetWindowPos(
                child_h,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            ) != 0
        }
    }

    /// Clip the UI webview child to a union of physical-pixel rectangles.
    /// The UI surface is permanently full-window (so it never has to be
    /// resized/expanded for popups or internal pages), but only the chrome
    /// strip plus open overlay rectangles are visible and hit-testable.
    /// This is what keeps the page webviews from ever being covered by a
    /// full-window transparent WebView2 surface (which flickered/flashed
    /// dark under software rendering).
    fn set_child_window_region(hwnd: isize, rects: &[(i32, i32, i32, i32)]) -> bool {
        if rects.is_empty() {
            return false;
        }
        unsafe {
            let (l, t, r, b) = rects[0];
            let hrgn = CreateRectRgn(l, t, r, b);
            if hrgn.is_null() {
                return false;
            }
            for &(l, t, r, b) in &rects[1..] {
                let tmp = CreateRectRgn(l, t, r, b);
                if tmp.is_null() {
                    continue;
                }
                // RGN_OR = 2
                CombineRgn(hrgn, hrgn, tmp, 2);
                DeleteObject(tmp);
            }
            if SetWindowRgn(hwnd as *mut std::ffi::c_void, hrgn, 1) == 0 {
                // On failure Windows does not take ownership of the region.
                DeleteObject(hrgn);
                return false;
            }
            true
        }
    }

    /// DPI of the WebView2 host windows (the children wry creates).
    /// wry converts the logical bounds we hand it into physical pixels
    /// with the *child window's* DPI, so this is the factor our layout
    /// maths has to match — and it is the DPI the child window itself
    /// reports, which changes when the browser window moves to a
    /// monitor with a different scale.
    fn webview_child_dpi(parent: isize) -> Option<u32> {
        const GW_CHILD: u32 = 5;
        const GW_HWNDNEXT: u32 = 2;
        unsafe {
            let parent_h = parent as *mut std::ffi::c_void;
            let mut child = GetWindow(parent_h, GW_CHILD);
            while !child.is_null() {
                let mut cls = [0u16; 40];
                let n = GetClassNameW(child, cls.as_mut_ptr(), 40);
                if n > 0 && String::from_utf16_lossy(&cls[..n as usize]).starts_with("WRY_WEBVIEW") {
                    let dpi = GetDpiForWindow(child);
                    if dpi > 0 {
                        return Some(dpi);
                    }
                }
                child = GetWindow(child, GW_HWNDNEXT);
            }
        }
        None
    }

    /// All WebView2 child windows of the browser window.
    fn webview_child_handles(parent: isize) -> Vec<isize> {
        const GW_CHILD: u32 = 5;
        const GW_HWNDNEXT: u32 = 2;
        let mut out = Vec::new();
        unsafe {
            let parent_h = parent as *mut std::ffi::c_void;
            let mut child = GetWindow(parent_h, GW_CHILD);
            while !child.is_null() {
                let mut cls = [0u16; 40];
                let n = GetClassNameW(child, cls.as_mut_ptr(), 40);
                if n > 0 && String::from_utf16_lossy(&cls[..n as usize]).starts_with("WRY_WEBVIEW") {
                    out.push(child as isize);
                }
                child = GetWindow(child, GW_HWNDNEXT);
            }
        }
        out
    }

    /// Move and resize a WebView2 child window (physical pixels).
    /// Hide + collapse a surface about to be dropped. wry's Drop
    /// does not reliably destroy the child HWND (verified: closed
    /// tabs' windows persist visible at full size, topmost in
    /// z-order), and a lingering visible HWND keeps winning
    /// hit-testing over the live surface beneath it - phantom
    /// clicks on a dead tab. Retire every surface before drop.
    fn retire_surface(wv: &WebView, hwnd: Option<isize>) {
        let _ = wv.set_visible(false);
        if let Some(h) = hwnd {
            set_child_rect(h, 0, 0, 1, 1);
        }
    }

    fn set_child_rect(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
        const SWP_NOZORDER: u32 = 0x0004;
        const SWP_NOACTIVATE: u32 = 0x0010;
        unsafe {
            SetWindowPos(
                hwnd as *mut std::ffi::c_void,
                std::ptr::null_mut(),
                x,
                y,
                w.max(1),
                h.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Apply a physical-pixel rect to a surface: controller bounds
    /// in device-independent units, child HWND in physical pixels
    /// (see App::apply_surface for why both are needed).
    fn apply_surface_rect(
        wv: &WebView,
        hwnd: Option<isize>,
        rect: (i32, i32, i32, i32),
        dsf: f64,
    ) {
        let (x, y, w, h) = rect;
        let dsf = dsf.max(0.01);
        if let Some(hwnd) = hwnd {
            set_child_rect(hwnd, x, y, w, h);
        }
        let _ = wv.set_bounds(Rect {
            position: LogicalPosition::new(x as f64 / dsf, y as f64 / dsf).into(),
            size: LogicalSize::new((w as f64 / dsf).max(1.0), (h as f64 / dsf).max(1.0)).into(),
        });
        if let Some(hwnd) = hwnd {
            set_child_rect(hwnd, x, y, w, h);
        }
    }

    /// True when layout() must re-apply this surface: the desired
    /// rect/DPI changed since the last apply, or wry's parent
    /// subclass moved the child window behind our back. Skipping
    /// no-op applies is what removes most layout flicker — every
    /// set_bounds repaints the WebView2 surface.
    fn surface_needs_apply(
        hwnd: Option<isize>,
        parent: isize,
        desired: (i32, i32, i32, i32),
        last: Option<(i32, i32, i32, i32)>,
        last_dsf: f64,
        dsf: f64,
    ) -> bool {
        if last != Some(desired) || (last_dsf - dsf).abs() > 0.001 {
            return true;
        }
        if let Some(hwnd) = hwnd {
            if let Some((x, y, w, h)) = child_client_rect(hwnd, parent) {
                return (x - desired.0).abs() > 2
                    || (y - desired.1).abs() > 2
                    || (w - desired.2).abs() > 2
                    || (h - desired.3).abs() > 2;
            }
        }
        false
    }

    fn percent_decode_bytes(s: &str) -> Vec<u8> {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                let h = (b[i + 1] as char).to_digit(16);
                let l = (b[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (h, l) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
            }
            out.push(b[i]);
            i += 1;
        }
        out
    }

    fn decode_base64(s: &str) -> Vec<u8> {
        let mut table = [255u8; 256];
        for (i, c) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/".iter().enumerate() {
            table[*c as usize] = i as u8;
        }
        let bytes: Vec<u8> = s.bytes().filter(|b| table[*b as usize] != 255).collect();
        let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
        for chunk in bytes.chunks(4) {
            if chunk.len() >= 2 {
                out.push((table[chunk[0] as usize] << 2) | (table[chunk[1] as usize] >> 4));
            }
            if chunk.len() >= 3 {
                out.push((table[chunk[1] as usize] << 4) | (table[chunk[2] as usize] >> 2));
            }
            if chunk.len() == 4 {
                out.push((table[chunk[2] as usize] << 6) | table[chunk[3] as usize]);
            }
        }
        out
    }

    /// Best-effort file name for a "Save image/link as" download,
    /// taken from the URL's last path segment.
    fn download_filename_for(url: &str) -> String {
        let path = url.split(['?', '#']).next().unwrap_or(url);
        let seg = path.rsplit('/').next().unwrap_or("");
        let decoded = String::from_utf8_lossy(&percent_decode_bytes(seg)).into_owned();
        let clean: String = decoded
            .chars()
            .map(|c| if c.is_alphanumeric() || ".-_".contains(c) { c } else { '_' })
            .collect();
        let clean = clean.trim_matches('.').to_string();
        if clean.is_empty() { "download".to_string() } else { clean }
    }

    /// A WebView2 child window's rect relative to its parent's client
    /// area (physical pixels).
    fn child_client_rect(hwnd: isize, parent: isize) -> Option<(i32, i32, i32, i32)> {
        unsafe {
            let mut r = RectI { left: 0, top: 0, right: 0, bottom: 0 };
            if GetWindowRect(hwnd as *mut std::ffi::c_void, &mut r as *mut _ as *mut std::ffi::c_void) == 0 {
                return None;
            }
            let mut origin = PointI { x: 0, y: 0 };
            if ClientToScreen(parent as *mut std::ffi::c_void, &mut origin as *mut _ as *mut std::ffi::c_void) == 0 {
                return None;
            }
            Some((
                r.left - origin.x,
                r.top - origin.y,
                r.right - r.left,
                r.bottom - r.top,
            ))
        }
    }

    /// Tell the WebView2 surfaces that the monitor DPI changed.
    ///
    /// Windows sends WM_DPICHANGED to the top-level window only, so
    /// the WebView2 children never learn about the new scale and keep
    /// rasterising with the old device scale factor: the page then
    /// renders magnified (or shrunk) inside a surface of the wrong
    /// size and the rest of the window stays unpainted grey. Forwarding
    /// the message makes WebView2 re-raster at the current scale.
    fn notify_dpi_change(parent: isize, dpi: u32) {
        const WM_DPICHANGED: u32 = 0x02E0;
        const GW_CHILD: u32 = 5;
        const GW_HWNDNEXT: u32 = 2;
        unsafe {
            let parent_h = parent as *mut std::ffi::c_void;
            let mut child = GetWindow(parent_h, GW_CHILD);
            while !child.is_null() {
                let mut cls = [0u16; 40];
                let n = GetClassNameW(child, cls.as_mut_ptr(), 40);
                if n > 0 && String::from_utf16_lossy(&cls[..n as usize]).starts_with("WRY_WEBVIEW") {
                    let mut r = RectI { left: 0, top: 0, right: 0, bottom: 0 };
                    if GetWindowRect(child, &mut r as *mut _ as *mut std::ffi::c_void) != 0 {
                        let mut suggest = r;
                        // Timeout-bounded: a wedged WebView2 child
                        // must never park the UI thread forever on a
                        // synchronous SendMessage during a DPI change.
                        const SMTO_ABORTIFHUNG: u32 = 0x0002;
                        let mut res: usize = 0;
                        SendMessageTimeoutW(
                            child,
                            WM_DPICHANGED,
                            dpi as usize,
                            &mut suggest as *mut _ as isize,
                            SMTO_ABORTIFHUNG,
                            200,
                            &mut res as *mut usize,
                        );
                    }
                }
                child = GetWindow(child, GW_HWNDNEXT);
            }
        }
    }

    /// Whether CHROME_RUST_LOG diagnostics are on (read once;
    /// call sites on hot paths format their payload only when set).
    fn log_enabled() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("CHROME_RUST_LOG").is_ok())
    }

    fn debug_log(msg: &str) {
        if log_enabled() {
            let path = std::env::var("CHROME_RUST_LOG").unwrap_or_default();
            // Cap diagnostic log growth: a long debugging session
            // used to append forever. Restart the file past ~4MB.
            if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 4 * 1024 * 1024 {
                let _ = std::fs::write(&path, "");
            }
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                let _ = writeln!(f, "{msg}");
            }
        }
    }

    /// URLs that only exist inside OAuth/sign-in popup flows (Google GIS
    /// transform/select/auth pages). With popups denied these used to be
    /// opened as full tabs and then persisted/restored forever as dead
    /// "Sign In" tabs; they are transient by nature and must never
    /// become session tabs or history entries.
    fn is_transient_popup_url(url: &str) -> bool {
        url.contains("accounts.google.com/gsi/")
            || url.contains("display=popup")
            || url.contains("/o/oauth2/v2/auth")
            || url.contains("ux_mode=popup")
            || url.contains("redirect_uri=gis_transform")
    }

    fn internal_label(kind: &str) -> &'static str {
        match kind {
            "newtab" => "New Tab",
            "history" => "History",
            "bookmarks" => "Bookmarks",
            "extensions" => "Extensions",
            "downloads" => "Downloads",
            "settings" => "Settings",
            "incognito" => "Incognito",
            _ => "New Tab",
        }
    }

    fn internal_from_chrome_url(url: &str) -> Option<&'static str> {
        let rest = url.strip_prefix("chrome://")?;
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        match host {
            "newtab" => Some("newtab"),
            "history" => Some("history"),
            "bookmarks" => Some("bookmarks"),
            "extensions" => Some("extensions"),
            "downloads" => Some("downloads"),
            "settings" => Some("settings"),
            _ => None,
        }
    }

    fn host_of(url: &str) -> String {
        let after = url.split("://").nth(1).unwrap_or(url);
        let host = after.split(['/', '?', '#']).next().unwrap_or("");
        host.split('@').last().unwrap_or(host)
            .split(':').next().unwrap_or("")
            .to_string()
    }

    fn find_bookmark_guid(nodes: &[profile_sync::BookmarkNode], url: &str) -> Option<String> {
        for node in nodes {
            if node.url.as_deref() == Some(url) {
                if let Some(g) = &node.guid {
                    return Some(g.clone());
                }
            }
            if let Some(g) = find_bookmark_guid(&node.children, url) {
                return Some(g);
            }
        }
        None
    }

    #[cfg(windows)]
    fn wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[cfg(windows)]
    fn from_wide(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        unsafe {
            while *p.add(len) != 0 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
        }
    }

    #[cfg(windows)]
    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: isize,
        h_instance: isize,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: isize,
        lpfn_hook: *const std::ffi::c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut std::ffi::c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[cfg(windows)]
    #[repr(C)]
    struct BrowseInfoW {
        hwnd_owner: isize,
        pidl_root: *const std::ffi::c_void,
        psz_display_name: *mut u16,
        lpsz_title: *const u16,
        ul_flags: u32,
        lpfn: *const std::ffi::c_void,
        l_param: isize,
        i_image: i32,
    }

    #[cfg(windows)]
    #[link(name = "comdlg32")]
    extern "system" {
        fn GetSaveFileNameW(open_file_name: *mut OpenFileNameW) -> i32;
        fn SHBrowseForFolderW(browse_info: *const BrowseInfoW) -> *mut std::ffi::c_void;
        fn SHGetPathFromIDListW(pidl: *const std::ffi::c_void, path: *mut u16) -> i32;
        fn CoTaskMemFree(pv: *mut std::ffi::c_void);
    }

    #[cfg(windows)]
    fn show_save_dialog(hwnd: isize, initial_dir: &Path, filename: &str) -> Option<PathBuf> {
        let filter = wide_nul("All Files (*.*)\0*.*");
        let mut file_buf: Vec<u16> = vec![0; 1024];
        for (i, c) in wide_nul(filename).into_iter().enumerate().take(file_buf.len() - 1) {
            file_buf[i] = c;
        }
        let dir_w = wide_nul(&initial_dir.to_string_lossy());
        let mut ofn = OpenFileNameW {
            l_struct_size: std::mem::size_of::<OpenFileNameW>() as u32,
            hwnd_owner: hwnd,
            h_instance: 0,
            lpstr_filter: filter.as_ptr(),
            lpstr_custom_filter: std::ptr::null_mut(),
            n_max_cust_filter: 0,
            n_filter_index: 1,
            lpstr_file: file_buf.as_mut_ptr(),
            n_max_file: file_buf.len() as u32,
            lpstr_file_title: std::ptr::null_mut(),
            n_max_file_title: 0,
            lpstr_initial_dir: dir_w.as_ptr(),
            lpstr_title: std::ptr::null(),
            // OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST
            flags: 0x0002 | 0x0008 | 0x00000800,
            n_file_offset: 0,
            n_file_extension: 0,
            lpstr_def_ext: std::ptr::null(),
            l_cust_data: 0,
            lpfn_hook: std::ptr::null(),
            lp_template_name: std::ptr::null(),
            pv_reserved: std::ptr::null_mut(),
            dw_reserved: 0,
            flags_ex: 0,
        };
        let ok = unsafe { GetSaveFileNameW(&mut ofn) };
        if ok == 0 {
            return None;
        }
        let s = from_wide(file_buf.as_ptr());
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }

    #[cfg(windows)]
    fn show_folder_dialog(hwnd: isize, title: &str) -> Option<PathBuf> {
        let title_w = wide_nul(title);
        let mut display_buf: Vec<u16> = vec![0; 260];
        let bi = BrowseInfoW {
            hwnd_owner: hwnd,
            pidl_root: std::ptr::null(),
            psz_display_name: display_buf.as_mut_ptr(),
            lpsz_title: title_w.as_ptr(),
            // BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE
            ul_flags: 0x0001 | 0x0040,
            lpfn: std::ptr::null(),
            l_param: 0,
            i_image: 0,
        };
        let pidl = unsafe { SHBrowseForFolderW(&bi) };
        if pidl.is_null() {
            return None;
        }
        let mut path_buf: Vec<u16> = vec![0; 1024];
        let ok = unsafe { SHGetPathFromIDListW(pidl, path_buf.as_mut_ptr()) };
        unsafe { CoTaskMemFree(pidl) };
        if ok == 0 {
            return None;
        }
        let s = from_wide(path_buf.as_ptr());
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }

    fn choose_download_path(
        suggested: &Path,
        prefs: &(Option<PathBuf>, bool),
        hwnd: isize,
    ) -> Option<PathBuf> {
        let dir = prefs.0.clone().unwrap_or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|u| PathBuf::from(u).join("Downloads"))
                .unwrap_or_else(|| std::env::temp_dir())
        });
        let _ = std::fs::create_dir_all(&dir);
        let raw_name = suggested
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "download".to_string());
        let clean: String = raw_name
            .chars()
            .map(|c| if "<>:\"|?*".contains(c) { '_' } else { c })
            .collect();
        if prefs.1 {
            #[cfg(windows)]
            {
                return show_save_dialog(hwnd, &dir, &clean);
            }
        }
        let (stem, ext) = match clean.rfind('.') {
            Some(i) if i > 0 => (clean[..i].to_string(), clean[i..].to_string()),
            _ => (clean, String::new()),
        };
        let mut candidate = dir.join(format!("{stem}{ext}"));
        let mut n = 1;
        while candidate.exists() {
            candidate = dir.join(format!("{stem} ({n}){ext}"));
            n += 1;
        }
        Some(candidate)
    }

    impl App {
        fn active_tab(&self) -> Option<&Tab> {
            self.tabs.iter().find(|t| t.id == self.active_id)
        }
        fn active_tab_mut(&mut self) -> Option<&mut Tab> {
            let id = self.active_id;
            self.tabs.iter_mut().find(|t| t.id == id)
        }
        fn tab_mut(&mut self, id: u64) -> Option<&mut Tab> {
            self.tabs.iter_mut().find(|t| t.id == id)
        }

        fn clear_profile_data(
            &self,
            cookies: bool,
            cache: bool,
            cutoff_unix: i64,
            now_unix: i64,
            all_time: bool,
        ) {
            // Chrome's "Cookies and other site data" / "Cached
            // images and files": clear via the WebView2 profile
            // (all page webviews share it), honoring the time
            // range when one is picked.
            let mut kinds = COREWEBVIEW2_BROWSING_DATA_KINDS(0);
            if cookies {
                kinds |= COREWEBVIEW2_BROWSING_DATA_KINDS_COOKIES;
            }
            if cache {
                kinds |= COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE;
            }
            if kinds.0 == 0 {
                return;
            }
            let Some(core) = self.tabs.iter().find_map(|t| t.fs_core.clone()) else {
                debug_log("clear-browsing-data: no tab core available");
                return;
            };
            let handler = ClearBrowsingDataCompletedHandler::create(Box::new(
                |res: windows_core::Result<()>| {
                    debug_log(&format!("clear-browsing-data profile result: {res:?}"));
                    Ok(())
                },
            ));
            unsafe {
                // Profile() lives on ICoreWebView2_13.
                let core13 = match core.cast::<ICoreWebView2_13>() {
                    Ok(c) => c,
                    Err(e) => {
                        debug_log(&format!("clear-browsing-data cast Core13 failed: {e:?}"));
                        return;
                    }
                };
                let profile = match core13.Profile() {
                    Ok(p) => p,
                    Err(e) => {
                        debug_log(&format!("clear-browsing-data Profile() failed: {e:?}"));
                        return;
                    }
                };
                match profile.cast::<ICoreWebView2Profile2>() {
                    Ok(p2) => {
                        let r = if all_time {
                            p2.ClearBrowsingData(kinds, &handler)
                        } else {
                            // OLE Automation dates: days since
                            // 1899-12-30 (25569 at the Unix epoch).
                            let ole = |unix: i64| (unix as f64) / 86400.0 + 25569.0;
                            p2.ClearBrowsingDataInTimeRange(
                                kinds,
                                ole(cutoff_unix),
                                ole(now_unix + 1),
                                &handler,
                            )
                        };
                        debug_log(&format!(
                            "clear-browsing-data kinds={} all_time={all_time} -> {r:?}",
                            kinds.0
                        ));
                    }
                    Err(e) => {
                        debug_log(&format!("clear-browsing-data cast Profile2 failed: {e:?}"))
                    }
                }
            }
        }

        fn recompute_bookmark_bar(&mut self) {
            // Chrome's bookmarks-bar dropdown: always / only on NTP / never.
            self.bookmark_bar_visible = match self.snapshot.profile.bookmark_bar_mode.as_str() {
                "always" => true,
                "never" => false,
                _ => matches!(
                    self.active_tab().and_then(|t| t.internal.as_deref()),
                    Some("newtab")
                ),
            };
        }

        fn chrome_height(&self) -> u32 {
            92 + if self.bookmark_bar_visible { 30 } else { 0 }
        }

        /// WebView2 zoom factor applied to the UI surface from the Font
        /// size setting. CSS pixels in the UI document map to
        /// `zoom * dpi_scale` physical pixels, so every CSS-px geometry
        /// handshake with the UI (chrome strip height, bounded popup
        /// slice, edge hit-testing) must account for it. Without this,
        /// Large/Very large clipped the toolbar and popup slices while
        /// Small left a transparent gap below the strip.
        fn ui_zoom(&self) -> f64 {
            match self.snapshot.profile.font_size.as_str() {
                "very_small" => 0.8,
                "small" => 0.9,
                "large" => 1.15,
                "very_large" => 1.3,
                _ => 1.0,
            }
        }

        /// Give a WebView2 surface its physical pixel rectangle.
        ///
        /// wry hands the *same* number to the WebView2 controller and
        /// to the child window, but the two live in different units:
        /// the controller rect is CSS pixels (WebView2 multiplies it
        /// by the device scale factor when it rasterises), while the
        /// child window is sized in physical pixels. Passing the
        /// physical size to both makes a 200% display lay the page out
        /// at twice its size and crop it (the rest of the window stays
        /// unpainted grey), while passing the device-independent size
        /// to both leaves the surface too small.
        ///
        /// So: the controller gets the device-independent (CSS) size —
        /// which is what makes Chrome show the same layout on every
        /// monitor — and the child window is put back to the full
        /// physical size afterwards.
        /// The bounds to hand wry for a physical pixel rectangle.
        ///
        /// wry multiplies what it gets with the child window's DPI, so
        /// the controller rect (which WebView2 counts in CSS pixels)
        /// has to be divided by the scale factor twice.
        fn phys_rect_to_wry(&self, rect: (i32, i32, i32, i32)) -> Rect {
            let dsf = self.bound_factor().max(0.01);
            let (x, y, w, h) = rect;
            Rect {
                position: LogicalPosition::new(x as f64 / dsf, y as f64 / dsf).into(),
                size: LogicalSize::new(
                    (w as f64 / dsf).max(1.0),
                    (h as f64 / dsf).max(1.0),
                )
                .into(),
            }
        }

        /// Factor wry uses to turn the logical bounds we hand it into
        /// physical pixels: the DPI of the WebView2 child windows.
        /// They follow the monitor the browser window is on, so this is
        /// the authoritative "how big is one CSS pixel" value for the
        /// surfaces.
        fn bound_factor(&self) -> f64 {
            let (cached, at_ms) = self.bound_cache.get();
            let now = unix_now_ms();
            if cached > 0.0 && now.saturating_sub(at_ms) < 1000 {
                return cached;
            }
            let v = webview_child_dpi(self.window_hwnd())
                .map(|d| d as f64 / 96.0)
                .unwrap_or_else(|| self.scale.max(0.5));
            self.bound_cache.set((v, now));
            v
        }

        /// Layout of the two surfaces in *physical* pixels:
        /// (UI strip, page area, whole window).
        ///
        /// Everything is computed from the physical window size, so the
        /// surfaces end up exactly as large as the window no matter
        /// which monitor it is on. Chrome's chrome strip is measured in
        /// CSS pixels of the UI surface, which are `scale` physical
        /// pixels each.
        fn surface_layout(&self) -> ((i32, i32, i32, i32), (i32, i32, i32, i32), (i32, i32, i32, i32)) {
            let phys_w = self.phys_w.max(1) as i32;
            let phys_h = self.phys_h.max(1) as i32;
            let chrome_phys = ((self.chrome_height() as f64 * self.scale * self.ui_zoom()).round() as i32)
                .min(phys_h)
                .max(0);
            let page_h = (phys_h - chrome_phys).max(1);
            let ui = (0, 0, phys_w, chrome_phys.max(1));
            let page = (0, chrome_phys, phys_w, page_h);
            let full = (0, 0, phys_w, phys_h);
            (ui, page, full)
        }

        /// Re-derive the surface geometry from the window's *current*
        /// physical size and DPI scale and re-apply it to every
        /// WebView2 surface. Returns true when something changed.
        ///
        /// The browser window can be resized, maximised or dragged to
        /// another monitor at any time, and the events tao delivers for
        /// that are not reliable: a resize can arrive carrying the
        /// *previous* monitor's scale factor, and a DPI change is only
        /// reported to the top-level window (never to the WebView2
        /// children). Treating the physical window size as the source
        /// of truth and re-applying it whenever it differs is what
        /// keeps the page surface exactly as large as the window —
        /// otherwise the page renders magnified inside a stale surface
        /// and the rest of the window stays unpainted grey.
        fn sync_geometry(&mut self) -> bool {
            set_phase(PHASE_GEOM);
            let scale = self.window.scale_factor();
            let size = self.window.inner_size();
            let (pw, ph) = (size.width.max(1), size.height.max(1));
            // A minimized window reports a tiny placeholder size
            // (288x35 at 200%); adopting it as the real size collapsed
            // the whole browser. Ignore geometry while minimized and
            // ignore absurd sizes outright — the next real resize
            // event re-syncs from the true size.
            if self.window.is_minimized() || pw < 100 || ph < 100 {
                return false;
            }
            let prev_scale = self.scale;
            let scale_changed = (scale - self.scale).abs() > 0.001;
            let size_changed = pw != self.phys_w || ph != self.phys_h;
            // The WebView2 children report their own DPI, and it can
            // change (a monitor with a different scale) without the
            // window itself reporting a resize.
            let bound = self.bound_factor();
            let bound_changed = (bound - self.bound_scale).abs() > 0.001;
            // Drift enumeration (child rects + visibility probes per
            // surface) only matters when nothing else changed: on
            // the drag-resize path this runs per Resized event, and
            // a real size/scale change layouts regardless.
            let is_drift = if !scale_changed && !size_changed && !bound_changed {
                self.surfaces_drifted()
            } else {
                false
            };
            if !scale_changed && !size_changed && !bound_changed && !is_drift {
                return false;
            }
            if is_drift && !scale_changed && !size_changed && !bound_changed {
                // Drift-only layouts capped at 2s spacing: when wry's
                // parent subclass keeps resetting a surface after our
                // pass, fighting it on every 500ms tick is a perpetual
                // layout/repaint storm (reads as frozen/janky). Real
                // geometry changes still layout immediately; drift
                // heals within the cap window.
                let now_ms = unix_now_ms();
                if now_ms.saturating_sub(self.last_drift_layout_ms) < 2000 {
                    return false;
                }
                self.last_drift_layout_ms = now_ms;
            }
            self.bound_scale = bound;
            let old_logical = (self.width, self.height);
            self.scale = scale;
            self.phys_w = pw;
            self.phys_h = ph;
            self.width = ((pw as f64 / scale).round().max(1.0)) as u32;
            self.height = ((ph as f64 / scale).round().max(1.0)) as u32;
            if scale_changed {
                // The WebView2 children never see WM_DPICHANGED (the
                // system only sends it to the top-level window), so
                // they would keep rasterising with the old device
                // scale factor.
                notify_dpi_change(self.window_hwnd(), (scale * 96.0).round() as u32);
                // The surfaces are laid out in physical pixels, so the
                // monitor scale has to be applied as a zoom to get the
                // device-independent layout Chrome shows.
                self.apply_ui_zoom();
                self.apply_page_zooms();
                // A DPI change makes the system suggest a new *physical*
                // rect, which changes the window's logical size (the
                // window would jump in size when dragged to a monitor
                // with a different scale). Chrome keeps the logical
                // size across monitors, so do the same.
                // Only "restore" when the size change is explained by
                // the scale change alone (new logical is old logical
                // times old scale / new scale) and the old size is
                // sane; a genuine user resize or a transient bogus
                // reading must never be overwritten.
                let expect = prev_scale / scale;
                let ratio_ok = expect > 0.0
                    && old_logical.0 >= 640
                    && old_logical.1 >= 420
                    && ((self.width as f64 / old_logical.0 as f64 - expect).abs()
                        < 0.1 * expect)
                    && ((self.height as f64 / old_logical.1 as f64 - expect).abs()
                        < 0.1 * expect);
                if ratio_ok
                    && (self.width != old_logical.0 || self.height != old_logical.1)
                    && !self.window.is_maximized()
                    && self.window.fullscreen().is_none()
                {
                    debug_log(&format!(
                        "restore logical size {}x{} (was {}x{})",
                        old_logical.0, old_logical.1, self.width, self.height
                    ));
                    let _ = self.window.set_inner_size(LogicalSize::new(
                        old_logical.0 as f64,
                        old_logical.1 as f64,
                    ));
                    let size = self.window.inner_size();
                    if size.width >= 100 && size.height >= 100 {
                        self.phys_w = size.width;
                        self.phys_h = size.height;
                        self.width = ((self.phys_w as f64 / scale).round().max(1.0)) as u32;
                        self.height = ((self.phys_h as f64 / scale).round().max(1.0)) as u32;
                    }
                }
            }
            debug_log(&format!(
                "geometry physical={}x{} scale={scale} logical={}x{}",
                self.phys_w, self.phys_h, self.width, self.height
            ));
            self.layout();
            true
        }

        /// True when a visible surface's actual child-window rect
        /// differs from what layout() would set.
        ///
        /// wry installs a parent-window subclass that resets a
        /// controller to full-window bounds on WM_SIZE, and that
        /// message can arrive *after* our own layout pass with no
        /// further Resize event following — leaving the page surface
        /// stretched over the whole window (chrome strip intact,
        /// page covering it in the controller but clipped by the
        /// strip window). Comparing the real rects is the only
        /// reliable detector; the watchdog then re-applies layout.
        fn surfaces_drifted(&self) -> bool {
            fn drifted(
                hwnd: Option<isize>,
                parent: isize,
                expected: (i32, i32, i32, i32),
            ) -> bool {
                let Some(hwnd) = hwnd else { return false };
                let Some((x, y, w, h)) = child_client_rect(hwnd, parent) else {
                    return false;
                };
                (x - expected.0).abs() > 2
                    || (y - expected.1).abs() > 2
                    || (w - expected.2).abs() > 2
                    || (h - expected.3).abs() > 2
            }
            let (ui_rect, page_rect, full_rect) = self.surface_layout();
            let fs_active = self.fullscreen_tab == Some(self.active_id);
            let active_internal = self
                .active_tab()
                .map(|t| t.internal.is_some())
                .unwrap_or(false);
            let parent = self.window_hwnd();
            let dsf = self.bound_factor().max(0.01);
            // Visibility is part of drift: rects can be perfect
            // while a surface is invisibly parked (failed
            // set_visible during activation churn). The GeomTick
            // watchdog must treat that as drift so layout retries.
            if !fs_active {
                if let Some(ui) = &self.ui {
                    if !ui.is_visible() {
                        return true;
                    }
                }
            }
            if let Some(tab) = self.active_tab() {
                if tab.internal.is_none() && tab.webview.is_some() {
                    if let Some(wv) = &tab.webview {
                        if !wv.is_visible() {
                            return true;
                        }
                    }
                }
            }
            // The UI surface now always occupies the whole client area;
            // its visible/hit-testable shape is the Win32 window region
            // (strip + overlays, or full window on internal pages).
            let _ = (ui_rect, active_internal, dsf);
            if drifted(self.ui_hwnd, parent, full_rect) {
                return true;
            }
            if let Some(tab) = self.active_tab() {
                if tab.internal.is_none() && tab.webview.is_some() {
                    let expected = if fs_active { full_rect } else { page_rect };
                    if drifted(tab.hwnd, parent, expected) {
                        return true;
                    }
                }
            }
            false
        }

        /// Dismiss any open chrome popup (menu/suggestions/find bar)
        /// and collapse the expanded UI layer. Called on tab
        /// create/activate/close: popup state must not outlive its
        /// tab, or the transparent full-window UI surface keeps
        /// eating page clicks (phantom clicks).
        fn dismiss_ui_popups(&mut self) {
            let was_expanded = self.ui_expanded;
            if was_expanded {
                self.set_ui_expanded(false, 0.0);
            }
            // Only run the UI-side close when a popup could have been
            // open. Doing this evaluate on every tab activation added
            // an extra UI round-trip right in the middle of the switch.
            if was_expanded {
                if let Some(ui) = &self.ui {
                    let _ = ui.evaluate_script(
                        "window.__chromeUi && window.__chromeUi.closeAllPopups && window.__chromeUi.closeAllPopups()",
                    );
                }
            }
        }

        /// Compute the UI child's desired Win32 window region. The UI
        /// surface is permanently full-window and never resized for
        /// popups/internal pages; this region is the only thing that
        /// changes visibility/hit-testing:
        ///   - fullscreen: None (UI is hidden)
        ///   - internal page awaiting first paint: chrome strip only
        ///     (outgoing web page stays visible below it until the UI
        ///     confirms the internal DOM was painted)
        ///   - internal page ready: whole client area
        ///   - web page: chrome strip + each visible popup rectangle
        ///     (so outside popup areas the opaque UI surface is clipped
        ///     away and cannot cover or flicker over the page).
        fn ui_region_plan(
            &self,
            fs_active: bool,
            active_internal: bool,
            ui_rect: (i32, i32, i32, i32),
            full_rect: (i32, i32, i32, i32),
            dsf: f64,
        ) -> Option<(String, Vec<(i32, i32, i32, i32)>)> {
            if fs_active {
                return None;
            }
            let (w, h) = (full_rect.2.max(1), full_rect.3.max(1));
            let strip_h = ui_rect.3.clamp(1, h);
            if active_internal {
                if self.internal_reveal_pending == Some(self.active_id) {
                    return Some((
                        format!("strip-pending:{w}x{strip_h}"),
                        vec![(0, 0, w, strip_h)],
                    ));
                }
                return Some((format!("full:{w}x{h}"), vec![(0, 0, w, h)]));
            }
            if self.web_shrink_pending && unix_now_ms() < self.web_shrink_at_ms {
                // Internal -> web: keep the UI full-window over the page
                // while the web page paints behind it, then shrink.
                return Some((format!("full-hold:{w}x{h}"), vec![(0, 0, w, h)]));
            }
            let mut overlays: Vec<(i32, i32, i32, i32)> = Vec::new();
            let scale = dsf.max(0.01) * self.ui_zoom().max(0.1);
            for &(rx, ry, rw, rh) in &self.ui_overlay_rects_css {
                if !rx.is_finite() || !ry.is_finite() || !rw.is_finite() || !rh.is_finite() {
                    continue;
                }
                if rw <= 0.0 || rh <= 0.0 {
                    continue;
                }
                let l = ((rx * scale).floor() as i32).max(0);
                let t = ((ry * scale).floor() as i32).max(0);
                let r = ((rx + rw) * scale).ceil() as i32;
                let b = ((ry + rh) * scale).ceil() as i32;
                let (l, t, r, b) = (l.min(w), t.min(h), r.min(w), b.min(h));
                if r <= l || b <= t {
                    continue;
                }
                // Entirely inside the strip: the strip already covers it.
                if b <= strip_h {
                    continue;
                }
                overlays.push((l, t, r, b));
            }
            overlays.sort_unstable();
            overlays.dedup();
            let key = if overlays.is_empty() {
                format!("strip:{w}x{strip_h}")
            } else {
                format!("strip:{w}x{strip_h}:{overlays:?}")
            };
            let mut rects = Vec::with_capacity(overlays.len() + 1);
            rects.push((0, 0, w, strip_h));
            rects.extend(overlays);
            Some((key, rects))
        }

        /// Apply the cached window region to the UI child when it changed.
        fn apply_ui_region(&mut self) {
            let fs_active = self.fullscreen_tab == Some(self.active_id);
            if fs_active {
                return;
            }
            let (ui_rect, _, full_rect) = self.surface_layout();
            let active_internal = self
                .active_tab()
                .map(|t| t.internal.is_some())
                .unwrap_or(false);
            let dsf = self.bound_factor().max(0.01);
            let Some((key, rects)) =
                self.ui_region_plan(fs_active, active_internal, ui_rect, full_rect, dsf)
            else {
                return;
            };
            if self.ui_region_key.as_deref() == Some(key.as_str()) {
                return;
            }
            let Some(hwnd) = self.ui_hwnd else { return };
            if set_child_window_region(hwnd, &rects) {
                self.ui_region_key = Some(key);
            }
        }

        /// Legacy expansion entry point: now only updates the popup
        /// bookkeeping and re-clips the permanent UI surface (no
        /// WebView2 bounds change, no transparent full-window overlay).
        fn set_ui_expanded(&mut self, expanded: bool, css_h: f64) {
            if !expanded {
                self.ui_overlay_rects_css.clear();
            }
            let was = self.ui_expanded;
            self.ui_expanded = expanded;
            self.ui_expand_css_h.set(css_h);
            debug_log(if expanded {
                "popup-open: UI region updated"
            } else if was {
                "popup-closed: UI region restored to strip"
            } else {
                "popup-closed: no-op"
            });
            if self.fullscreen_tab == Some(self.active_id) {
                return;
            }
            let reveal_pending = self
                .active_tab()
                .map(|t| t.internal.is_some())
                .unwrap_or(false)
                && self.internal_reveal_pending == Some(self.active_id);
            if !reveal_pending {
                if let Some(h) = self.ui_hwnd {
                    raise_specific_child_to_top(self.window_hwnd(), h);
                }
            }
            self.apply_ui_region();
        }

        /// Popup geometry update from the UI: list of visible overlay
        /// rectangles in CSS pixels (left, top, width, height).
        fn set_ui_popup_region(
            &mut self,
            rects: Vec<(f64, f64, f64, f64)>,
            expanded: bool,
            css_h: f64,
        ) {
            self.ui_overlay_rects_css = rects;
            self.set_ui_expanded(expanded, css_h);
        }

        fn sync_window_bg(&mut self) {
            // The top-level window background is what shows through
            // for a frame while surfaces swap during transitions;
            // keep it matched to the theme so that frame is
            // invisible instead of a white flash on dark Chrome.
            let dark = self.snapshot.profile.dark_theme;
            if dark != self.bg_dark_applied {
                let bg = if dark {
                    (32, 33, 36, 255)
                } else {
                    (255, 255, 255, 255)
                };
                self.window.set_background_color(Some(bg));
                // Existing page webviews: their pre-navigation paint
                // (the in-between frame during a navigation) must
                // follow the theme too, not stay at creation color.
                for tab in &self.tabs {
                    if let Some(wv) = &tab.webview {
                        let _ = wv.set_background_color(bg);
                    }
                }
                if let Some(ui) = &self.ui {
                    let _ = ui.set_background_color(bg);
                }
                self.bg_dark_applied = dark;
            }
        }

        fn layout(&mut self) {
            self.sync_window_bg();
            // Heavy/IO work must not run under LockWindowUpdate
            // (below): the history merge touches disk, and tao
            // fullscreen toggles perform synchronous window
            // operations whose nested resize traffic can wedge a
            // locked pass. Do both first; the locked section then
            // only moves surfaces.
            if self.history_dirty
                && self
                    .active_tab()
                    .map(|t| t.internal.as_deref() == Some("history"))
                    .unwrap_or(false)
            {
                self.refresh_snapshot();
            }
            if self.fullscreen_tab.is_some() && self.fullscreen_tab != Some(self.active_id) {
                self.fullscreen_tab = None;
                self.window.set_fullscreen(None);
            }
            // Freeze painting while surfaces resize/hide in this
            // pass: the area momentarily uncovered between the UI
            // surface resizing and the old page hiding otherwise
            // repaints as a white flash (opening a new tab from a
            // web page). Final states present in one repaint on
            // unlock. layout() has no early returns, so the unlock
            // at the end always runs.
            let lock_hwnd = self.window_hwnd() as *mut std::ffi::c_void;
            let locked = unsafe { LockWindowUpdate(lock_hwnd) } != 0;
            set_phase(PHASE_LAYOUT);
            // The unlock is guaranteed even if the body panics: a
            // skipped unlock leaves painting locked forever (window
            // looks frozen). catch_unwind, unlock, then resume.
            let layout_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.layout_body();
            }));
            if locked {
                unsafe { LockWindowUpdate(std::ptr::null_mut()) };
            }
            if let Err(e) = layout_result {
                std::panic::resume_unwind(e);
            }
        }

        fn layout_body(&mut self) {
            // History refresh and fullscreen-exit run in layout()
            // BEFORE the painting lock (disk IO / synchronous
            // window ops must not happen under LockWindowUpdate).
            self.recompute_bookmark_bar();
            let (_ui_rect, page_rect, full_rect) = self.surface_layout();
            let fs_active = self.fullscreen_tab == Some(self.active_id);
            let active_internal = self
                .active_tab()
                .map(|t| t.internal.is_some())
                .unwrap_or(false);
            let parent = self.window_hwnd();
            let dsf = self.bound_factor().max(0.01);
            let ui_vis = self.ui.as_ref().map(|u| u.is_visible()).unwrap_or(false);
            let now_ms = unix_now_ms();
            let probe_hidden = now_ms.saturating_sub(self.hidden_probe_ms.get()) >= 250;
            if probe_hidden {
                self.hidden_probe_ms.set(now_ms);
            }
            // Track active web page changes: keep the outgoing page
            // visible behind the incoming one for a short grace window.
            // WebView2 controller visibility/paint is asynchronous, so
            // hiding the old surface in the same UI call as showing the
            // new one could still present a frame with neither page
            // painted (window background flash).
            let active_web_id = if active_internal {
                None
            } else {
                Some(self.active_id)
            };
            if let Some(new_id) = active_web_id {
                if self.last_active_web != Some(new_id) {
                    let valid_web = |id: u64| {
                        id != new_id
                            && self.tabs.iter().any(|t| {
                                t.id == id
                                    && t.internal.is_none()
                                    && t.webview.is_some()
                                    && t.hwnd.is_some()
                            })
                    };
                    // If an outgoing cover is still held (rapid switches),
                    // keep that visible page as the cover: it is what the
                    // user currently sees on top, while the newest page
                    // paints behind it. Otherwise cover with the tab that
                    // was active until this switch.
                    let cover = self
                        .outgoing_keep_id
                        .filter(|id| valid_web(*id))
                        .or_else(|| self.last_active_web.filter(|id| valid_web(*id)));
                    if let Some(prev_id) = cover {
                        let grace_ms: u64 = if !self.local.hw_accel.unwrap_or(true) {
                            320
                        } else {
                            220
                        };
                        self.outgoing_keep_id = Some(prev_id);
                        self.outgoing_keep_until_ms = now_ms.saturating_add(grace_ms);
                        let proxy = self.proxy.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(grace_ms + 25));
                            let _ = proxy.send_event(UserEvent::SweepSurfaces);
                        });
                    }
                    self.last_active_web = Some(new_id);
                }
            } else {
                self.last_active_web = None;
                self.outgoing_keep_id = None;
            }
            // Internal -> web reveals immediately when the region shrinks
            // (the active page is inserted/shown in phase A first). Holding
            // the full-window UI here just paused the page's painting, so
            // no hold is used.
            self.web_shrink_pending = false;
            self.prev_active_internal = active_internal;
            let cover_hwnd = self.outgoing_keep_id.and_then(|cid| {
                if cid != self.active_id && now_ms < self.outgoing_keep_until_ms {
                    self.tabs
                        .iter()
                        .find(|t| t.id == cid)
                        .and_then(|t| t.hwnd)
                } else {
                    None
                }
            });
            // UI surface: permanently full-window (never resized for
            // popups/internal pages). Only visibility and the Win32
            // window region change. Region is applied at the end of
            // layout so internal->web reveals the already-shown page
            // when the region shrinks, and web->internal expands the
            // region only after the internal DOM was painted/acked.
            if let Some(ui) = &self.ui {
                if fs_active {
                    let was_expanded = self.ui_expanded;
                    self.ui_expanded = false;
                    self.ui_overlay_rects_css.clear();
                    if was_expanded {
                        let _ = ui.evaluate_script(
                            "window.__chromeUi && window.__chromeUi.onPopupCollapsed && window.__chromeUi.onPopupCollapsed()",
                        );
                    }
                    if self.ui_applied_visible != Some(false) || ui_vis {
                        if ui.set_visible(false).is_ok() {
                            self.ui_applied_visible = Some(false);
                        }
                    }
                } else {
                    if self.ui_applied_visible != Some(true) || !ui_vis {
                        if ui.set_visible(true).is_ok() {
                            self.ui_applied_visible = Some(true);
                        }
                    }
                }
                if surface_needs_apply(self.ui_hwnd, parent, full_rect, self.ui_applied_rect, self.ui_applied_dsf, dsf) {
                    apply_surface_rect(ui, self.ui_hwnd, full_rect, dsf);
                    self.ui_applied_rect = Some(full_rect);
                    self.ui_applied_dsf = dsf;
                }
            }
            // Phase A: make the active page visible FIRST and insert it
            // directly below the always-on-top UI child, while the
            // outgoing page is still visible underneath. Previously the
            // outgoing page was hidden before the incoming one was
            // shown, which let a software-composited frame expose the
            // window background (dark/white flash) on every tab click.
            // Only touch z-order when the active page is not already
            // directly below the UI child (steady-state layout = no-op).
            for tab in self.tabs.iter_mut() {
                if let Some(wv) = &tab.webview {
                    let active_web = tab.id == self.active_id && tab.internal.is_none();
                    if !active_web {
                        continue;
                    }
                    let desired = if fs_active { full_rect } else { page_rect };
                    if surface_needs_apply(tab.hwnd, parent, desired, tab.applied_rect, tab.applied_dsf, dsf) {
                        apply_surface_rect(wv, tab.hwnd, desired, dsf);
                        tab.applied_rect = Some(desired);
                        tab.applied_dsf = dsf;
                    }
                    let was_hidden = tab.applied_visible != Some(true) || !wv.is_visible();
                    if was_hidden {
                        if wv.set_visible(true).is_ok() {
                            tab.applied_visible = Some(true);
                        }
                    }
                    if let Some(h) = tab.hwnd {
                        // While an outgoing cover is held, insert the new
                        // active page BELOW that already-painted page so it
                        // can paint hidden behind it (its blank first frame
                        // is never shown). Once the cover is swept, the
                        // active page is inserted directly below the UI
                        // child, above the still-visible old page, and only
                        // then is the old page hidden.
                        let anchor = cover_hwnd.or(self.ui_hwnd);
                        let already_below_ui = unsafe {
                            let parent_h = parent as *mut std::ffi::c_void;
                            let h_h = h as *mut std::ffi::c_void;
                            if let Some(cov) = cover_hwnd {
                                GetWindow(cov as *mut std::ffi::c_void, 2) == h_h
                            } else if let Some(ui) = self.ui_hwnd {
                                let ui_h = ui as *mut std::ffi::c_void;
                                GetWindow(parent_h, 5) == ui_h && GetWindow(ui_h, 2) == h_h
                            } else {
                                GetWindow(parent_h, 5) == h_h
                            }
                        };
                        if !already_below_ui {
                            unsafe {
                                SetWindowPos(
                                    h as *mut std::ffi::c_void,
                                    anchor
                                        .map(|a| a as *mut std::ffi::c_void)
                                        .unwrap_or(std::ptr::null_mut()),
                                    0,
                                    0,
                                    0,
                                    0,
                                    0x0001 | 0x0002 | 0x0010 | 0x0200,
                                );
                            }
                        }
                    }
                }
            }
            // Phase B: keep backdrop/prewarm surfaces alive, hide every
            // other inactive page. Hiding the outgoing page here happens
            // only after the incoming active page is already visible
            // above it, so no frame ever has zero page surfaces shown.
            for tab in self.tabs.iter_mut() {
                if let Some(wv) = &tab.webview {
                    let active_web = tab.id == self.active_id && tab.internal.is_none();
                    if active_web {
                        continue;
                    }
                    let keep_backdrop = active_internal && self.internal_backdrop == Some(tab.id);
                    let keep_prewarm = self.prewarm_id == Some(tab.id);
                    let keep_grace = self.outgoing_keep_id == Some(tab.id)
                        && now_ms < self.outgoing_keep_until_ms;
                    if keep_backdrop || keep_prewarm || keep_grace {
                        let desired = if fs_active { full_rect } else { page_rect };
                        if surface_needs_apply(tab.hwnd, parent, desired, tab.applied_rect, tab.applied_dsf, dsf) {
                            apply_surface_rect(wv, tab.hwnd, desired, dsf);
                            tab.applied_rect = Some(desired);
                            tab.applied_dsf = dsf;
                        }
                        if tab.applied_visible != Some(true) || !wv.is_visible() {
                            if wv.set_visible(true).is_ok() {
                                tab.applied_visible = Some(true);
                            }
                        }
                        continue;
                    }
                    if (tab.applied_visible != Some(false) || probe_hidden)
                        && (tab.applied_visible != Some(false) || wv.is_visible())
                    {
                        if wv.set_visible(false).is_ok() {
                            tab.applied_visible = Some(false);
                        }
                    }
                    // Hidden background surfaces are resized lazily when
                    // activated/prewarmed (resizing N hidden WebView2s on
                    // every drag tick caused resize stutter).
                }
            }
            if !fs_active {
                // UI is always the topmost child; its window region clips
                // it to the strip + open overlays (or full window on a
                // ready internal page), so it never covers the page
                // outside those areas. While web->internal is pending the
                // region stays at strip height and the outgoing web page
                // (backdrop) remains visible full-size until the delayed
                // reveal expands the region once the internal DOM has
                // actually painted.
                let reveal_pending = active_internal
                    && self.internal_reveal_pending == Some(self.active_id);
                let pending_backdrop_hwnd = if reveal_pending {
                    let from_tabs = self.internal_backdrop.and_then(|bid| {
                        self.tabs
                            .iter()
                            .find(|t| t.id == bid)
                            .and_then(|t| t.hwnd)
                    });
                    from_tabs.or_else(|| {
                        self.internal_backdrop_retired
                            .as_ref()
                            .and_then(|(_, h)| *h)
                    })
                } else {
                    None
                };
                if let Some(bh) = pending_backdrop_hwnd {
                    // Keep the outgoing page ABOVE the full-window UI
                    // child (UI is clipped to the strip) while the
                    // internal page paints: a background WebView2 that
                    // becomes geometrically covered by a topmost
                    // full-window sibling can be occlusion-culled and
                    // blank out, which was the dark flash during the wait.
                    unsafe {
                        SetWindowPos(
                            bh as *mut std::ffi::c_void,
                            std::ptr::null_mut(),
                            0,
                            0,
                            0,
                            0,
                            0x0001 | 0x0002 | 0x0010 | 0x0200,
                        );
                    }
                } else if let Some(h) = self.ui_hwnd {
                    raise_specific_child_to_top(parent, h);
                }
                self.apply_ui_region();
            }
            self.prewarm_id = None;
        }

        fn push_state(&self) {
            if self.web_shrink_pending
                && !self
                    .active_tab()
                    .map(|t| t.internal.is_some())
                    .unwrap_or(false)
            {
                self.state_push_deferred.set(true);
                return;
            }
            self.state_push_deferred.set(false);
            let Some(ui) = &self.ui else { return };
            let tabs: Vec<Value> = self
                .tabs
                .iter()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "title": t.title,
                        "url": t.url,
                        "loading": t.loading,
                        "can_back": t.hist_index.map(|i| i > 0).unwrap_or(false),
                        "can_forward": t.hist_index.map(|i| i + 1 < t.history.len()).unwrap_or(false),
                        // Back/forward flyout (right-click or long-
                        // press the nav buttons, like Chrome). Full
                        // arrays ride both push kinds: light pushes
                        // replace S.tabs wholesale anyway.
                        "history": t.history,
                        "hist_index": t.hist_index,
                        "internal": t.internal,
                        "zoom": t.zoom,
                        "pinned": t.pinned,
                        "audible": t.audible,
                        "muted": t.muted,
                        "incognito": t.incognito,
                        "discarded": t.webview.is_none()
                            && t.internal.is_none()
                            && !t.url.is_empty()
                            && self.ext_recreate_pending.is_none(),
                    })
                })
                .collect();
            let tabs_json = json!(tabs).to_string();
            let downloads_json =
                serde_json::to_string(&self.downloads).unwrap_or_default();
            // Recently-closed entries for the UI (Chrome's History
            // menu / tab search / History page): newest first, index
            // 0 = Ctrl+Shift+T target. Each entry groups tabs closed
            // together (a single tab, or a whole previous session).
            let closed_groups = self.closed_entries_newest_first();
            let closed_entry_count = closed_groups.len();
            let closed_entries: Vec<Value> = closed_groups
                .iter()
                .take(12)
                .map(|entry| {
                    let tabs: Vec<Value> = entry
                        .iter()
                        .map(|c| {
                            json!({
                                "url": c.url,
                                "title": c.title,
                                "internal": c.internal,
                                "active": c.active,
                            })
                        })
                        .collect();
                    json!({
                        "group": entry[0].group,
                        "session": entry.iter().any(|c| c.session),
                        "count": entry.len(),
                        "tabs": tabs,
                    })
                })
                .collect();
            let closed_json = serde_json::to_string(&closed_entries).unwrap_or_default();
            // Skip redundant pushes entirely: during page loads the
            // same state is pushed many times a second, and every
            // push used to rebuild the whole UI DOM (visible flicker).
            let sig = format!(
                "{}|{}|{}|{}|{}|{}|{}|{}|{}",
                self.snapshot_version,
                tabs_json,
                self.active_id,
                self.bookmark_bar_visible,
                self.window.is_maximized(),
                downloads_json,
                self.find_status,
                closed_json,
                closed_entry_count
            );
            {
                let mut last = self.last_push_sig.borrow_mut();
                if *last == sig {
                    return;
                }
                *last = sig;
            }
            // Light vs full pushes: the heavy snapshot fields
            // (history/bookmarks/extensions — up to ~1500 history
            // entries) only change when snapshot_version bumps, but
            // navigation/title/loading ticks push many times per
            // page load. Re-serializing + re-parsing the full
            // snapshot on every tick janked the UI thread (visible
            // stutter during loads). Light pushes carry only the
            // volatile fields; the UI merges them into its existing
            // state (see onState in app.js).
            let value: Value = if self.snapshot_version != self.last_sent_snap_ver.get() {
                let mut value =
                    serde_json::to_value(&self.snapshot).unwrap_or_else(|_| json!({}));
                let Some(obj) = value.as_object_mut() else { return };
                obj.insert(
                    "tabs".into(),
                    serde_json::from_str(&tabs_json).unwrap_or_else(|_| json!([])),
                );
                obj.insert("activeTabId".into(), json!(self.active_id));
                obj.insert("maximized".into(), json!(self.window.is_maximized()));
                obj.insert("bookmarkBarVisible".into(), json!(self.bookmark_bar_visible));
                obj.insert("closedEntries".into(), json!(closed_entries));
                obj.insert("closedCount".into(), json!(closed_entry_count));
                obj.insert("findStatus".into(), json!(self.find_status));
                obj.insert("downloads".into(), json!(self.downloads));
                // Cap the history shipped to the UI: serializing the full
                // merged history (potentially 10k+ entries) into every
                // state push made each navigation/tab change cost MBs of
                // JSON churn in the UI webview. The History page works
                // from the most recent 1500 (history_total when capped).
                if let Some(Value::Array(h)) = obj.get_mut("history") {
                    let total = h.len();
                    if total > 1500 {
                        h.truncate(1500);
                        obj.insert("history_total".into(), json!(total));
                    }
                }
                obj.insert("appVersion".into(), json!(env!("CARGO_PKG_VERSION")));
                obj.insert("snapVer".into(), json!(self.snapshot_version));
                value
            } else {
                json!({
                    "tabs": serde_json::from_str::<Value>(&tabs_json).unwrap_or_else(|_| json!([])),
                    "activeTabId": self.active_id,
                    "maximized": self.window.is_maximized(),
                    "bookmarkBarVisible": self.bookmark_bar_visible,
                    "closedEntries": closed_entries,
                    "closedCount": closed_entry_count,
                    "findStatus": self.find_status,
                    "downloads": self.downloads,
                    "appVersion": env!("CARGO_PKG_VERSION"),
                    "_light": true,
                    "snapVer": self.snapshot_version,
                })
            };
            self.update_smtc();
            self.last_sent_snap_ver.set(self.snapshot_version);
            let script = format!(
                "window.__chrome && window.__chrome.onState({});",
                value.to_string()
            );
            set_phase(PHASE_PUSH);
            let _ = ui.evaluate_script(&script);
        }

        fn refresh_snapshot(&mut self) {
            self.sync_window_bg();
            // Merge-only: the expensive Chrome-side build (History DB
            // copy/parse) lives in the cached base snapshot, refreshed
            // by the sync thread. This runs on the UI thread for every
            // preference edit, so it must stay cheap (no file I/O).
            self.snapshot =
                profile_sync::merge_local_snapshot(&self.base_snapshot, &self.local);
            self.history_dirty = false;
            self.snapshot_version += 1;
            self.recompute_bookmark_bar();
        }

        fn window_hwnd(&self) -> isize {
            use tao::platform::windows::WindowExtWindows;
            self.window.hwnd()
        }

        /// Register the main window with SMTC so hardware media
        /// keys and the Windows media overlay control playback,
        /// like Chrome. Best-effort: any failure just leaves media
        /// keys unhandled.
        fn init_smtc(&mut self) {
            use windows::core::factory;
            use windows::Media::{
                SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs,
            };
            use windows::Win32::Foundation::HWND;
            use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
            let hwnd = HWND(self.window_hwnd() as *mut std::ffi::c_void);
            let register = (|| -> windows_core::Result<SystemMediaTransportControls> {
                let interop: ISystemMediaTransportControlsInterop =
                    factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>()?;
                let controls: SystemMediaTransportControls =
                    unsafe { interop.GetForWindow(hwnd)? };
                controls.SetIsPlayEnabled(true)?;
                controls.SetIsPauseEnabled(true)?;
                let proxy = self.proxy.clone();
                controls.ButtonPressed(&windows::Foundation::TypedEventHandler::<
                    SystemMediaTransportControls,
                    SystemMediaTransportControlsButtonPressedEventArgs,
                >::new(move |_, _args| {
                    let _ = proxy.send_event(UserEvent::MediaToggle);
                    Ok(())
                }))?;
                Ok(controls)
            })();
            match register {
                Ok(controls) => {
                    popup_log("smtc registered (media keys enabled)");
                    self.smtc = Some(controls);
                }
                Err(e) => {
                    popup_log(&format!("smtc registration failed: {e}"));
                }
            }
        }

        /// Mirror audible state + active title into SMTC so the
        /// media overlay shows the right track and play state.
        /// Runs on every state push; setters fire only on change.
        fn update_smtc(&self) {
            let Some(controls) = &self.smtc else { return };
            let any_audible = self.tabs.iter().any(|t| t.audible);
            let title = self
                .active_tab()
                .map(|t| t.title.clone())
                .unwrap_or_default();
            {
                let mut last = self.smtc_last.borrow_mut();
                if last.as_ref() == Some(&(any_audible, title.clone())) {
                    return;
                }
                *last = Some((any_audible, title.clone()));
            }
            use windows::Media::MediaPlaybackStatus;
            let _ = controls.SetPlaybackStatus(if any_audible {
                MediaPlaybackStatus::Playing
            } else {
                MediaPlaybackStatus::Paused
            });
            if let Ok(updater) = controls.DisplayUpdater() {
                if let Ok(props) = updater.MusicProperties() {
                    let _ = props.SetTitle(&windows_core::HSTRING::from(title.as_str()));
                    let _ = props.SetArtist(&windows_core::HSTRING::from("Google Chrome Rust"));
                }
                let _ = updater.Update();
            }
        }

        /// Play/pause toggle from SMTC: pause the first playing
        /// medium in the active tab (else any audible tab), else
        /// play the first paused medium with a source.
        fn toggle_media(&self) {
            const TOGGLE_MEDIA_SCRIPT: &str = "(()=>{const els=[...document.querySelectorAll('video,audio')].filter(e=>!e.ended&&(e.currentSrc||e.src||e.srcObject));const playing=els.find(e=>!e.paused&&!e.muted);if(playing){playing.pause();return;}const p=els.find(e=>e.paused&&(e.currentSrc||e.src||e.srcObject));if(p){p.play().catch(()=>{});}})()";
            let target = self
                .active_tab()
                .and_then(|t| t.webview.as_ref())
                .or_else(|| {
                    self.tabs
                        .iter()
                        .find(|t| t.audible)
                        .and_then(|t| t.webview.as_ref())
                });
            if let Some(wv) = target {
                let _ = wv.evaluate_script(TOGGLE_MEDIA_SCRIPT);
            }
        }

        fn sync_dl_prefs(&self) {
            if let Ok(mut g) = self.dl_prefs.write() {
                *g = (
                    self.local
                        .download_dir
                        .as_ref()
                        .filter(|s| !s.is_empty())
                        .map(|s| PathBuf::from(s)),
                    self.local.ask_where_download,
                );
            }
        }

        fn apply_ui_zoom(&mut self) {
            let total = self.ui_zoom();
            if (total - self.ui_zoom_applied).abs() < f64::EPSILON {
                return;
            }
            if let Some(ui) = &self.ui {
                let _ = ui.zoom(total);
                self.ui_zoom_applied = total;
            }
        }

        /// Effective zoom of a page surface.
        fn page_zoom(&self, user_zoom: f64) -> f64 {
            user_zoom
        }

        /// Re-apply the zoom to every page surface (after a zoom
        /// change).
        fn apply_page_zooms(&mut self) {
            for tab in self.tabs.iter() {
                if let Some(wv) = &tab.webview {
                    let _ = wv.zoom(tab.zoom);
                }
            }
        }

        fn save_and_refresh(&mut self) {
            if let Err(e) = profile_sync::save_local_state(&self.local) {
                eprintln!("warning: {e}");
            } else {
                self.session_dirty = false;
            }
            self.refresh_snapshot();
            self.apply_ui_zoom();
            self.layout();
            self.push_state();
        }

        /// Persist the current tab list into the local overlay state so
        /// the next launch restores the session (Chrome-like).
        fn capture_window_placement(&mut self) {
            // Never persist the minimized placeholder size or a
            // fullscreen/borderless rect as the normal window placement.
            if self.window.is_minimized() || self.window.fullscreen().is_some() {
                return;
            }
            let maximized = self.window.is_maximized();
            if maximized != self.win_maximized_cached {
                self.win_maximized_cached = maximized;
                self.win_dirty = true;
            }
            if !maximized {
                let mut wr = RectI { left: 0, top: 0, right: 0, bottom: 0 };
                if unsafe {
                    GetWindowRect(
                        self.window_hwnd() as *mut std::ffi::c_void,
                        &mut wr as *mut RectI as *mut std::ffi::c_void,
                    ) != 0
                } {
                    let rect = (
                        wr.left,
                        wr.top,
                        wr.right - wr.left,
                        wr.bottom - wr.top,
                    );
                    if rect.2 >= 400 && rect.3 >= 300 && self.win_rect_phys != Some(rect) {
                        self.win_rect_phys = Some(rect);
                        self.win_dirty = true;
                    }
                }
            }
        }

        fn save_window_placement(&mut self) {
            if !self.win_dirty {
                return;
            }
            self.win_dirty = false;
            self.local.window_rect = self.win_rect_phys.map(|r| [r.0, r.1, r.2, r.3]);
            self.local.window_maximized = self.win_maximized_cached;
            if let Err(e) = profile_sync::save_local_state(&self.local) {
                debug_log(&format!("window placement save failed: {e}"));
            }
        }

        /// Mirror the in-memory closed-tab stack into the local
        /// overlay and save it (Chrome's session service keeps
        /// recently-closed tabs/previous sessions restorable
        /// across restarts via Ctrl+Shift+T).
        fn persist_closed_tabs(&mut self) {
            self.local.closed_tabs = self
                .closed_tabs
                .iter()
                .map(|c| profile_sync::ClosedTabState {
                    url: c.url.clone(),
                    title: c.title.clone(),
                    internal: c.internal.clone(),
                    group: c.group,
                    active: c.active,
                    session: c.session,
                    pinned: c.pinned,
                    zoom: c.zoom,
                })
                .collect();
            if let Err(e) = profile_sync::save_local_state(&self.local) {
                debug_log(&format!("closed-tabs persist failed: {e}"));
            }
        }

        /// Cap the recently-closed stack by ENTRY count without ever
        /// splitting a closed group (a previous session/window must
        /// stay restorable as one exact unit, even with many tabs).
        fn trim_closed_tabs(&mut self, max_entries: usize) {
            loop {
                let mut groups: Vec<u32> = Vec::new();
                for c in self.closed_tabs.iter().rev() {
                    if !groups.contains(&c.group) {
                        groups.push(c.group);
                    }
                }
                if groups.len() <= max_entries {
                    break;
                }
                let oldest = groups[groups.len() - 1];
                self.closed_tabs.retain(|c| c.group != oldest);
            }
        }

        /// Recently-closed entries newest first: each entry is the
        /// tabs sharing one group id (a single closed tab, or a whole
        /// previous session/window restored together like Chrome's
        /// session service). Tabs within a group stay in their
        /// original order.
        fn closed_entries_newest_first(&self) -> Vec<Vec<ClosedTab>> {
            let mut groups: Vec<u32> = Vec::new();
            for c in self.closed_tabs.iter().rev() {
                if !groups.contains(&c.group) {
                    groups.push(c.group);
                }
            }
            groups
                .into_iter()
                .map(|g| {
                    self.closed_tabs
                        .iter()
                        .filter(|c| c.group == g)
                        .cloned()
                        .collect()
                })
                .collect()
        }

        /// Restore the recently-closed ENTRY `from_top` deep in the
        /// list (0 = most recent, Ctrl+Shift+T). An entry is a group
        /// of tabs closed together: a single tab, or all tabs of the
        /// previous session/window, matching Chrome where one
        /// Ctrl+Shift+T brings a closed window's tabs back together.
        fn reopen_closed_at(&mut self, from_top: usize) -> Result<bool, String> {
            let entries = self.closed_entries_newest_first();
            let Some(entry) = entries.get(from_top) else {
                return Ok(false);
            };
            let group = entry[0].group;
            let restoring_session = entry.iter().any(|c| c.session);
            let active_idx = entry
                .iter()
                .position(|c| c.active)
                .unwrap_or(entry.len().saturating_sub(1));
            let to_restore = entry.clone();
            self.closed_tabs.retain(|c| c.group != group);
            self.persist_closed_tabs();
            // Chrome's previous-session restore replaces the untouched
            // startup New Tab instead of stacking restored tabs after
            // it, so the tab strip ends up with EXACTLY the last
            // session's tabs (same count, order and active tab). If the
            // user already opened/navigated tabs, keep them and append.
            let is_blank_newtab = |t: &Tab| {
                !t.incognito
                    && t.url.is_empty()
                    && matches!(t.internal.as_deref(), None | Some("newtab"))
            };
            let blank_ids: Vec<u64> = if restoring_session
                && !self.tabs.is_empty()
                && self.tabs.iter().all(is_blank_newtab)
            {
                self.tabs.iter().map(|t| t.id).collect()
            } else {
                Vec::new()
            };
            let active_pos = active_idx.min(to_restore.len().saturating_sub(1));
            let mut target: Option<u64> = None;
            let mut restored_any = false;
            for (i, closed) in to_restore.iter().enumerate() {
                let is_active = i == active_pos;
                let init = match closed.internal.clone() {
                    Some(kind) => TabInit::Internal(kind),
                    None if !closed.url.is_empty() => {
                        if is_active || closed.pinned {
                            TabInit::Web(closed.url.clone())
                        } else {
                            // Background tabs of a restored group stay
                            // discarded (Chrome lazy-restores window
                            // tabs) and load on first activation.
                            TabInit::WebDeferred(
                                closed.url.clone(),
                                Some(closed.title.clone()).filter(|t| !t.is_empty()),
                            )
                        }
                    }
                    None => TabInit::Internal("newtab".into()),
                };
                if let Ok(id) = self.create_tab_inner(init, !is_active) {
                    restored_any = true;
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                        t.pinned = closed.pinned;
                        if closed.zoom > 0.0 {
                            t.zoom = closed.zoom;
                        }
                        if closed.internal.is_none() && !closed.title.is_empty() {
                            t.title = closed.title.clone();
                        }
                        if let Some(wv) = &t.webview {
                            let _ = wv.zoom(t.zoom);
                        }
                    }
                    if is_active {
                        target = Some(id);
                    }
                }
            }
            if !restored_any {
                return Ok(false);
            }
            // Drop the untouched startup New Tab(s) only after the
            // restored tabs exist, so a failed restore never leaves the
            // window empty.
            for id in &blank_ids {
                if let Some(pos) = self.tabs.iter().position(|t| t.id == *id) {
                    let tab = self.tabs.remove(pos);
                    if let Some(wv) = &tab.webview {
                        retire_surface(wv, tab.hwnd);
                    }
                }
            }
            // Chrome re-activates the tab that was active in the
            // restored window rather than whichever tab happened to
            // load last; flush restored titles/pin/zoom/order to UI
            // and the persisted session.
            if let Some(id) = target.or_else(|| self.tabs.last().map(|t| t.id)) {
                if self.tabs.iter().any(|t| t.id == id) {
                    self.active_id = id;
                    self.revive_tab_if_discarded(id);
                }
            }
            self.dismiss_ui_popups();
            self.layout();
            self.push_state();
            self.persist_session();
            if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                let _ = wv.focus();
            }
            Ok(true)
        }

        /// Wake a background tab's WebView2 controller while keeping its
        /// HWND hidden, so its compositor surface is warm by the time
        /// the user's click activates it. Background tabs otherwise keep
        /// controller IsVisible(false) to avoid rendering every tab at
        /// full speed (huge CPU/GPU cost, especially software rendering).
        fn prewarm_tab(&mut self, id: u64) {
            if id == self.active_id || self.prewarm_id == Some(id) {
                return;
            }
            if let Some(old) = self.prewarm_id.take() {
                self.cool_tab(old);
            }
            let active_is_internal = self
                .tabs
                .iter()
                .find(|t| t.id == self.active_id)
                .map(|t| t.internal.is_some())
                .unwrap_or(false);
            let active_hwnd = self
                .tabs
                .iter()
                .find(|t| t.id == self.active_id)
                .and_then(|t| t.hwnd);
            if active_hwnd.is_none() && !active_is_internal {
                // Nothing to show the target behind; don't leave a
                // controller visible over a hidden HWND.
                return;
            }
            let (_, page_rect, full_rect) = self.surface_layout();
            let fs_active = self.fullscreen_tab == Some(self.active_id);
            let desired = if fs_active { full_rect } else { page_rect };
            let dsf = self.bound_factor().max(0.01);
            let parent = self.window_hwnd();
            let ui_hwnd = self.ui_hwnd;
            let backdrop_hwnd = if active_is_internal && self.internal_reveal_pending.is_some() {
                self.internal_backdrop.and_then(|bid| {
                    self.tabs
                        .iter()
                        .find(|t| t.id == bid)
                        .and_then(|t| t.hwnd)
                })
            } else {
                None
            };
            let mut prewarmed = false;
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                if let (Some(wv), Some(h)) = (&t.webview, t.hwnd) {
                    // Hidden background surfaces may be stale after a
                    // window resize; size before showing so a prewarmed
                    // hover doesn't paint at old bounds.
                    if surface_needs_apply(t.hwnd, parent, desired, t.applied_rect, t.applied_dsf, dsf) {
                        apply_surface_rect(wv, t.hwnd, desired, dsf);
                        t.applied_rect = Some(desired);
                        t.applied_dsf = dsf;
                    }
                    unsafe {
                        let _ = wv.controller().SetIsVisible(true);
                        // Show the target behind the active page (same
                        // bounds, so it is completely covered). A merely
                        // hidden HWND doesn't produce frames; showing it
                        // underneath gives WebView2 a live surface while
                        // the user still sees the outgoing page.
                        if let Some(ah) = active_hwnd {
                            SetWindowPos(
                                h as *mut std::ffi::c_void,
                                ah as *mut std::ffi::c_void,
                                0,
                                0,
                                0,
                                0,
                                0x0001 | 0x0002 | 0x0010 | 0x0040,
                            );
                        } else if active_is_internal {
                            // The active tab is an internal page painted
                            // by the UI surface. On a fully revealed
                            // internal page insert the target directly
                            // *below* the UI child so it can never paint
                            // over the internal page. While a web->internal
                            // reveal is still pending, the UI is clipped to
                            // the strip and the outgoing page is the
                            // backdrop: put the prewarmed target below that
                            // backdrop so it doesn't cover it.
                            let after = backdrop_hwnd
                                .or(ui_hwnd)
                                .unwrap_or(0);
                            SetWindowPos(
                                h as *mut std::ffi::c_void,
                                if after != 0 {
                                    after as *mut std::ffi::c_void
                                } else {
                                    std::ptr::null_mut()
                                },
                                0,
                                0,
                                0,
                                0,
                                0x0001 | 0x0002 | 0x0010 | 0x0040,
                            );
                        }
                    }
                    prewarmed = true;
                }
            }
            if prewarmed {
                self.prewarm_id = Some(id);
            }
        }

        fn cool_tab(&mut self, id: u64) {
            if self.prewarm_id == Some(id) {
                self.prewarm_id = None;
            }
            if id == self.active_id {
                return;
            }
            if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                if let Some(wv) = &t.webview {
                    let _ = wv.set_visible(false);
                }
            }
        }

        /// Release any page surfaces held behind an internal UI page.
        /// A backdrop tab that just became the active web tab is left
        /// visible; everything else is hidden/retired.
        fn clear_internal_backdrop(&mut self) {
            self.internal_reveal_pending = None;
            self.internal_reveal_gen = self.internal_reveal_gen.wrapping_add(1);
            if let Some(id) = self.internal_backdrop.take() {
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                    if t.id != self.active_id || t.internal.is_some() {
                        if let Some(wv) = &t.webview {
                            // Only cache success: a failed hide must be retried
                            // by layout instead of being treated as applied.
                            if wv.set_visible(false).is_ok() {
                                t.applied_visible = Some(false);
                            }
                        }
                    }
                }
            }
            if let Some((wv, hwnd)) = self.internal_backdrop_retired.take() {
                retire_surface(&wv, hwnd);
            }
        }

        /// After switching from web tab `prev_active` to an internal
        /// tab, keep the previous web page visible behind the
        /// full-window UI until the UI has painted the internal page.
        fn prime_internal_backdrop(&mut self, prev_active: u64) {
            self.clear_internal_backdrop();
            if prev_active == self.active_id {
                return;
            }
            let ok = self.tabs.iter().any(|t| {
                t.id == prev_active
                    && t.internal.is_none()
                    && t.webview.is_some()
                    && t.hwnd.is_some()
            });
            if ok {
                self.internal_backdrop = Some(prev_active);
                // Keep the UI region clipped to the strip (outgoing page
                // visible) until the UI acks that the internal DOM was
                // painted, then layout() expands the region full-window.
                self.internal_reveal_pending = Some(self.active_id);
            }
        }

        /// Make `id` the active tab (layout, revive, focus, state,
        /// session persistence), shared by tab clicks and restore.
        fn activate_tab_by_id(&mut self, id: u64) {
            if !self.tabs.iter().any(|t| t.id == id) {
                return;
            }
            let prev_active = self.active_id;
            if id != prev_active {
                self.prewarm_tab(id);
            }
            self.dismiss_ui_popups();
            self.active_id = id;
            self.revive_tab_if_discarded(id);
            self.touch_tab_activity(id);
            let new_internal = self
                .tabs
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.internal.is_some())
                .unwrap_or(false);
            if new_internal {
                self.prime_internal_backdrop(prev_active);
            } else {
                self.clear_internal_backdrop();
            }
            self.layout();
            self.push_state();
            self.persist_session();
            if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                let _ = wv.focus();
            }
        }

        fn persist_session(&mut self) {
            let kept: Vec<(u64, profile_sync::SessionTab)> = self
                .tabs
                .iter()
                .filter(|t| !is_transient_popup_url(&t.url) && !t.incognito)
                .map(|t| {
                    (
                        t.id,
                        profile_sync::SessionTab {
                            url: t.url.clone(),
                            internal: t.internal.clone(),
                            title: if t.internal.is_none() && !t.title.is_empty() {
                                Some(t.title.clone())
                            } else {
                                None
                            },
                            pinned: t.pinned,
                            zoom: if t.zoom > 0.0 { t.zoom } else { 1.0 },
                        },
                    )
                })
                .collect();
            let active_pos = kept
                .iter()
                .position(|(id, _)| *id == self.active_id)
                .unwrap_or(0);
            let new_tabs: Vec<profile_sync::SessionTab> =
                kept.into_iter().map(|(_, tab)| tab).collect();
            let unchanged = self.local.session_active == active_pos
                && self.local.session_tabs.len() == new_tabs.len()
                && self.local.session_tabs.iter().zip(new_tabs.iter()).all(|(a, b)| {
                    a.url == b.url
                        && a.internal == b.internal
                        && a.title == b.title
                        && a.pinned == b.pinned
                        && (a.zoom - b.zoom).abs() < 0.001
                });
            if unchanged && !self.session_dirty {
                // SPA navigations call this constantly; the session
                // did not change, so skip rewriting the overlay file.
                return;
            }
            // Structural changes (tab add/remove/reorder, active
            // switch, pin/internal flips) write immediately.
            // Url/title-only drift (SPA replaceState churn during
            // playback or scroll) throttles disk writes to 5s. Track
            // session_dirty so the in-memory baseline update doesn't make
            // the next call look unchanged and strand the stale disk copy;
            // IdleTick flushes it once the throttle window elapses.
            let structural = self.local.session_tabs.len() != new_tabs.len()
                || self.local.session_active != active_pos
                || self.local.session_tabs.iter().zip(new_tabs.iter()).any(|(a, b)| {
                    a.internal != b.internal || a.pinned != b.pinned
                });
            self.local.session_active = active_pos;
            self.local.session_tabs = new_tabs;
            self.session_dirty = true;
            let now_ms = unix_now_ms();
            if structural || now_ms.saturating_sub(self.last_persist_write_ms) >= 5000 {
                self.last_persist_write_ms = now_ms;
                if let Err(e) = profile_sync::save_local_state(&self.local) {
                    debug_log(&format!("session persist failed: {e}"));
                } else {
                    self.session_dirty = false;
                    self.last_state_save_unix = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(self.last_state_save_unix);
                }
            }
        }

        /// Flush every piece of runtime-owned local state to disk before
        /// exit (throttled session URL/title drift, recorded history,
        /// last window placement, migrated/trimmed closed entries).
        fn flush_local_state(&mut self) {
            self.capture_window_placement();
            self.save_window_placement();
            self.persist_session();
            self.history_dirty = false;
            if let Err(e) = profile_sync::save_local_state(&self.local) {
                debug_log(&format!("exit state flush failed: {e}"));
            } else {
                self.session_dirty = false;
            }
        }

        /// Save the overlay at most every ~20 seconds (used by the
        /// per-navigation history recording path).
        fn maybe_save_state_throttled(&mut self) {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if now - self.last_state_save_unix >= 20 {
                if let Err(e) = profile_sync::save_local_state(&self.local) {
                    debug_log(&format!("throttled state save failed: {e}"));
                } else {
                    self.last_state_save_unix = now;
                    self.session_dirty = false;
                }
            }
        }

        /// Record a page visit in the Rust browser into the local
        /// history overlay (merged over imported Chrome history).
        fn record_visit(&mut self, url: &str, title: &str) {
            if url.is_empty()
                || url.starts_with("about:")
                || url.starts_with("data:")
                || url.starts_with("chrome-search://")
                || url.starts_with("chrome-extension://")
                || url.starts_with("devtools://")
                || is_transient_popup_url(url)
            {
                return;
            }
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if let Some(last) = self.local.recorded_history.last_mut() {
                if last.url == url {
                    if !title.is_empty() {
                        last.title = title.to_string();
                    }
                    last.unix = now;
                    self.history_dirty = true;
                    self.maybe_save_state_throttled();
                    return;
                }
            }
            self.local.recorded_history.push(profile_sync::RecordedVisit {
                url: url.to_string(),
                title: title.to_string(),
                unix: now,
            });
            const MAX_VISITS: usize = 5000;
            if self.local.recorded_history.len() > MAX_VISITS {
                let excess = self.local.recorded_history.len() - MAX_VISITS;
                self.local.recorded_history.drain(0..excess);
            }
            // Deferred (was: full merge + state-file rewrite + full
            // snapshot push to JS on EVERY navigation, incl. SPA
            // pushState — cost grew with recorded_history, so long
            // sessions progressively crawled). The History page
            // refreshes lazily in layout(); the file saves at most
            // every ~20s here (persist_session also saves it).
            self.history_dirty = true;
            self.maybe_save_state_throttled();
        }

        /// Update the title of the most recently recorded visit (page
        /// titles arrive after the navigation event).
        fn refine_visit_title(&mut self, url: &str, title: &str) {
            if title.is_empty() {
                return;
            }
            if let Some(last) = self.local.recorded_history.last_mut() {
                if last.url == url && last.title != title {
                    last.title = title.to_string();
                    self.history_dirty = true;
                    self.maybe_save_state_throttled();
                }
            }
        }

        /// Re-stage runtime extensions after an enable/remove toggle,
        /// on a background thread (staging copies files and used to
        /// freeze the UI for seconds), then reload every open page
        /// into a fresh WebView2 environment so the toggle takes
        /// effect immediately instead of only for newly opened tabs.
        fn begin_ext_restage(&mut self) {
            if std::env::var("CHROME_RUST_EXT_PATH").is_ok() {
                return;
            }
            if matches!(std::env::var("CHROME_RUST_NO_EXTENSIONS").as_deref(), Ok("1"))
                || matches!(std::env::var("CHROME_RUST_EXT_RUNTIME").as_deref(), Ok("0"))
            {
                self.extensions_path = None;
                return;
            }
            let Some(dir) = self.profile_dir.clone() else {
                return;
            };
            if self.ext_restaging {
                self.ext_restage_pending = true;
                return;
            }
            let mut exts = profile_sync::read_extensions(&dir, &self.local);
            if let Ok(only) = std::env::var("CHROME_RUST_EXT_TEST_ID") {
                exts.retain(|e| e.id == only);
            }
            self.ext_restaging = true;
            let proxy = self.proxy.clone();
            std::thread::spawn(move || {
                let path = profile_sync::stage_extensions(&dir, &exts);
                debug_log(&format!(
                    "extensions re-staged (bg): {:?}",
                    path.as_ref().map(|p| p.display().to_string())
                ));
                let _ = proxy.send_event(UserEvent::ExtRestaged(path));
            });
        }

        /// After re-staging, ask every open page for its scroll
        /// position so the reload below can restore it. Replies come
        /// back as UserEvent::PageScroll; when all have answered (or
        /// there are no page webviews) the webviews are recreated.
        fn begin_ext_recreate(&mut self) {
            // Ignore a superseding toggle while one reload's scroll
            // collection is still in flight: the pending reload already
            // rebuilds against the latest staged extension set.
            if self.ext_recreate_pending.is_some() || !self.ext_scroll_pending.is_empty() {
                return;
            }
            let ids: Vec<u64> = self
                .tabs
                .iter()
                .filter(|t| t.webview.is_some())
                .map(|t| t.id)
                .collect();
            if ids.is_empty() {
                self.start_ext_recreate_phase1();
                return;
            }
            self.ext_scroll_pending = ids.iter().copied().collect();
            self.ext_scroll_y.clear();
            for id in &ids {
                if let Some(tab) = self.tab_mut(*id) {
                    if let Some(wv) = tab.webview.as_ref() {
                        let _ = wv.evaluate_script(
                            "window.ipc && window.ipc.postMessage(JSON.stringify({cmd:'scrollpos',y:Math.round(window.scrollY||0)}));",
                        );
                    }
                }
            }
            self.ext_scroll_gen = self.ext_scroll_gen.wrapping_add(1);
            let gen = self.ext_scroll_gen;
            let proxy = self.proxy.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(900));
                let _ = proxy.send_event(UserEvent::ExtScrollTimeout(gen));
            });
        }

        /// Phase 1 of an extension-toggle reload: drop every page
        /// webview and the old WebView2 environment, then wait for
        /// the old environment's browser process to release the
        /// user-data folder before building against it again.
        /// Creating a second environment against the same folder
        /// while the first is still closing hangs forever inside
        /// wry's creation wait (the original extension-runtime bug),
        /// so phase 2 runs from a delayed event instead — the UI
        /// stays responsive meanwhile and the folder (cookies,
        /// sessions) is preserved.
        fn start_ext_recreate_phase1(&mut self) {
            if self.ext_recreate_pending.is_some() {
                return;
            }
            // Release held backdrop/prewarm surfaces before dropping the
            // tab webviews: they live outside `tabs` (retired backdrop) or
            // would be re-shown by a stale id after recreate, and keeping
            // the old controllers alive defeats the old-environment
            // release that phase 2 waits for.
            self.clear_internal_backdrop();
            self.prewarm_id = None;
            // Leaving the old webviews fullscreen while replacing them
            // would keep the new page in host fullscreen with the Chrome
            // UI hidden. Exit first; the rebuilt page starts windowed.
            if self.fullscreen_tab.is_some() {
                self.fullscreen_tab = None;
                self.window.set_fullscreen(None);
            }
            let mut jobs: Vec<(u64, String, i64)> = Vec::new();
            for tab in self.tabs.iter_mut() {
                if tab.webview.is_some() {
                    // The fullscreen handler closure holds a clone of the
                    // CoreWebView2 it is registered on; removing the token
                    // breaks that COM reference cycle before the webview is
                    // dropped (otherwise the old controller/environment is
                    // never released and the next environment can hang).
                    if let (Some(core), Some(token)) = (&tab.fs_core, tab.fs_token) {
                        let _ = unsafe {
                            core.remove_ContainsFullScreenElementChanged(token)
                        };
                    }
                    tab.fs_core = None;
                    tab.fs_token = None;
                    if let Some(wv) = &tab.webview {
                        retire_surface(wv, tab.hwnd);
                    }
                    tab.webview = None;
                    tab.hwnd = None;
                    tab.applied_rect = None;
                    tab.applied_visible = None;
                    tab.applied_dsf = 0.0;
                    tab.audible = false;
                    tab.muted = false;
                    let y = self.ext_scroll_y.remove(&tab.id).unwrap_or(0);
                    jobs.push((tab.id, tab.url.clone(), y));
                }
            }
            self.ext_scroll_y.clear();
            self.ext_scroll_pending.clear();
            *self.page_web_context.borrow_mut() =
                wry::WebContext::new(Some(profile_sync::webview_page_data_dir()));
            self.ext_recreate_pending = Some(jobs);
            self.layout();
            self.push_state();
            let proxy = self.proxy.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(3000));
                let _ = proxy.send_event(UserEvent::ExtRecreateNow);
            });
        }

        /// Phase 2: the old environment has released the user-data
        /// folder — rebuild every dropped page webview (current URL,
        /// captured scroll) against the fresh environment, which
        /// picks up the newly staged extension set.
        fn finish_ext_recreate(&mut self) {
            let Some(jobs) = self.ext_recreate_pending.take() else {
                return;
            };
            // Defensive: clear any backdrop/prewarm ids that could refer to
            // pre-recreate surfaces before the rebuilt webviews enter layout.
            self.clear_internal_backdrop();
            self.prewarm_id = None;
            for (id, url, y) in jobs {
                if self.tab_mut(id).is_none() {
                    continue;
                }
                match self.make_tracked_page_webview(id, &url, id != self.active_id, false) {
                    Ok((wv, fs, hwnd)) => {
                        let zoom = self.page_zoom(self.tabs.iter().find(|t| t.id == id).map(|t| t.zoom).unwrap_or(1.0));
                        let _ = wv.zoom(zoom);
                        if let Some(tab) = self.tab_mut(id) {
                            tab.webview = Some(wv);
                            tab.hwnd = hwnd;
                            tab.applied_rect = None;
                            tab.applied_visible = None;
                            tab.applied_dsf = 0.0;
                            tab.audible = false;
                            tab.muted = false;
                            if let Some((core, token)) = fs {
                                tab.fs_core = Some(core);
                                tab.fs_token = Some(token);
                            }
                            tab.pending_scroll = if y > 0 { Some(y) } else { None };
                            tab.loading = true;
                        }
                    }
                    Err(e) => debug_log(&format!("ext-toggle recreate tab {id} failed: {e}")),
                }
            }
            self.layout();
            self.push_state();
        }

        fn make_ui_webview(&self, profile_dir: Option<PathBuf>) -> Result<WebView, String> {
            set_phase(PHASE_BUILD_UI);
            let proxy = self.proxy.clone();
            let full = self.surface_layout().2;
            let mut ctx = self.web_context.borrow_mut();
            let builder = WebViewBuilder::new_with_web_context(&mut ctx)
                .with_bounds(self.phys_rect_to_wry(full))
                // Permanently full-window surface clipped by a Win32
                // window region (strip + open popups, or full window on
                // internal pages). Keeping it opaque and never resizing
                // it removes the transparent full-window overlay that
                // flashed/flickered under SwiftShader and the per-popup
                // WebView2 resize commits.
                .with_background_color((32, 33, 36, 255))
                .with_url("app://localhost/index.html")
                .with_custom_protocol("app".to_string(), move |_id, request| {
                    serve_app_request(request, profile_dir.as_deref())
                })
                .with_ipc_handler({
                    let proxy = proxy.clone();
                    move |req: Request<String>| {
                        let _ = proxy.send_event(UserEvent::Ipc(req.body().clone()));
                    }
                })
                .with_on_page_load_handler({
                    let proxy = proxy.clone();
                    move |event: PageLoadEvent, _url: String| {
                        if let PageLoadEvent::Finished = event {
                            let _ = proxy.send_event(UserEvent::UiLoaded);
                        }
                    }
                });
            let mut ui_args: Vec<String> = Vec::new();
            if !self.local.hw_accel.unwrap_or(true) {
                // Software rendering via SwiftShader: --disable-gpu
                // leaves WebView2 video (Netflix) black and breaks
                // its fullscreen, SwiftShader keeps GL compositing.
                ui_args.push("--use-angle=swiftshader".to_string());
                ui_args.push("--autoplay-policy=no-user-gesture-required".to_string());
            }
            // Always explicit (merged with any user env args) so the
            // in-process-audio flag is present in this environment too.
            let builder = builder.with_additional_browser_args(merge_browser_args(&ui_args));
            // Optional separate CDP port for the UI webview (test
            // harness drives the chrome UI via DevTools without
            // stealing the real foreground from the user session).
            let builder = match std::env::var_os("CHROME_RUST_UI_CDP_PORT") {
                Some(port) => builder.with_additional_browser_args(format!(
                    "--remote-debugging-port={}",
                    port.to_string_lossy()
                )),
                None => builder,
            };
            let webview = builder
                .build(&self.window)
                .map_err(|e| format!("failed to create UI webview (is WebView2 installed?): {e}"))?;
            // Mirror Chrome: never show the native WebView2 context
            // menu anywhere — right-clicks route to the app's own
            // Chrome-style menus (a native menu flashing for a frame
            // before ours painted was the right-click flicker).
            unsafe {
                if let Ok(settings) = webview.webview().Settings() {
                    let _ = settings.SetAreDefaultContextMenusEnabled(false);
                }
            }
            Ok(webview)
        }

        /// Build a page webview and capture its child HWND.
        ///
        /// EVERY page-webview creation path must go through here:
        /// revive/navigate/ext-recreate previously skipped the HWND
        /// capture, leaving tab.hwnd=None — layout() then could not
        /// restore the physical child rect after wry resized it and
        /// the geometry watchdog could not see the drift, so a
        /// revived tab's surface stretched over the whole window
        /// (covering the Chrome UI) after minimize/restore.
        fn tab_incognito(&self, id: u64) -> bool {
            self.tabs.iter().find(|t| t.id == id).map(|t| t.incognito).unwrap_or(false)
        }

        fn incognito_context(&self) -> std::cell::RefMut<'_, wry::WebContext> {
            {
                let mut slot = self.incognito_context.borrow_mut();
                if slot.is_none() {
                    let dir = std::env::temp_dir().join(format!(
                        "RustChromeIncognito-{}-{}",
                        std::process::id(),
                        unix_now_ms()
                    ));
                    let _ = std::fs::create_dir_all(&dir);
                    *slot = Some(wry::WebContext::new(Some(dir.clone())));
                    *self.incognito_dir.borrow_mut() = Some(dir);
                }
            }
            std::cell::RefMut::map(
                self.incognito_context.borrow_mut(),
                |o| o.as_mut().expect("incognito context just created"),
            )
        }

        fn maybe_drop_incognito_context(&mut self) {
            if self.tabs.iter().any(|t| t.incognito) {
                return;
            }
            let had = self.incognito_context.borrow_mut().take();
            if let Some(ctx) = had {
                let dir = self.incognito_dir.borrow_mut().take();
                drop(ctx);
                if let Some(d) = dir {
                    // WebView2's browser child releases its file handles
                    // asynchronously after the context drop, so an immediate
                    // remove often fails and used to leave the temp profile
                    // behind until a much later startup sweep. Retry briefly
                    // on a background thread (without blocking the UI loop).
                    if std::fs::remove_dir_all(&d).is_err() {
                        std::thread::spawn(move || {
                            for _ in 0..20 {
                                std::thread::sleep(Duration::from_millis(500));
                                if !d.exists() || std::fs::remove_dir_all(&d).is_ok() {
                                    break;
                                }
                            }
                        });
                    }
                }
            }
        }

        fn make_tracked_page_webview(
            &self,
            tab_id: u64,
            url: &str,
            born_hidden: bool,
            incognito: bool,
        ) -> Result<(WebView, Option<(ICoreWebView2, i64)>, Option<isize>), String> {
            let incognito = incognito || self.tab_incognito(tab_id);
            let before = webview_child_handles(self.window_hwnd());
            let (wv, fs) = self.make_page_webview(tab_id, url, born_hidden, incognito)?;
            let hwnd = webview_child_handles(self.window_hwnd())
                .into_iter()
                .find(|h| !before.contains(h));
            Ok((wv, fs, hwnd))
        }

        fn make_page_webview(
            &self,
            tab_id: u64,
            url: &str,
            born_hidden: bool,
            incognito: bool,
        ) -> Result<(WebView, Option<(ICoreWebView2, i64)>), String> {
            // Try with the synced Chrome extensions staged for WebView2;
            // if the runtime rejects them (error or panic inside wry's
            // extension loader), fall back to a plain webview rather than
            // failing the tab or the process.
            debug_log(&format!(
                "make_page_webview tab={tab_id} ext={:?} url={url}",
                self.extensions_path.as_ref().map(|p| p.display().to_string())
            ));
            // Incognito: no extensions, ephemeral context.
            let ext_path = if incognito { None } else { self.extensions_path.as_deref() };
            let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.make_page_webview_with(tab_id, url, ext_path, false, born_hidden, incognito)
            }));
            match attempt {
                Ok(Ok(wv)) => Ok(wv),
                Ok(Err(e)) => {
                    if ext_path.is_some() {
                        debug_log(&format!("page webview with extensions failed ({e}); retrying without"));
                        self.make_page_webview_with(tab_id, url, None, true, born_hidden, incognito)
                    } else {
                        Err(e)
                    }
                }
                Err(_) => {
                    debug_log("page webview with extensions PANICKED; retrying without");
                    self.make_page_webview_with(tab_id, url, None, true, born_hidden, incognito)
                }
            }
        }

        fn make_page_webview_with(
            &self,
            tab_id: u64,
            url: &str,
            extensions_path: Option<&Path>,
            fallback_context: bool,
            born_hidden: bool,
            incognito: bool,
        ) -> Result<(WebView, Option<(ICoreWebView2, i64)>), String> {
            set_phase(PHASE_BUILD_TAB);
            // Background tabs are born hidden at 1x1: a full-size
            // visible newborn surface paints one blank frame over
            // the current page before layout() hides it (the
            // open-in-new-tab flicker).
            let page_bounds = if born_hidden {
                (0, 0, 1, 1)
            } else {
                self.surface_layout().1
            };
            let navigated_proxy = self.proxy.clone();
            let title_proxy = self.proxy.clone();
            let load_proxy = self.proxy.clone();
            let newwin_proxy = self.proxy.clone();
            let dl_start_proxy = self.proxy.clone();
            let dl_done_proxy = self.proxy.clone();
            let dl_prefs = self.dl_prefs.clone();
            let hwnd_isize = self.window_hwnd();
            let ipc_proxy = self.proxy.clone();

            let mut ctx_guard = if incognito {
                self.incognito_context()
            } else if fallback_context {
                self.page_web_context_fallback.borrow_mut()
            } else {
                self.page_web_context.borrow_mut()
            };
            // Theme-matched default background: WebView2 paints this
            // color before a navigation's first content paint — with
            // the default (white) it flashed a full white frame on
            // every navigation in dark mode.
            let page_bg = if self.snapshot.profile.dark_theme {
                (32, 33, 36, 255)
            } else {
                (255, 255, 255, 255)
            };
            let builder = WebViewBuilder::new_with_web_context(&mut ctx_guard)
                .with_bounds(self.phys_rect_to_wry(page_bounds))
                .with_visible(!born_hidden)
                .with_url(url)
                .with_initialization_script(PAGE_KEY_SCRIPT)
                .with_navigation_handler(move |url: String| {
                    let _ = navigated_proxy.send_event(UserEvent::TabNavigated(tab_id, url));
                    true
                })
                .with_document_title_changed_handler(move |title: String| {
                    let _ = title_proxy.send_event(UserEvent::TabTitle(tab_id, title));
                })
                .with_on_page_load_handler(move |event: PageLoadEvent, url: String| {
                    let _ = load_proxy.send_event(UserEvent::TabLoad {
                        id: tab_id,
                        finished: matches!(event, PageLoadEvent::Finished),
                        url,
                    });
                })
                .with_new_window_req_handler(move |url: String, features: NewWindowFeatures| {
                    // window.open() popups (OAuth flows like Google
                    // sign-in, payment sheets) carry window features and
                    // need a real popup window sharing this webview's
                    // environment — turning them into tabs breaks the
                    // opener/postMessage handshake and sign-in hangs.
                    // Plain target=_blank links have no features and keep
                    // opening as tabs, like Chrome.
                    if features.size.is_some() || features.position.is_some() {
                        NewWindowResponse::Allow
                    } else {
                        let _ = newwin_proxy.send_event(UserEvent::OpenTab(url));
                        NewWindowResponse::Deny
                    }
                })
                .with_download_started_handler(move |url: String, path: &mut PathBuf| {
                    let prefs = dl_prefs
                        .read()
                        .map(|g| g.clone())
                        .unwrap_or((None, false));
                    match choose_download_path(path.as_path(), &prefs, hwnd_isize) {
                        Some(chosen) => {
                            *path = chosen;
                            let _ = dl_start_proxy.send_event(UserEvent::DownloadStarted {
                                url,
                                path: path.clone(),
                            });
                            true
                        }
                        None => false,
                    }
                })
                .with_download_completed_handler(move |url: String, path: Option<PathBuf>, success: bool| {
                    let _ = dl_done_proxy.send_event(UserEvent::DownloadDone {
                        url,
                        path,
                        success,
                    });
                })
                .with_ipc_handler(move |req: Request<String>| {
                    let _ = ipc_proxy.send_event(UserEvent::PageShortcut(tab_id, req.body().clone()));
                })
                .with_hotkeys_zoom(false)
                .with_background_color(page_bg);
            let builder = match extensions_path {
                Some(path) => builder
                    .with_browser_extensions_enabled(true)
                    .with_extensions_path(path.to_path_buf()),
                None => builder,
            };
            // Extra WebView2 process args. `--remote-debugging-port` (opt-in
            // via CHROME_RUST_CDP_PORT) exposes the page webview through the
            // DevTools protocol, which is how extension behaviour (content
            // scripts running, errors from an extension's service worker) is
            // inspected.
            let mut extra_args: Vec<String> = Vec::new();
            if !self.local.hw_accel.unwrap_or(true) {
                extra_args.push("--use-angle=swiftshader".to_string());
                extra_args.push("--autoplay-policy=no-user-gesture-required".to_string());
            }
            if let Some(port) = std::env::var_os("CHROME_RUST_CDP_PORT") {
                extra_args.push(format!(
                    "--remote-debugging-port={}",
                    port.to_string_lossy()
                ));
            }
            // Always explicit: merge_browser_args adds the
            // in-process-audio flag that makes window-pid audio
            // capture (Discord share) work, and preserves any
            // user-supplied WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS.
            let builder =
                builder.with_additional_browser_args(merge_browser_args(&extra_args));
            let builder = if yt_nudge_dismissed_marker() {
                builder.with_initialization_script("window.__rcYtDismissed = true;")
            } else {
                builder
            };
            let webview = builder
                .build(&self.window)
                .map_err(|e| format!("failed to create page webview: {e}"))?;
            // WebView2 fullscreen needs host cooperation: without a
            // ContainsFullScreenElementChanged handler, pages (e.g.
            // YouTube) cannot enter real fullscreen. Register one that
            // reports state changes so we can go borderless-fullscreen
            // with the Chrome UI hidden; Esc/button exits automatically.
            let core = webview.webview();
            // Mirror Chrome: suppress WebView2's native context
            // menu — right-clicks always render our own page menu
            // (the native one could flash for a frame first).
            unsafe {
                if let Ok(settings) = core.Settings() {
                    let _ = settings.SetAreDefaultContextMenusEnabled(false);
                }
            }
            let handler_core = core.clone();
            let fs_proxy = self.proxy.clone();
            let handler = ContainsFullScreenElementChangedEventHandler::create(Box::new(
                move |_sender, _args| {
                    let mut contains = Default::default();
                    let q = unsafe { handler_core.ContainsFullScreenElement(&mut contains) };
                    debug_log(&format!(
                        "fs event tab={tab_id} query_ok={} contains={}",
                        q.is_ok(),
                        contains.as_bool()
                    ));
                    let _ = fs_proxy.send_event(UserEvent::FullscreenChanged(
                        tab_id,
                        contains.as_bool(),
                    ));
                    Ok(())
                },
            ));
            let mut fs_token: i64 = 0;
            let fs_registration = unsafe {
                core.add_ContainsFullScreenElementChanged(&handler, &mut fs_token)
            }
            .is_ok()
            .then(|| fs_token);
            debug_log(&format!(
                "fs handler tab={tab_id} registered={} token={fs_token}",
                fs_registration.is_some()
            ));
            // Capture the live download operation per download so
            // the downloads page can pause/resume/cancel like
            // Chrome (wry's own handler only hands us url+path).
            // The operation is keyed by URI at start and re-keyed
            // by result path once WebView2 assigns one; progress
            // callbacks stream back as UserEvent::DownloadProgress.
            {
                let starting = DownloadStartingEventHandler::create(Box::new({
                    let dl_ops = self.dl_ops.clone();
                    let dl_proxy = self.proxy.clone();
                    move |_sender, args| {
                        let Some(args) = args else { return Ok(()) };
                        let op = match unsafe { args.DownloadOperation() } {
                            Ok(o) => o,
                            Err(_) => return Ok(()),
                        };
                        let mut uri = String::new();
                        unsafe {
                            let mut pw = windows_core::PWSTR(std::ptr::null_mut());
                            if op.Uri(&mut pw).is_ok() && !pw.0.is_null() {
                                uri = from_wide(pw.0);
                                windows::Win32::System::Com::CoTaskMemFree(Some(
                                    pw.0 as *const std::ffi::c_void,
                                ));
                            }
                        }
                        if !uri.is_empty() {
                            if let Ok(mut m) = dl_ops.lock() {
                                m.insert(uri.clone(), op.clone());
                            }
                        }
                        let mk_report = {
                            let dl_ops = dl_ops.clone();
                            let dl_proxy = dl_proxy.clone();
                            move |uri: String| {
                                let dl_ops = dl_ops.clone();
                                let dl_proxy = dl_proxy.clone();
                                move |op: &ICoreWebView2DownloadOperation| {
                                    unsafe {
                                        let mut st = COREWEBVIEW2_DOWNLOAD_STATE(0);
                                        let _ = op.State(&mut st);
                                        let mut rec: i64 = 0;
                                        let _ = op.BytesReceived(&mut rec);
                                        let mut tot: i64 = -1;
                                        let _ = op.TotalBytesToReceive(&mut tot);
                                        let mut pw = windows_core::PWSTR(std::ptr::null_mut());
                                        let _ = op.ResultFilePath(&mut pw);
                                        let mut path = String::new();
                                        if !pw.0.is_null() {
                                            path = from_wide(pw.0);
                                            windows::Win32::System::Com::CoTaskMemFree(Some(
                                                pw.0 as *const std::ffi::c_void,
                                            ));
                                        }
                                        // Keep only active/paused downloads in
                                        // the map: completed operations are
                                        // dropped (and re-inserting them on the
                                        // final progress callback would keep the
                                        // operation + its event handlers alive
                                        // for the rest of the session).
                                        if st.0 == 2 {
                                            if let Ok(mut m) = dl_ops.lock() {
                                                m.remove(&uri);
                                                if !path.is_empty() {
                                                    m.remove(&path);
                                                }
                                            }
                                        } else if !path.is_empty() {
                                            if let Ok(mut m) = dl_ops.lock() {
                                                // Re-key from URI to the result
                                                // path once WebView2 knows it,
                                                // keeping one entry per op.
                                                m.remove(&uri);
                                                m.insert(path.clone(), op.clone());
                                            }
                                        }
                                        if st.0 != 0 {
                                            debug_log(&format!("dl-state st={} path={path}", st.0));
                                        }
                                        let _ = dl_proxy.send_event(UserEvent::DownloadProgress {
                                            url: uri.clone(),
                                            path,
                                            state: match st.0 {
                                                0 => "in-progress",
                                                2 => "completed",
                                                3 => "paused",
                                                _ => "interrupted",
                                            }
                                            .to_string(),
                                            received: rec.max(0) as u64,
                                            total: if tot > 0 { tot as u64 } else { 0 },
                                        });
                                    }
                                }
                            }
                        };
                        let rep_bytes = mk_report(uri.clone());
                        let mut bt: i64 = 0;
                        let _ = unsafe {
                            op.add_BytesReceivedChanged(
                                &BytesReceivedChangedEventHandler::create(Box::new(
                                    move |sender, _args| {
                                        if let Some(o) = sender {
                                            rep_bytes(&o);
                                        }
                                        Ok(())
                                    },
                                )),
                                &mut bt,
                            )
                        };
                        let rep_state = mk_report(uri);
                        let mut st_tok: i64 = 0;
                        let _ = unsafe {
                            op.add_StateChanged(
                                &StateChangedEventHandler::create(Box::new(
                                    move |sender, _args| {
                                        if let Some(o) = sender {
                                            rep_state(&o);
                                        }
                                        Ok(())
                                    },
                                )),
                                &mut st_tok,
                            )
                        };
                        Ok(())
                    }
                }));
                let mut dl_token: i64 = 0;
                let dl_ok = match core.cast::<ICoreWebView2_4>() {
                    Ok(core3) => unsafe { core3.add_DownloadStarting(&starting, &mut dl_token) }.is_ok(),
                    Err(_) => false,
                };
                debug_log(&format!(
                    "download handler tab={tab_id} registered={dl_ok}"
                ));
            }
            let fs = fs_registration.map(|token| (core, token));
            Ok((webview, fs))
        }

        /// Create a tab and make it active. Returns Err on webview failure.
        fn create_tab(&mut self, init: TabInit) -> Result<u64, String> {
            self.create_tab_inner(init, false)
        }

        /// Create a tab; with `background` it is born hidden at 1x1
        /// and never becomes active (Chrome open-in-new-tab: no
        /// active flip-flop, no newborn surface painting over the
        /// current page for a frame).
        fn create_tab_inner(&mut self, init: TabInit, background: bool) -> Result<u64, String> {
            let id = self.next_id;
            self.next_id += 1;
            let (title, url, internal) = match &init {
                TabInit::Web(u) | TabInit::WebIncognito(u) => {
                    let host = host_of(u);
                    (if host.is_empty() { u.clone() } else { host }, u.clone(), None)
                }
                TabInit::WebDeferred(u, saved_title) => {
                    let host = host_of(u);
                    let title = saved_title
                        .clone()
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| if host.is_empty() { u.clone() } else { host });
                    (title, u.clone(), None)
                }
                TabInit::Internal(kind) => {
                    (internal_label(kind).to_string(), String::new(), Some(kind.clone()))
                }
            };
            let incognito = matches!(init, TabInit::WebIncognito(_))
                || matches!(&init, TabInit::Internal(k) if k == "incognito");
            let mut tab = Tab {
                id,
                webview: None,
                hwnd: None,
                title,
                url,
                loading: false,
                internal,
                history: Vec::new(),
                hist_index: None,
                pending_hist: None,
                zoom: 1.0,
                fs_core: None,
                fs_token: None,
                pending_scroll: None,
                last_active_unix: unix_now(),
                fs_js_state: None,
                fs_js_unix: 0,
                applied_rect: None,
                applied_visible: None,
                applied_dsf: 0.0,
                pinned: false,
                audible: false,
                muted: false,
                incognito,
                view_source: false,
            };
            tab.view_source = tab.url.starts_with("view-source:");
            if let TabInit::Web(u) | TabInit::WebIncognito(u) = &init {
                if let Some(jobs) = self.ext_recreate_pending.as_mut() {
                    // Extension-toggle reload in flight: building a
                    // webview right now could hang against the folder
                    // the old environment is still releasing. Queue
                    // this tab; phase 2 builds it.
                    jobs.push((id, u.clone(), 0));
                    tab.loading = true;
                } else {
                    let (wv, fs, hwnd) = self.make_tracked_page_webview(id, u, background, incognito)?;
                    tab.hwnd = hwnd;
                    tab.webview = Some(wv);
                    if let Some((core, token)) = fs {
                        tab.fs_core = Some(core);
                        tab.fs_token = Some(token);
                    }
                }
            }
            self.tabs.push(tab);
            self.dismiss_ui_popups();
            let prev_active = self.active_id;
            if !background {
                self.active_id = id;
            }
            if !background {
                let new_internal = self
                    .tabs
                    .iter()
                    .find(|t| t.id == id)
                    .map(|t| t.internal.is_some())
                    .unwrap_or(false);
                if new_internal {
                    self.prime_internal_backdrop(prev_active);
                } else {
                    self.clear_internal_backdrop();
                }
            }
            self.layout();
            self.push_state();
            self.persist_session();
            Ok(id)
        }

        /// Close a tab; returns true when it was the last one (exit app).
        fn close_other_tabs(&mut self, keep_id: u64) {
            // Chrome keeps pinned tabs even here.
            let ids: Vec<u64> = self
                .tabs
                .iter()
                .filter(|t| t.id != keep_id && !t.pinned)
                .map(|t| t.id)
                .collect();
            for id in ids {
                self.close_tab(id);
            }
            self.persist_session();
            self.push_state();
        }

        fn close_tabs_to_right(&mut self, keep_id: u64) {
            let Some(pos) = self.tabs.iter().position(|t| t.id == keep_id) else {
                return;
            };
            // Chrome: pinned tabs to the right stay open.
            let ids: Vec<u64> = self
                .tabs
                .iter()
                .skip(pos + 1)
                .filter(|t| !t.pinned)
                .map(|t| t.id)
                .collect();
            for id in ids {
                self.close_tab(id);
            }
            self.persist_session();
            self.push_state();
        }

        /// Build page-rendered context-menu items for a bookmark-bar
        /// node (looked up by guid in the synced snapshot tree).
        fn bookmark_context_items(&self, guid: &str, url: &str, local: bool) -> Vec<Value> {
            fn find<'a>(
                nodes: &'a [profile_sync::BookmarkNode],
                guid: &str,
            ) -> Option<&'a profile_sync::BookmarkNode> {
                for n in nodes {
                    if n.guid.as_deref() == Some(guid) && !guid.is_empty() {
                        return Some(n);
                    }
                    if let Some(found) = find(&n.children, guid) {
                        return Some(found);
                    }
                }
                None
            }
            fn collect_urls(nodes: &[profile_sync::BookmarkNode], out: &mut Vec<String>) {
                for n in nodes {
                    if let Some(u) = &n.url {
                        out.push(u.clone());
                    }
                    collect_urls(&n.children, out);
                }
            }
            let mut found: Option<&profile_sync::BookmarkNode> = None;
            for root in &self.snapshot.bookmarks {
                if let Some(f) = find(&root.children, guid) {
                    found = Some(f);
                    break;
                }
            }
            let node_url = found
                .and_then(|n| n.url.clone())
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| url.to_string());
            let is_folder = found.map(|n| n.kind == "folder").unwrap_or(false);
            let mut items: Vec<Value> = Vec::new();
            if is_folder {
                let mut urls = Vec::new();
                if let Some(f) = found {
                    collect_urls(&f.children, &mut urls);
                }
                items.push(json!({"label":"Open all bookmarks","action":"bm-open-all","arg":urls}));
                items.push(json!({"sep":true}));
            } else if !node_url.is_empty() {
                items.push(json!({"label":"Open in new tab","action":"open-tab-bg","arg":node_url}));
                items.push(json!({"sep":true}));
                items.push(json!({"label":"Copy link address","action":"copy-text","arg":node_url}));
                items.push(json!({"sep":true}));
            }
            items.push(json!({"label":"Delete bookmark","action":"bm-delete","arg":{"guid":guid,"url":node_url,"local":local}}));
            items
        }

        fn duplicate_tab(&mut self, id: u64) {
            let init = self.tabs.iter().find(|t| t.id == id).map(|tab| {
                if let Some(kind) = &tab.internal {
                    TabInit::Internal(kind.clone())
                } else {
                    TabInit::Web(tab.url.clone())
                }
            });
            if let Some(init) = init {
                let _ = self.create_tab(init);
            }
        }

        /// Pin/unpin a tab (Chrome behavior): pinned tabs move to
        /// the left pinned section, render icon-only, and cannot be
        /// closed until unpinned.
        fn toggle_pin_tab(&mut self, id: u64) {
            let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
                return;
            };
            let mut tab = self.tabs.remove(pos);
            tab.pinned = !tab.pinned;
            // Keep the pinned section first: pinning inserts after
            // the last pinned tab, unpinning inserts right after the
            // pinned section.
            let pinned_count = self.tabs.iter().filter(|t| t.pinned).count();
            let insert_at = if tab.pinned {
                pinned_count
            } else {
                pinned_count.min(self.tabs.len())
            };
            self.tabs.insert(insert_at, tab);
            self.layout();
            self.push_state();
            self.persist_session();
        }

        fn close_tab(&mut self, id: u64) -> bool {
            let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
                return false;
            };
            if self.tabs[pos].pinned {
                return false; // pinned tabs close only after unpinning
            }
            let tab = self.tabs.remove(pos);
            // Drop stale held-surface ids if they named the removed tab
            // (background tab close while it was a backdrop/prewarm target).
            if self.internal_backdrop == Some(id) {
                self.internal_backdrop = None;
            }
            if self.prewarm_id == Some(id) {
                self.prewarm_id = None;
            }
            if let (Some(core), Some(token)) = (&tab.fs_core, tab.fs_token) {
                let _ = unsafe { core.remove_ContainsFullScreenElementChanged(token) };
            }
            if let Some(wv) = &tab.webview {
                retire_surface(wv, tab.hwnd);
            }
            if self.fullscreen_tab == Some(id) {
                self.fullscreen_tab = None;
                self.window.set_fullscreen(None);
            }
            // Chrome doesn't list a blank New Tab page under
            // Recently closed; skip empty NTP closes.
            let is_blank_ntp = tab.url.is_empty()
                && matches!(tab.internal.as_deref(), None | Some("newtab"));
            if !is_blank_ntp && !tab.incognito {
                let group = self.next_closed_group.max(1);
                self.next_closed_group = group.saturating_add(1);
                self.closed_tabs.push(ClosedTab {
                    url: tab.url.clone(),
                    title: tab.title.clone(),
                    internal: tab.internal.clone(),
                    group,
                    active: true,
                    session: false,
                    pinned: tab.pinned,
                    zoom: if tab.zoom > 0.0 { tab.zoom } else { 1.0 },
                });
                self.trim_closed_tabs(25);
                self.persist_closed_tabs();
            }
            self.maybe_drop_incognito_context();
            if self.tabs.is_empty() {
                self.persist_session();
                return true;
            }
            let active_closed = self.active_id == id;
            if active_closed {
                let Some(next) = self.tabs.get(pos).or_else(|| self.tabs.last()) else {
                    self.persist_session();
                    return true;
                };
                self.active_id = next.id;
            }
            if active_closed {
                // ClosED active tab may have had a backdrop held behind
                // an internal UI page; release it. If the new active
                // tab is the backdrop web tab, clear() keeps it visible.
                self.clear_internal_backdrop();
            }
            let nid = self.active_id;
            self.dismiss_ui_popups();
            self.revive_tab_if_discarded(nid);
            self.touch_tab_activity(nid);
            self.layout();
            self.push_state();
            self.persist_session();
            false
        }

        fn touch_tab_activity(&mut self, id: u64) {
            let now = unix_now();
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                t.last_active_unix = now;
            }
        }

        /// Cycle the active tab by one (Ctrl+PageUp/PageDown).
        fn activate_neighbor(&mut self, delta: i64) {
            if self.tabs.is_empty() {
                return;
            }
            let idx = self
                .tabs
                .iter()
                .position(|t| t.id == self.active_id)
                .unwrap_or(0) as i64;
            let n = self.tabs.len() as i64;
            let next = ((idx + delta) % n + n) % n;
            let id = self.tabs[next as usize].id;
            let prev_active = self.active_id;
            if id != prev_active {
                self.prewarm_tab(id);
            }
            self.dismiss_ui_popups();
            self.active_id = id;
            self.revive_tab_if_discarded(id);
            self.touch_tab_activity(id);
            let new_internal = self
                .tabs
                .iter()
                .find(|t| t.id == id)
                .map(|t| t.internal.is_some())
                .unwrap_or(false);
            if new_internal {
                self.prime_internal_backdrop(prev_active);
            } else {
                self.clear_internal_backdrop();
            }
            self.layout();
            self.push_state();
            self.persist_session();
            if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                let _ = wv.focus();
            }
        }

        /// Memory Saver: rebuild a discarded tab's webview on demand.
        fn revive_tab_if_discarded(&mut self, id: u64) {
            let url = {
                let Some(t) = self.tabs.iter().find(|t| t.id == id) else {
                    return;
                };
                if t.webview.is_some() || t.internal.is_some() || t.url.is_empty() {
                    return;
                }
                t.url.clone()
            };
            if let Some(jobs) = self.ext_recreate_pending.as_mut() {
                jobs.push((id, url, 0));
                if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                    t.loading = true;
                }
                return;
            }
            set_phase(PHASE_REVIVE);
            match self.make_tracked_page_webview(id, &url, id != self.active_id, false) {
                Ok((wv, fs, hwnd)) => {
                    if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                        // Discarded/deferred tabs keep their per-tab
                        // zoom across revive; the fresh webview
                        // starts at 1.0, so re-apply it here (the
                        // memory-saver path previously lost zoom).
                        let _ = wv.zoom(t.zoom);
                        t.webview = Some(wv);
                        t.hwnd = hwnd;
                        t.applied_rect = None;
                        t.applied_visible = None;
                        t.applied_dsf = 0.0;
                        t.audible = false;
                        t.muted = false;
                        t.loading = true;
                        if let Some((core, token)) = fs {
                            t.fs_core = Some(core);
                            t.fs_token = Some(token);
                        }
                    }
                }
                Err(e) => debug_log(&format!("revive tab {id} failed: {e}")),
            }
        }

        fn convert_active_to_internal(&mut self, kind: &str) {
            let mut held: Option<(WebView, Option<isize>)> = None;
            if let Some(tab) = self.active_tab_mut() {
                // Break the fullscreen-handler COM reference cycle and
                // forget the old core before dropping this webview so it
                // does not keep a stale CoreWebView2 alive (or let later
                // fullscreen events query the dead surface).
                if let (Some(core), Some(token)) = (&tab.fs_core, tab.fs_token) {
                    let _ = unsafe {
                        core.remove_ContainsFullScreenElementChanged(token)
                    };
                }
                tab.fs_core = None;
                tab.fs_token = None;
                let old_wv = tab.webview.take();
                let old_hwnd = tab.hwnd.take();
                if let Some(wv) = old_wv {
                    if old_hwnd.is_some() && tab.internal.is_none() {
                        // Keep the page visible behind the full-window
                        // UI internal page until the UI acks its paint.
                        held = Some((wv, old_hwnd));
                    } else {
                        retire_surface(&wv, old_hwnd);
                    }
                }
                tab.hwnd = None;
                tab.applied_rect = None;
                tab.applied_visible = None;
                tab.applied_dsf = 0.0;
                tab.audible = false;
                tab.muted = false;
                tab.pending_scroll = None;
                tab.internal = Some(kind.to_string());
                tab.title = internal_label(kind).to_string();
                tab.url = String::new();
                tab.loading = false;
            }
            if let Some((wv, hwnd)) = held {
                if let Some((ow, oh)) = self.internal_backdrop_retired.take() {
                    retire_surface(&ow, oh);
                }
                self.internal_backdrop_retired = Some((wv, hwnd));
                // Same reveal gate as a fresh internal tab: keep the UI
                // region at strip height so the still-visible converted
                // page shows until the internal DOM is painted.
                self.internal_reveal_gen = self.internal_reveal_gen.wrapping_add(1);
                self.internal_reveal_pending = Some(self.active_id);
            } else {
                self.internal_reveal_pending = None;
                self.internal_reveal_gen = self.internal_reveal_gen.wrapping_add(1);
                if let Some((ow, oh)) = self.internal_backdrop_retired.take() {
                    retire_surface(&ow, oh);
                }
            }
            if self.fullscreen_tab == Some(self.active_id) {
                self.fullscreen_tab = None;
                self.window.set_fullscreen(None);
            }
            self.layout();
            self.push_state();
            self.persist_session();
        }

        /// Reload the active page tab, with a load_url fallback if the
        /// webview's reload fails, and spinner feedback in the UI.
        /// Context-menu "Save image as" / "Save link as": prompt for
        /// a destination (always, like Chrome), then fetch the file.
        /// blob: goes through the page (anchor download -> the wry
        /// download handler); data: is decoded host-side; everything
        /// else downloads on a background thread with curl.
        fn save_page_html(&mut self, tab_id: u64, html: String) {
            // Ctrl+S save-page: single-file HTML (Chrome's
            // "complete" multi-file variant needs asset fetching;
            // the serialized DOM is the pragmatic equivalent).
            let (title, url) = match self.tabs.iter().find(|t| t.id == tab_id) {
                Some(t) => (t.title.clone(), t.url.clone()),
                None => return,
            };
            let clean: String = title
                .chars()
                .map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c })
                .collect();
            let base = clean.trim().trim_matches('.');
            let base = if base.is_empty() { "page" } else { base };
            let prefs = self
                .dl_prefs
                .read()
                .map(|g| g.clone())
                .unwrap_or((None, false));
            if let Some(path) = choose_download_path(
                Path::new(&format!("{base}.html")),
                &prefs,
                self.window_hwnd(),
            ) {
                let dl_proxy = self.proxy.clone();
                std::thread::spawn(move || {
                    let _ = dl_proxy.send_event(UserEvent::DownloadStarted {
                        url: url.clone(),
                        path: path.clone(),
                    });
                    let ok = std::fs::write(&path, html).is_ok();
                    let _ = dl_proxy.send_event(UserEvent::DownloadDone {
                        url,
                        path: Some(path),
                        success: ok,
                    });
                });
            }
        }

        fn start_save_as(&mut self, tab_id: u64, url: &str) {
            let url = url.trim().to_string();
            if url.is_empty() {
                return;
            }
            if url.starts_with("blob:") {
                let url_json = serde_json::to_string(&url).unwrap_or_else(|_| "\"\"".to_string());
                if let Some(wv) = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .and_then(|t| t.webview.as_ref())
                {
                    let _ = wv.evaluate_script(&format!(
                        "(function(){{try{{const a=document.createElement('a');a.href={url_json};a.download='download';document.body.appendChild(a);a.click();a.remove();}}catch(e){{}}}})()"
                    ));
                }
                return;
            }
            if let Some(rest) = url.strip_prefix("data:") {
                let (meta, data) = rest.split_once(',').unwrap_or((rest, ""));
                let (mime, is_b64) = if let Some(m) = meta.strip_suffix(";base64") {
                    (m, true)
                } else {
                    (meta, false)
                };
                let ext = match mime {
                    "image/jpeg" => "jpg",
                    "image/png" => "png",
                    "image/gif" => "gif",
                    "image/webp" => "webp",
                    "image/svg+xml" => "svg",
                    "image/bmp" => "bmp",
                    "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
                    "text/plain" => "txt",
                    "application/pdf" => "pdf",
                    _ => "",
                };
                let name = if ext.is_empty() { "download".to_string() } else { format!("download.{ext}") };
                if let Some(path) = choose_download_path(Path::new(&name), &(None, true), self.window_hwnd()) {
                    // Decode + write off the UI thread (data: URLs
                    // can be megabytes) and surface the download in
                    // the UI like every other path (Chrome parity).
                    let data_owned = data.to_string();
                    let dl_proxy = self.proxy.clone();
                    let dl_url = url.clone();
                    std::thread::spawn(move || {
                        let _ = dl_proxy.send_event(UserEvent::DownloadStarted {
                            url: dl_url.clone(),
                            path: path.clone(),
                        });
                        let bytes = if is_b64 {
                            decode_base64(&data_owned)
                        } else {
                            percent_decode_bytes(&data_owned)
                        };
                        let ok = std::fs::write(&path, &bytes).is_ok();
                        if ok {
                            debug_log(&format!("save-as data: wrote {} bytes to {}", bytes.len(), path.display()));
                        } else {
                            debug_log("save-as data: write failed");
                        }
                        let _ = dl_proxy.send_event(UserEvent::DownloadDone {
                            url: dl_url,
                            path: Some(path),
                            success: ok,
                        });
                    });
                }
                return;
            }
            let name = download_filename_for(&url);
            let Some(path) = choose_download_path(Path::new(&name), &(None, true), self.window_hwnd()) else {
                return;
            };
            let path_s = path.to_string_lossy().to_string();
            let dl_proxy = self.proxy.clone();
            let dl_url = url.clone();
            let _ = self.proxy.send_event(UserEvent::DownloadStarted {
                url: dl_url.clone(),
                path: path.clone(),
            });
            std::thread::spawn(move || {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                // "--" stops a page-controlled URL starting with '-'
                // from being parsed as a curl option.
                let out = std::process::Command::new("curl.exe")
                    .args(["-L", "--fail", "--silent", "--show-error", "-o", &path_s, "--", &url])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status();
                let success = matches!(out, Ok(st) if st.success());
                match &out {
                    Ok(st) if st.success() => debug_log(&format!("save-as: saved {path_s}")),
                    Ok(st) => debug_log(&format!("save-as: curl exited {st} for {path_s}")),
                    Err(e) => debug_log(&format!("save-as: curl spawn failed: {e}")),
                }
                let _ = dl_proxy.send_event(UserEvent::DownloadDone {
                    url: dl_url,
                    path: Some(path),
                    success,
                });
            });
        }

        fn reload_active(&mut self) {
            // Internal pages render in the UI surface; reloading means
            // reloading that document (Chrome reloads the settings
            // page the same way). Previously a silent no-op.
            if self.active_tab().map(|t| t.internal.is_some()).unwrap_or(false) {
                if let Some(ui) = &self.ui {
                    let _ = ui.evaluate_script("location.reload()");
                }
                return;
            }
            let Some(tab) = self.active_tab() else { return };
            let url = tab.url.clone();
            let Some(wv) = tab.webview.as_ref() else { return };
            if wv.reload().is_err() && !url.is_empty() {
                debug_log(&format!("reload() failed for {url}; falling back to load_url"));
                let _ = wv.load_url(&url);
            }
            if let Some(tab) = self.active_tab_mut() {
                tab.loading = true;
            }
            self.push_state();
        }

        /// Chrome hard reload (Ctrl+Shift+R / Shift+F5): reload
        /// bypassing the HTTP cache. WebView2 has no direct API,
        /// so go through the DevTools protocol on the tab's core:
        /// Page.reload with ignoreCache. Falls back to a plain
        /// reload when the core is unavailable.
        fn hard_reload_active(&mut self) {
            if self.active_tab().map(|t| t.internal.is_some()).unwrap_or(false) {
                if let Some(ui) = &self.ui {
                    let _ = ui.evaluate_script("location.reload()");
                }
                return;
            }
            let Some(tab) = self.active_tab() else { return };
            let core = tab.fs_core.clone();
            let url = tab.url.clone();
            let mut done = false;
            if let Some(core) = core {
                let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                    |res: windows_core::Result<()>, out: String| {
                        debug_log(&format!(
                            "hard-reload Page.reload result: {res:?} out={out}"
                        ));
                        Ok(())
                    },
                ));
                let r = unsafe {
                    core.CallDevToolsProtocolMethod(
                        windows_core::w!("Page.reload"),
                        windows_core::w!("{\"ignoreCache\":true}"),
                        &handler,
                    )
                };
                debug_log(&format!("hard-reload CallDevToolsProtocolMethod -> {r:?} ({url})"));
                done = r.is_ok();
            }
            if !done {
                self.reload_active();
                return;
            }
            if let Some(tab) = self.active_tab_mut() {
                tab.loading = true;
            }
            self.push_state();
        }

        fn navigate_active(&mut self, raw_url: &str) -> Result<(), String> {
            let url = raw_url.trim();
            if url.is_empty() {
                return Ok(());
            }
            if let Some(tab) = self.active_tab_mut() {
                tab.view_source = url.starts_with("view-source:");
            }
            if let Some(kind) = internal_from_chrome_url(url) {
                self.convert_active_to_internal(kind);
                return Ok(());
            }
            let active_id = self.active_id;
            let needs_webview = self
                .active_tab()
                .map(|t| t.internal.is_some())
                .unwrap_or(false);
            if needs_webview {
                let (wv, fs, hwnd) = self.make_tracked_page_webview(active_id, url, false, false)?;
                if let Some(tab) = self.tab_mut(active_id) {
                    // Same re-apply as revive: the tab may carry a
                    // zoom from before it was converted to an
                    // internal page; fresh webviews start at 1.0.
                    let _ = wv.zoom(tab.zoom);
                    tab.webview = Some(wv);
                    tab.hwnd = hwnd;
                    tab.applied_rect = None;
                    tab.applied_visible = None;
                    tab.applied_dsf = 0.0;
                    tab.audible = false;
                    tab.muted = false;
                    if let Some((core, token)) = fs {
                        tab.fs_core = Some(core);
                        tab.fs_token = Some(token);
                    }
                    tab.internal = None;
                    tab.title = host_of(url);
                    tab.url = url.to_string();
                    tab.history.clear();
                    tab.hist_index = None;
                    tab.pending_hist = None;
                }
                // The internal tab may have held its previous page surface
                // behind the UI (convert_active_to_internal): release it
                // now that a fresh web page is active, and hide any other
                // tab still parked as an internal backdrop.
                self.clear_internal_backdrop();
            } else if let Some(tab) = self.active_tab_mut() {
                if let Some(wv) = &tab.webview {
                    wv.load_url(url).map_err(|e| format!("navigation failed: {e}"))?;
                }
                tab.url = url.to_string();
            }
            self.layout();
            self.push_state();
            Ok(())
        }

        fn history_go(&mut self, delta: i32) {
            let Some(tab) = self.active_tab() else { return };
            let Some(idx) = tab.hist_index else { return };
            let target = idx as i32 + delta;
            if target < 0 || target as usize >= tab.history.len() {
                return;
            }
            let target = target as usize;
            let core = tab.fs_core.clone();
            // Crossing a view-source boundary: WebView2's GoBack/
            // GoForward report success but do not traverse (verified
            // live), and page IPC from a view-source document is not
            // delivered either — so load the tracked entry directly.
            let force_load = tab.view_source
                || tab.history[target].starts_with("view-source:");
            if let Some(tab) = self.active_tab_mut() {
                tab.pending_hist = Some(target);
            }
            // Traverse the browser's own history stack (handles
            // same-document entries correctly: popstate fires, scroll
            // restores). load_url of the tracked URL would reload
            // same-document targets instead of traversing to them.
            let traversed = !force_load && match &core {
                Some(core) => unsafe {
                    if delta < 0 {
                        core.GoBack()
                    } else {
                        core.GoForward()
                    }
                }
                .is_ok(),
                None => false,
            };
            if !traversed {
                // Fallback: load the tracked entry URL directly.
                if let Some(tab) = self.active_tab_mut() {
                    let url = tab.history[target].clone();
                    if let Some(wv) = &tab.webview {
                        let _ = wv.load_url(&url);
                    }
                }
            }
            debug_log(&format!(
                "history_go delta={delta} target={target} traversed={traversed}"
            ));
            self.push_state();
        }

        /// Jump to an arbitrary history entry (nav-button flyout).
        /// Single steps keep the native traversal; longer jumps
        /// load the tracked entry directly with pending_hist set.
        fn history_go_to(&mut self, target: usize) {
            let Some(tab) = self.active_tab() else { return };
            let Some(idx) = tab.hist_index else { return };
            if target == idx || target >= tab.history.len() {
                return;
            }
            let delta = target as i32 - idx as i32;
            if delta.abs() == 1 {
                self.history_go(delta);
                return;
            }
            let url = tab.history[target].clone();
            if let Some(tab) = self.active_tab_mut() {
                tab.pending_hist = Some(target);
                if let Some(wv) = &tab.webview {
                    let _ = wv.load_url(&url);
                }
            }
            debug_log(&format!("history_go_to target={target} url={url}"));
            self.push_state();
        }

        /// Same-document URL change reported by the injected script
        /// (`push` / `replace` / `pop`). Mirrors the change into the
        /// host history stack so Back/Forward stay accurate on SPAs.
        fn on_url_change(&mut self, id: u64, kind: &str, url: &str) {
            self.find_status.clear();
            // Navigation clears the hovered-link status text (the
            // new document's mouseover stream starts fresh).
            if id == self.active_id {
                if let Some(ui) = &self.ui {
                    let _ = ui.evaluate_script(
                        "window.__chromeUi && window.__chromeUi.setStatusText('')",
                    );
                }
            }
            let mut visit: Option<(String, String)> = None;
            if let Some(tab) = self.tab_mut(id) {
                tab.url = url.to_string();
                if let Some(p) = tab.pending_hist.take() {
                    if p < tab.history.len() {
                        tab.history[p] = url.to_string();
                        tab.hist_index = Some(p);
                    }
                } else {
                    match kind {
                        "replace" => {
                            if let Some(i) = tab.hist_index {
                                if i < tab.history.len() {
                                    tab.history[i] = url.to_string();
                                }
                            }
                        }
                        "pop" => {
                            if let Some(i) = tab.hist_index {
                                let mut found: Option<usize> = None;
                                if tab.history.get(i).map(|s| s == url).unwrap_or(false) {
                                    found = Some(i);
                                } else {
                                    let mut radius = 1usize;
                                    while radius <= tab.history.len() {
                                        if i >= radius
                                            && tab
                                                .history
                                                .get(i - radius)
                                                .map(|s| s == url)
                                                .unwrap_or(false)
                                        {
                                            found = Some(i - radius);
                                            break;
                                        }
                                        if tab
                                            .history
                                            .get(i + radius)
                                            .map(|s| s == url)
                                            .unwrap_or(false)
                                        {
                                            found = Some(i + radius);
                                            break;
                                        }
                                        if i < radius && i + radius >= tab.history.len() {
                                            break;
                                        }
                                        radius += 1;
                                    }
                                }
                                if let Some(p) = found {
                                    tab.hist_index = Some(p);
                                }
                            }
                        }
                        _ => {
                            let current = tab
                                .hist_index
                                .and_then(|i| tab.history.get(i))
                                .cloned();
                            if current.as_deref() != Some(url) {
                                let keep = tab.hist_index.map(|i| i + 1).unwrap_or(0);
                                tab.history.truncate(keep);
                                tab.history.push(url.to_string());
                                tab.hist_index = Some(tab.history.len() - 1);
                                // Cap per-tab stacks (sites that pushState
                                // on scroll otherwise grow them unbounded).
                                while tab.history.len() > 300 {
                                    tab.history.remove(0);
                                    tab.hist_index =
                                        tab.hist_index.map(|i| i.saturating_sub(1));
                                }
                            }
                        }
                    }
                }
                if kind == "push" && !tab.incognito {
                    visit = Some((tab.url.clone(), tab.title.clone()));
                }
                if log_enabled() {
                    debug_log(&format!(
                        "url-change tab={id} kind={kind} url={url} stack={:?} idx={:?}",
                        tab.history, tab.hist_index
                    ));
                }
            }
            if let Some((u, t)) = &visit {
                self.record_visit(u, t);
            }
            self.persist_session();
            self.push_state();
        }

        fn set_zoom(&mut self, delta: f64, reset: bool) {
            let Some(tab) = self.active_tab_mut() else { return };
            tab.zoom = if reset {
                1.0
            } else {
                (tab.zoom + delta).clamp(0.25, 5.0)
            };
            let zoom = tab.zoom;
            let effective = zoom;
            if let Some(wv) = &tab.webview {
                let _ = wv.zoom(effective);
            }
            self.push_state();
        }

        /// Handle one UI IPC JSON message. Ok(true) means exit the app.
        fn handle_ipc(&mut self, body: &str) -> Result<bool, String> {
            let value: Value = serde_json::from_str(body)
                .map_err(|e| format!("bad IPC message: {e}"))?;
            let cmd = value["cmd"].as_str().unwrap_or("");
            if matches!(cmd, "minimize" | "toggle-maximize" | "drag") {
                debug_log(&format!("ipc {cmd}"));
            }
            match cmd {
                "ready" => self.push_state(),
                "resync-state" => {
                    // UI received a light push it could not merge (a full
                    // push was dropped while the webview was reloading).
                    // Force a full snapshot push regardless of dedupe.
                    *self.last_push_sig.borrow_mut() = String::new();
                    self.last_sent_snap_ver.set(u64::MAX);
                    self.push_state();
                }
                "debug" => {
                    if let Some(msg) = value["msg"].as_str() {
                        debug_log(&format!("ui: {msg}"));
                    }
                }
                "new-tab" => {
                    self.create_tab(TabInit::Internal("newtab".into()))?;
                }
                "activate-tab" => {
                    if let Some(id) = value["id"].as_u64() {
                        self.activate_tab_by_id(id);
                    }
                }
                "prewarm-tab" => {
                    if let Some(id) = value["id"].as_u64() {
                        self.prewarm_tab(id);
                    }
                }
                "cool-tab" => {
                    if let Some(id) = value["id"].as_u64() {
                        self.cool_tab(id);
                    }
                }
                "omnibox-blur" => {
                    self.omni_editing = false;
                }
                "omnibox-focus" => {
                    self.omni_editing = true;
                    // Session visits are merged into the snapshot
                    // lazily (see record_visit); refresh now so
                    // history suggestions include this session.
                    debug_log(&format!(
                        "omnibox-focus: dirty={} hist_after={}",
                        self.history_dirty,
                        self.snapshot.history.len()
                    ));
                    if self.history_dirty {
                        self.refresh_snapshot();
                        self.push_state();
                    }
                }
                "suggest" => {
                    if self.history_dirty {
                        self.refresh_snapshot();
                        self.push_state();
                    }
                    let id = value["id"].as_u64().unwrap_or(0);
                    let q = value["q"].as_str().unwrap_or("").to_string();
                    if id > 0 && !q.trim().is_empty() {
                        let template =
                            self.local.search_url_template.clone().unwrap_or_default();
                        let (url, ddg) = suggest_endpoint(&template, &q);
                        let proxy = self.proxy.clone();
                        std::thread::spawn(move || {
                            use std::os::windows::process::CommandExt;
                            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                            let out = std::process::Command::new("curl.exe")
                                .args([
                                    "-s",
                                    "--max-time",
                                    "4",
                                    "-A",
                                    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/120 Safari/537.36",
                                    "--",
                                    &url,
                                ])
                                .creation_flags(CREATE_NO_WINDOW)
                                .output();
                            let items = match out {
                                Ok(o) if o.status.success() => parse_live_suggestions(
                                    &String::from_utf8_lossy(&o.stdout),
                                    ddg,
                                    &q,
                                ),
                                _ => Vec::new(),
                            };
                            debug_log(&format!("suggest id={id} items={}", items.len()));
                            let _ = proxy.send_event(UserEvent::LiveSuggestions { id, items });
                        });
                    }
                }
                "open-tab" => {
                    if let Some(url) = value["url"].as_str() {
                        let _ = self.create_tab(TabInit::Web(url.to_string()));
                    }
                }
                "open-tab-bg" => {
                    if let Some(url) = value["url"].as_str() {
                        self.open_tab_background(url.to_string());
                    }
                }
                "open-incognito" => {
                    if let Some(url) = value["url"].as_str() {
                        let _ = self.create_tab(TabInit::WebIncognito(url.to_string()));
                    }
                }
                "new-incognito" => {
                    let _ = self.create_tab(TabInit::Internal("incognito".into()));
                }
                "move-tab" => {
                    if let (Some(id), Some(to)) =
                        (value["id"].as_u64(), value["toIndex"].as_u64())
                    {
                        if let Some(from) = self.tabs.iter().position(|t| t.id == id) {
                            let tab = self.tabs.remove(from);
                            // toIndex counts positions in the list as it
                            // was before removal (insert-before index).
                            let mut insert = to as usize;
                            if insert > from {
                                insert -= 1;
                            }
                            let mut insert = insert.min(self.tabs.len());
                            // Pinned tabs occupy the front section and
                            // never move; unpinned tabs can't be
                            // dropped into it.
                            if tab.pinned {
                                self.tabs.insert(from.min(self.tabs.len()), tab);
                            } else {
                                let pinned_count =
                                    self.tabs.iter().filter(|t| t.pinned).count();
                                if insert < pinned_count {
                                    insert = pinned_count;
                                }
                                self.tabs.insert(insert, tab);
                            }
                            self.layout();
                            self.push_state();
                            self.persist_session();
                        }
                    }
                }
                "toggle-pin-tab" => {
                    if let Some(id) = value["id"].as_u64() {
                        self.toggle_pin_tab(id);
                    }
                }
                "close-tab" => {
                    if let Some(id) = value["id"].as_u64() {
                        if self.close_tab(id) {
                            self.flush_local_state();
                            return Ok(true);
                        }
                    }
                }
                "navigate" => {
                    if let Some(url) = value["url"].as_str() {
                        self.navigate_active(url)?;
                    }
                }
                "back" => self.history_go(-1),
                "forward" => self.history_go(1),
                "history-go-to" => {
                    if let Some(i) = value["index"].as_u64() {
                        self.history_go_to(i as usize);
                    }
                }
                "reload" => self.reload_active(),
                "hard-reload" => self.hard_reload_active(),
                "toggle-fullscreen" => {
                    let id = self.active_id;
                    if self.fullscreen_tab == Some(id) {
                        self.set_tab_fullscreen(id, false);
                        if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                            let _ = wv.evaluate_script("if (document.fullscreenElement) document.exitFullscreen()");
                        }
                    } else if self.active_tab().map(|t| t.internal.is_none()).unwrap_or(false) {
                        // Host borderless fullscreen (page element
                        // fullscreen from an evaluate_script lacks
                        // user activation; the player's own button
                        // still drives the real element state).
                        self.set_tab_fullscreen(id, true);
                    }
                }
                "popup-open" => {
                    let h = value["h"].as_f64().unwrap_or(0.0);
                    self.set_ui_expanded(true, h);
                }
                "popup-closed" => {
                    self.set_ui_expanded(false, 0.0);
                }
                "popup-region" => {
                    let rects: Vec<(f64, f64, f64, f64)> = value["rects"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|r| {
                                    let a = r.as_array()?;
                                    if a.len() != 4 {
                                        return None;
                                    }
                                    Some((
                                        a[0].as_f64()?,
                                        a[1].as_f64()?,
                                        a[2].as_f64()?,
                                        a[3].as_f64()?,
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let expanded = value["expanded"].as_bool().unwrap_or(!rects.is_empty());
                    let h = value["h"].as_f64().unwrap_or(0.0);
                    self.set_ui_popup_region(rects, expanded, h);
                }
                "internal-rendered" => {
                    // Only the currently active internal tab/page may release
                    // its backdrop; a late ack from a previous internal tab
                    // must not uncover the blank window behind a fresh page.
                    let id = value["id"].as_u64().unwrap_or(0);
                    let page = value["page"].as_str().unwrap_or("");
                    let ok = id != 0
                        && id == self.active_id
                        && self.active_tab().and_then(|t| t.internal.as_deref()) == Some(page);
                    if ok {
                        if self.internal_reveal_pending == Some(id) {
                            // The internal DOM is in the page, but WebView2
                            // needs to rasterize/present the full-window
                            // surface before the opaque UI region can be
                            // expanded; doing it at the 2-rAF ack exposed a
                            // dark blank page for a few hundred ms under
                            // both GPU and software rendering. Keep the
                            // strip-clipped UI above the outgoing web page
                            // backdrop for a short paint window, then
                            // reveal atomically in the main loop.
                            let gen = self.internal_reveal_gen;
                            let proxy = self.proxy.clone();
                            let delay_ms: u64 = if !self.local.hw_accel.unwrap_or(true) {
                                450
                            } else {
                                400
                            };
                            std::thread::spawn(move || {
                                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                                let _ = proxy.send_event(UserEvent::RevealInternal { id, gen });
                            });

                        } else {
                            self.clear_internal_backdrop();
                        }
                    }
                }
                "mouse-debug" => {
                    if let Some(m) = value["msg"].as_str() {
                        debug_log(&format!("ui-mouse {m}"));
                        if m.starts_with("closePopup") {
                            popup_log(&format!("ui-mouse {m}"));
                        }
                    }
                }
                "stop" => {
                    if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                        let _ = wv.evaluate_script("window.stop()");
                    }
                }
                "devtools" => {
                    // WebView2 has no programmatic DevTools close
                    // (no CloseDevToolsWindow in the SDK); F12
                    // opens/focuses the inspector on the active
                    // tab, its own close button dismisses it.
                    if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                        wv.open_devtools();
                    }
                }
                "save-page" => {
                    if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                        let _ = wv.evaluate_script("window.__rcSavePage && window.__rcSavePage()");
                    }
                }
                "home" => {
                    match self
                        .local
                        .homepage
                        .as_ref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        Some(url) => {
                            let url = url.clone();
                            self.navigate_active(&url)?;
                        }
                        None => self.convert_active_to_internal("newtab"),
                    }
                }
                "open-internal" => {
                    if let Some(page) = value["page"].as_str() {
                        let is_internal = self
                            .active_tab()
                            .map(|t| t.internal.is_some())
                            .unwrap_or(false);
                        if is_internal {
                            self.convert_active_to_internal(page);
                        } else {
                            self.create_tab(TabInit::Internal(page.to_string()))?;
                        }
                    }
                }
                "new-window" => {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = std::process::Command::new(exe).spawn();
                    }
                }
                "minimize" => self.window.set_minimized(true),
                "toggle-maximize" => {
                    let next = !self.window.is_maximized();
                    self.window.set_maximized(next);
                }
                "close-window" => {
                    // Same path as the OS close button: persist everything
                    // first, and honour background mode instead of exiting.
                    self.flush_local_state();
                    if self.local.background_mode.unwrap_or(false) {
                        self.show_on_ui_loaded = false;
                        self.window.set_visible(false);
                        return Ok(false);
                    }
                    return Ok(true);
                }
                "drag" => {
                    let _ = self.window.drag_window();
                }
                "hit-test" => self.handle_hit_test(&value),
                "zoom" => {
                    let reset = value["reset"].as_bool().unwrap_or(false);
                    let delta = value["delta"].as_f64().unwrap_or(0.0);
                    self.set_zoom(delta, reset);
                }
                "print" => {
                    if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                        let _ = wv.print();
                    }
                }
                "mute-tab" => {
                    // Chrome: clicking the speaker icon toggles tab
                    // mute. Direction from the page's live state:
                    // if anything is playing unmuted, mute all media;
                    // otherwise unmute. The page audio monitor then
                    // reports the new audible/muted state back.
                    if let Some(id) = value["id"].as_u64() {
                        if let Some(wv) = self.tabs.iter().find(|t| t.id == id).and_then(|t| t.webview.as_ref()) {
                            let _ = wv.evaluate_script("(()=>{const els=[...document.querySelectorAll('video,audio')];const anyUnmutedPlaying=els.some(e=>!e.paused&&!e.muted);els.forEach(e=>{try{e.muted=anyUnmutedPlaying;}catch(err){}});})()");
                        }
                    }
                }
                "find" => {
                    let query = value["query"].as_str().unwrap_or("");
                    let dir = value["dir"].as_i64().unwrap_or(0);
                    if !query.is_empty() {
                        self.last_find_query = query.to_string();
                    }
                    if query.is_empty() {
                        if !self.find_status.is_empty() {
                            self.find_status.clear();
                            self.push_state();
                        }
                    } else if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()).or_else(|| if self.active_tab().map(|t| t.internal.is_some()).unwrap_or(false) { self.ui.as_ref() } else { None }) {
                        let q = serde_json::to_string(query).unwrap_or_else(|_| "\"\"".into());
                        let backwards = dir < 0;
                        let _ = wv.evaluate_script(&format!(
                            "window.find({q}, false, {backwards}, true, false, false)"
                        ));
                        // Chrome's find bar shows "current/total"
                        // (or "No results"); window.find only
                        // returns a bool, so count matches page-side
                        // (TreeWalker over text nodes — same basis
                        // as the selection find just made) and post
                        // the status back through IPC.
                        let mut count_script = String::from("(()=>{try{const q=");
                        count_script.push_str(&q);
                        count_script.push_str(".toLowerCase();let total=0,seen=0,current=0;if(q&&document.body){const sel=window.getSelection();const rng=sel&&sel.rangeCount?sel.getRangeAt(0):null;const w=document.createTreeWalker(document.body,NodeFilter.SHOW_TEXT,{acceptNode(n){return n.nodeValue&&n.nodeValue.trim()?1:2;}});let n;while(n=w.nextNode()){const t=n.nodeValue.toLowerCase();const c=t.split(q).length-1;if(rng&&!rng.collapsed&&rng.startContainer===n){current=seen+(t.slice(0,rng.startOffset).split(q).length-1)+1;}seen+=c;total+=c;}}const text=!q?'':(total?((current||1)+'/'+total):'No results');window.ipc&&window.ipc.postMessage(JSON.stringify({cmd:'find-count',text}));}catch(e){}})()");
                        let _ = wv.evaluate_script(&count_script);
                    }
                }
                "find-close" => {
                    if !self.find_status.is_empty() {
                        self.find_status.clear();
                        self.push_state();
                    }
                }
                "find-count" => {
                    // Count posts from internal pages arrive on the
                    // UI surface's IPC (the find ran in the UI doc).
                    let text = value["text"].as_str().unwrap_or("").to_string();
                    if self.find_status != text {
                        self.find_status = text;
                        self.push_state();
                    }
                }
                "bookmark-toggle" => {
                    let url = value["url"].as_str().unwrap_or("").to_string();
                    let title = value["title"].as_str().unwrap_or("").to_string();
                    if !url.is_empty() {
                        self.toggle_bookmark(&url, &title);
                    }
                }
                "context-menu-request" => {
                    // Tab/bookmark menus while a web page is active are
                    // rendered inside the page surface (see the page
                    // context-menu arm for why). Page coords = UI coords
                    // minus the chrome strip height.
                    let kind = value["kind"].as_str().unwrap_or("").to_string();
                    let x = value["x"].as_f64().unwrap_or(0.0);
                    let y = (value["y"].as_f64().unwrap_or(0.0)
                        - self.chrome_height() as f64)
                    .max(0.0);
                    let items: Vec<Value> = match kind.as_str() {
                        "tab" => {
                            let id = value["id"].as_u64().unwrap_or(0);
                            let many = self.tabs.len() > 1;
                            let pinned = self
                                .tabs
                                .iter()
                                .find(|t| t.id == id)
                                .map(|t| t.pinned)
                                .unwrap_or(false);
                            let has_right = self
                                .tabs
                                .iter()
                                .position(|t| t.id == id)
                                .map(|pos| {
                                    self.tabs.iter().skip(pos + 1).any(|t| !t.pinned)
                                })
                                .unwrap_or(false);
                            // Chrome's tab menu order (no "New tab"
                            // item here — that lives on the empty
                            // tab strip / + button).
                            vec![
                                json!({"label":"Close tab","action":"close-tab","arg":id,"shortcut":"Ctrl+W"}),
                                json!({"label":"Close other tabs","action":"close-other-tabs","arg":id,"disabled":!many}),
                                json!({"label":"Close tabs to the right","action":"close-tabs-to-right","arg":id,"disabled":!has_right}),
                                json!({"sep":true}),
                                json!({"label":"Duplicate tab","action":"duplicate-tab","arg":id}),
                                if pinned {
                                    json!({"label":"Unpin tab","action":"unpin-tab","arg":id})
                                } else {
                                    json!({"label":"Pin tab","action":"pin-tab","arg":id})
                                },
                                json!({"sep":true}),
                                json!({"label":"Reload tab","action":"reload-tab","arg":id}),
                            ]
                        }
                        "tabstrip" => {
                            let mut items = vec![
                                json!({"label":"New tab","action":"new-tab-page","shortcut":"Ctrl+T"}),
                            ];
                            if self.closed_tabs.is_empty() {
                                items.push(json!({
                                    "label":"Reopen closed tab",
                                    "action":"reopen-closed",
                                    "shortcut":"Ctrl+Shift+T",
                                    "disabled":true,
                                }));
                            } else {
                                items.push(json!({"sep":true}));
                                items.push(json!({
                                    "label":"Reopen closed tab",
                                    "action":"reopen-closed",
                                    "shortcut":"Ctrl+Shift+T",
                                }));
                            }
                            items
                        }
                        "bookmark" => {
                            let guid = value["guid"].as_str().unwrap_or("");
                            let url = value["url"].as_str().unwrap_or("");
                            let local = value["local"].as_bool().unwrap_or(false);
                            self.bookmark_context_items(guid, url, local)
                        }
                        _ => Vec::new(),
                    };
                    if !items.is_empty() {
                        if let Some(wv) =
                            self.active_tab().and_then(|t| t.webview.as_ref())
                        {
                            let items_json = Value::Array(items).to_string();
                            let script = format!(
                                "window.__rustChromePageMenu && window.__rustChromePageMenu({x:.1},{y:.1},{items_json})"
                            );
                            let _ = wv.evaluate_script(&script);
                        }
                    }
                    popup_log(&format!("context-menu-request kind={kind}"));
                }
                "copy-text" => {
                    if let Some(t) = value["text"].as_str() {
                        set_clipboard_text(t);
                    }
                }
                "save-image-url" => {
                    if let Some(u) = value["url"].as_str() {
                        let active = self.active_id;
                        self.start_save_as(active, u);
                    }
                }
                "close-other-tabs" => {
                    if let Some(id) = value["id"].as_u64() {
                        self.close_other_tabs(id);
                    }
                }
                "close-tabs-to-right" => {
                    if let Some(id) = value["id"].as_u64() {
                        self.close_tabs_to_right(id);
                    }
                }
                "duplicate-tab" => {
                    if let Some(id) = value["id"].as_u64() {
                        self.duplicate_tab(id);
                    }
                }
                "reload-tab" => {
                    if let Some(id) = value["id"].as_u64() {
                        if let Some(wv) = self
                            .tabs
                            .iter()
                            .find(|t| t.id == id)
                            .and_then(|t| t.webview.as_ref())
                        {
                            let _ = wv.reload();
                        }
                    }
                }
                "delete-bookmark" => {
                    let guid = value["guid"].as_str().map(|s| s.to_string());
                    let url = value["url"].as_str().unwrap_or("").to_string();
                    let local = value["local"].as_bool().unwrap_or(false);
                    if local {
                        self.local.starred.retain(|s| s.url != url);
                    } else if let Some(g) = guid {
                        if !self.local.hidden_bookmark_guids.contains(&g) {
                            self.local.hidden_bookmark_guids.push(g);
                        }
                    }
                    self.save_and_refresh();
                }
                "clear-history" => {
                    self.local.history_cleared_after_unix =
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                    self.save_and_refresh();
                }
                "ext-set-enabled" => {
                    if let (Some(id), Some(en)) = (
                        value["id"].as_str(),
                        value["enabled"].as_bool(),
                    ) {
                        self.local
                            .extension_enabled_overrides
                            .insert(id.to_string(), en);
                        self.save_and_refresh();
                        self.begin_ext_restage();
                    }
                }
                "ext-set-pinned" => {
                    if let (Some(id), Some(pinned)) = (
                        value["id"].as_str(),
                        value["pinned"].as_bool(),
                    ) {
                        let mut list: Vec<String> = self
                            .snapshot
                            .extensions
                            .iter()
                            .filter(|e| e.pinned && e.id != id)
                            .map(|e| e.id.clone())
                            .collect();
                        if pinned {
                            list.push(id.to_string());
                        }
                        self.local.pinned_extensions = Some(list);
                        self.save_and_refresh();
                    }
                }
                "ext-remove" => {
                    if let Some(id) = value["id"].as_str() {
                        if !self.local.removed_extensions.iter().any(|x| x == id) {
                            self.local.removed_extensions.push(id.to_string());
                        }
                        self.save_and_refresh();
                        self.begin_ext_restage();
                    }
                }
                "toggle-bookmark-bar" => {
                    let shown = !self.bookmark_bar_visible;
                    self.local.bookmark_bar_shown = Some(shown);
                    self.local.bookmark_bar_mode =
                        Some(if shown { "always" } else { "ntp" }.to_string());
                    self.save_and_refresh();
                }
                "view-source" => {
                    let url = self.active_tab().map(|t| t.url.clone()).unwrap_or_default();
                    if (url.starts_with("http://")
                        || url.starts_with("https://")
                        || url.starts_with("file://"))
                        && !url.starts_with("view-source:")
                    {
                        let target = format!("view-source:{url}");
                        let _ = self.navigate_active(&target);
                    }
                }
                "set-bookmark-bar" => {
                    if let Some(shown) = value["shown"].as_bool() {
                        self.local.bookmark_bar_shown = Some(shown);
                        self.local.bookmark_bar_mode =
                            Some(if shown { "always" } else { "ntp" }.to_string());
                        self.save_and_refresh();
                    }
                }
                "set-bookmark-bar-mode" => {
                    if let Some(mode) = value["mode"].as_str() {
                        if matches!(mode, "always" | "ntp" | "never") {
                            self.local.bookmark_bar_mode = Some(mode.to_string());
                            self.local.bookmark_bar_shown = Some(mode == "always");
                            self.save_and_refresh();
                        }
                    }
                }
                "set-color-mode" => {
                    if let Some(mode) = value["mode"].as_str() {
                        if matches!(mode, "device" | "dark" | "light") {
                            self.local.color_mode = Some(mode.to_string());
                            self.save_and_refresh();
                        }
                    }
                }
                "set-theme" => {
                    if let Some(color) = value["color"].as_str() {
                        self.local.theme_color = Some(color.to_string());
                        self.save_and_refresh();
                    }
                }
                "set-search-template" => {
                    if let Some(t) = value["template"].as_str() {
                        if t.contains("{searchTerms}") {
                            self.local.search_url_template = Some(t.to_string());
                            self.save_and_refresh();
                        }
                    }
                }
                "reset-local-state" => {
                    self.local = LocalState::default();
                    self.sync_dl_prefs();
                    self.save_and_refresh();
                }
                "set-font-size" => {
                    if let Some(size) = value["size"].as_str() {
                        if matches!(
                            size,
                            "very_small" | "small" | "medium" | "large" | "very_large"
                        ) {
                            self.local.font_size = Some(size.to_string());
                            self.save_and_refresh();
                        }
                    }
                }
                "set-startup" => {
                    let mode = value["mode"].as_str().unwrap_or("restore");
                    if matches!(mode, "newtab" | "restore" | "urls") {
                        self.local.startup_mode = Some(mode.to_string());
                        if mode == "urls" {
                            let mut urls: Vec<String> = Vec::new();
                            if let Some(arr) = value["urls"].as_array() {
                                for v in arr.iter().filter_map(|v| v.as_str()) {
                                    let u = v.trim();
                                    if u.contains("://") && urls.len() < 20 {
                                        urls.push(u.to_string());
                                    }
                                }
                            }
                            self.local.startup_urls = urls;
                        }
                        self.save_and_refresh();
                    }
                }
                "set-download-dir" => {
                    let raw = value["path"].as_str().unwrap_or("").trim();
                    if raw.is_empty() {
                        self.local.download_dir = None;
                    } else if std::fs::create_dir_all(raw).is_ok() {
                        self.local.download_dir = Some(raw.to_string());
                    }
                    self.sync_dl_prefs();
                    self.save_and_refresh();
                }
                "choose-download-dir" => {
                    let hwnd = self.window_hwnd();
                    if let Some(p) = show_folder_dialog(hwnd, "Choose download folder") {
                        let _ = std::fs::create_dir_all(&p);
                        self.local.download_dir = Some(p.to_string_lossy().into_owned());
                        self.sync_dl_prefs();
                        self.save_and_refresh();
                    }
                }
                "set-ask-where" => {
                    if let Some(ask) = value["ask"].as_bool() {
                        self.local.ask_where_download = ask;
                        self.sync_dl_prefs();
                        self.save_and_refresh();
                    }
                }
                "download-pause" | "download-resume" | "download-cancel" => {
                    let action = value["cmd"].as_str().unwrap_or("");
                    let path = value["path"].as_str().unwrap_or("").to_string();
                    let url = value["url"].as_str().unwrap_or("").to_string();
                    let (op, keys) = match self.dl_ops.lock() {
                        Ok(m) => (
                            m.get(&path).cloned().or_else(|| m.get(&url).cloned()),
                            m.keys().cloned().collect::<Vec<_>>().join(" | "),
                        ),
                        Err(_) => (None, "<lock poisoned>".to_string()),
                    };
                    debug_log(&format!(
                        "dl-cmd {action} path={path} url={url} found={} keys={keys}",
                        op.is_some()
                    ));
                    // WebView2 has no PAUSED download state: Pause()
                    // surfaces as INTERRUPTED, so the paused flag is
                    // owned here (set on Pause, cleared on Resume)
                    // and the progress arm preserves it across
                    // interrupted reports.
                    let set_paused = |app: &mut App, paused: bool| {
                        if let Some(entry) = app.downloads.iter_mut().rev().find(|d| {
                            (!path.is_empty() && d.path.as_deref() == Some(path.as_str()))
                                || d.url == url
                        }) {
                            entry.paused = paused;
                        }
                    };
                    match action {
                        "download-pause" => {
                            if let Some(op) = op {
                                let r = unsafe { op.Pause() };
                                debug_log(&format!("dl-pause Pause() -> {r:?}"));
                                if r.is_ok() {
                                    set_paused(self, true);
                                    self.push_state();
                                }
                            }
                        }
                        "download-resume" => {
                            if let Some(op) = op {
                                let r = unsafe { op.Resume() };
                                debug_log(&format!("dl-resume Resume() -> {r:?}"));
                                if r.is_ok() {
                                    set_paused(self, false);
                                    self.push_state();
                                }
                            }
                        }
                        _ => {
                            if let Some(op) = op { let _ = unsafe { op.Cancel() }; }
                            if let Ok(mut m) = self.dl_ops.lock() {
                                m.remove(&path);
                                m.remove(&url);
                            }
                            if let Some(entry) = self.downloads.iter_mut().rev().find(|d| {
                                (!path.is_empty() && d.path.as_deref() == Some(path.as_str()))
                                    || d.url == url
                            }) {
                                entry.status = "cancelled".to_string();
                                entry.paused = false;
                            }
                            self.push_state();
                        }
                    }
                }
                "open-downloads-dir" => {
                    let dir = self
                        .local
                        .download_dir
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| {
                            std::env::var_os("USERPROFILE")
                                .map(|u| {
                                    PathBuf::from(u)
                                        .join("Downloads")
                                        .to_string_lossy()
                                        .into_owned()
                                })
                                .unwrap_or_default()
                        });
                    if !dir.is_empty() {
                        reopen_path(&dir);
                    }
                }
                "set-homepage" => {
                    let url = value["url"].as_str().unwrap_or("").trim();
                    self.local.homepage =
                        if url.is_empty() { None } else { Some(url.to_string()) };
                    self.save_and_refresh();
                }
                "set-show-home" => {
                    if let Some(shown) = value["shown"].as_bool() {
                        self.local.show_home_button = Some(shown);
                        self.save_and_refresh();
                    }
                }
                "set-hw-accel" => {
                    if let Some(on) = value["enabled"].as_bool() {
                        if self.local.hw_accel.unwrap_or(true) != on {
                            self.local.hw_accel = Some(on);
                            self.save_and_refresh();
                            self.begin_ext_recreate();
                        }
                    }
                }
                "set-background-mode" => {
                    if let Some(on) = value["enabled"].as_bool() {
                        self.local.background_mode = Some(on);
                        self.save_and_refresh();
                    }
                }
                "set-memory-saver" => {
                    if let Some(on) = value["enabled"].as_bool() {
                        self.local.memory_saver = Some(on);
                        self.save_and_refresh();
                    }
                }
                "set-memory-saver-minutes" => {
                    let mins = value["minutes"].as_u64().unwrap_or(30).clamp(1, 1440) as u32;
                    self.local.memory_saver_minutes = Some(mins);
                    self.save_and_refresh();
                }
                "clear-browsing-data" => {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let secs = value["secs"].as_i64().unwrap_or(0);
                    let cutoff = if secs <= 0 { now + 1 } else { now - secs };
                    if value["history"].as_bool().unwrap_or(true) {
                        if cutoff > self.local.history_cleared_after_unix {
                            self.local.history_cleared_after_unix = cutoff;
                        }
                        self.local
                            .recorded_history
                            .retain(|v| v.unix > cutoff);
                    }
                    if value["downloads"].as_bool().unwrap_or(false) {
                        self.downloads.clear();
                    }
                    let cookies = value["cookies"].as_bool().unwrap_or(false);
                    let cache = value["cache"].as_bool().unwrap_or(false);
                    debug_log(&format!(
                        "clear-browsing-data arm cookies={cookies} cache={cache} secs={secs} tabs={}",
                        self.tabs.len()
                    ));
                    self.clear_profile_data(cookies, cache, cutoff, now, secs <= 0);
                    self.save_and_refresh();
                }
                "reset-settings" => {
                    let hw_was_off = !self.local.hw_accel.unwrap_or(true);
                    self.local.theme_color = None;
                    self.local.search_url_template = None;
                    self.local.bookmark_bar_shown = None;
                    self.local.bookmark_bar_mode = None;
                    self.local.color_mode = None;
                    self.local.font_size = None;
                    self.local.startup_mode = None;
                    self.local.startup_urls.clear();
                    self.local.download_dir = None;
                    self.local.ask_where_download = false;
                    self.local.homepage = None;
                    self.local.show_home_button = None;
                    self.local.hw_accel = None;
                    self.local.background_mode = None;
                    self.local.memory_saver = None;
                    self.local.memory_saver_minutes = None;
                    self.sync_dl_prefs();
                    self.save_and_refresh();
                    if hw_was_off {
                        self.begin_ext_recreate();
                    }
                }
                "reopen-closed" => {
                    self.reopen_closed_at(0)?;
                }
                "reopen-closed-index" => {
                    let idx = value["index"].as_u64().unwrap_or(0) as usize;
                    self.reopen_closed_at(idx)?;
                }
                "open-path" => {
                    if let Some(path) = value["path"].as_str() {
                        reopen_path(path);
                    }
                }
                _ => {}
            }
            Ok(false)
        }

        fn toggle_bookmark(&mut self, url: &str, title: &str) {
            // Find an existing bookmark (Chrome-synced or local) for url.
            let mut found_guid: Option<String> = None;
            for root in &self.snapshot.bookmarks {
                if let Some(g) = find_bookmark_guid(&root.children, url) {
                    found_guid = Some(g);
                    break;
                }
            }
            let is_local = self.local.starred.iter().any(|s| s.url == url);
            if let Some(guid) = found_guid {
                if !self.local.hidden_bookmark_guids.contains(&guid) {
                    self.local.hidden_bookmark_guids.push(guid);
                }
            } else if is_local {
                self.local.starred.retain(|s| s.url != url);
            } else {
                // Chrome never stores the URL as a bookmark's
                // name. The UI can send an empty title (page
                // still loading) or, from older versions, the
                // URL itself — sanitize host-side: prefer the
                // live tab's real title for this URL, else the
                // host (google.com), mirroring Chrome showing
                // the site name rather than a raw link.
                let mut name = title.trim().to_string();
                if name.is_empty() || name == url {
                    name = self
                        .tabs
                        .iter()
                        .find(|t| t.url == url)
                        .map(|t| t.title.trim().to_string())
                        .filter(|t| !t.is_empty() && t != url)
                        .unwrap_or_else(|| host_of(url));
                }
                self.local.starred.push(profile_sync::StarredBookmark {
                    url: url.to_string(),
                    title: name,
                });
            }
            self.save_and_refresh();
        }

        fn handle_hit_test(&self, value: &Value) {
            // UI client coordinates are CSS px; with WebView2 zoom they
            // map to logical window coords at 1 CSS px = zoom logical px.
            let zoom = self.ui_zoom();
            let x = value["x"].as_f64().unwrap_or(0.0) * zoom;
            let y = value["y"].as_f64().unwrap_or(0.0) * zoom;
            let (w, h) = (self.width as f64, self.height as f64);
            let inset = 6.0;
            let left = x < inset;
            let right = x >= w - inset;
            let top = y < inset;
            let bottom = y >= h - inset;
            let dir = match (top, bottom, left, right) {
                (true, _, true, _) => Some(ResizeDirection::NorthWest),
                (true, _, _, true) => Some(ResizeDirection::NorthEast),
                (_, true, true, _) => Some(ResizeDirection::SouthWest),
                (_, true, _, true) => Some(ResizeDirection::SouthEast),
                (true, _, _, _) => Some(ResizeDirection::North),
                (_, true, _, _) => Some(ResizeDirection::South),
                (_, _, true, _) => Some(ResizeDirection::West),
                (_, _, _, true) => Some(ResizeDirection::East),
                _ => None,
            };
            match value["kind"].as_str().unwrap_or("") {
                "move" => {
                    let (cursor, code) = match dir {
                        Some(ResizeDirection::West) | Some(ResizeDirection::East) => {
                            (CursorIcon::EResize, 1u8)
                        }
                        Some(ResizeDirection::North) | Some(ResizeDirection::South) => {
                            (CursorIcon::NResize, 2u8)
                        }
                        Some(ResizeDirection::NorthWest) | Some(ResizeDirection::SouthEast) => {
                            (CursorIcon::NwResize, 3u8)
                        }
                        Some(ResizeDirection::NorthEast) | Some(ResizeDirection::SouthWest) => {
                            (CursorIcon::NeResize, 4u8)
                        }
                        None => (CursorIcon::Default, 0u8),
                    };
                    if self.cursor_icon_code.get() != code {
                        self.cursor_icon_code.set(code);
                        self.window.set_cursor_icon(cursor);
                    }
                }
                "down" => {
                    if let Some(d) = dir {
                        let _ = self.window.drag_resize_window(d);
                    }
                }
                _ => {}
            }
        }

        /// Open a URL in a new background tab (Chrome Ctrl+click /
        /// middle-click behaviour), keeping the current tab active.
        fn open_tab_background(&mut self, url: String) {
            // Born hidden, never activated — the old path created
            // the tab active (full-size visible surface painting
            // one frame over the current page) then flipped active
            // back: the white flash on right-click "Open link in
            // new tab".
            let _ = self.create_tab_inner(TabInit::Web(url), true);
        }

        /// Enter/leave true fullscreen for a tab (borderless window with
        /// the Chrome UI hidden). Driven by the WebView2
        /// ContainsFullScreenElementChanged host event (re-queried live
        /// in the event arm); idempotent.
        fn set_tab_fullscreen(&mut self, id: u64, active: bool) {
            if active {
                // Only the live active tab may put the window in
                // fullscreen: stale events from a closed/replaced webview
                // or a background tab must never hide the Chrome UI.
                if self.active_id != id
                    || !self.tabs.iter().any(|t| t.id == id)
                {
                    return;
                }
                if self.fullscreen_tab == Some(id) {
                    return;
                }
                self.fullscreen_tab = Some(id);
                self.window
                    .set_fullscreen(Some(Fullscreen::Borderless(None)));
            } else if self.fullscreen_tab == Some(id) {
                self.fullscreen_tab = None;
                self.window.set_fullscreen(None);
            } else {
                return;
            }
            self.layout();
            if active && self.fullscreen_tab == Some(id) {
                // The UI surface is hidden in fullscreen. If the user
                // entered fullscreen from the UI (F11 with focus in the
                // tab strip/omnibox), keyboard focus must move to the
                // page surface or F11/Esc would go to a hidden webview
                // and could not exit fullscreen.
                if let Some(wv) = self.tab_mut(id).and_then(|t| t.webview.as_ref()) {
                    let _ = wv.focus();
                }
            }
        }

        fn handle_page_shortcut(&mut self, tab_id: u64, body: &str) {
            let Ok(value) = serde_json::from_str::<Value>(body) else {
                return;
            };
            if value["cmd"].as_str() == Some("scrollpos") {
                let y = value["y"].as_i64().unwrap_or(0);
                let _ = self.proxy.send_event(UserEvent::PageScroll(tab_id, y));
                return;
            }
            // Drop queued IPC from a closed/replaced page webview: a stale
            // shortcut (e.g. close-tab) used to act on whatever tab is active
            // now, and stale context-menu items could mutate the wrong tab.
            if !self.tabs.iter().any(|t| t.id == tab_id) {
                debug_log(&format!(
                    "page ipc tab={tab_id} ignored (tab closed) cmd={}",
                    value["cmd"].as_str().unwrap_or("")
                ));
                return;
            }
            if value["cmd"].as_str() == Some("url-change") {
                let kind = value["kind"].as_str().unwrap_or("push").to_string();
                if let Some(url) = value["url"].as_str() {
                    if !url.is_empty() {
                        self.on_url_change(tab_id, &kind, url);
                    }
                }
                return;
            }
            if value["cmd"].as_str() == Some("tab-audio") {
                let audible = value["audible"].as_bool().unwrap_or(false);
                let muted = value["muted"].as_bool().unwrap_or(false);
                if let Some(tab) = self.tab_mut(tab_id) {
                    if tab.audible != audible || tab.muted != muted {
                        tab.audible = audible;
                        tab.muted = muted;
                        self.push_state();
                    }
                }
                return;
            }
            if value["cmd"].as_str() == Some("link-hover") {
                // Chrome status bar: the hovered link's target,
                // bottom-left. Only the active tab's webview ever
                // sees mouseovers, so no tab check is needed.
                let url = value["url"].as_str().unwrap_or("");
                let lit = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
                if let Some(ui) = &self.ui {
                    let _ = ui.evaluate_script(&format!(
                        "window.__chromeUi && window.__chromeUi.setStatusText({lit})"
                    ));
                }
                return;
            }
            if value["cmd"].as_str() == Some("find-count") {
                let text = value["text"].as_str().unwrap_or("").to_string();
                if self.find_status != text {
                    self.find_status = text;
                    self.push_state();
                }
                return;
            }
            if value["cmd"].as_str() == Some("yt-signin") {
                // Page-side YouTube banner Sign in: send the sender
                // tab through Google sign-in, landing back on
                // YouTube (real Chrome imports the sign-in state;
                // app-bound cookie encryption blocks that here).
                if self.tabs.iter().any(|t| t.id == tab_id) {
                    // Route through the shared activation path so popup
                    // dismissal, backdrop priming/clearing and prewarm state
                    // stay consistent with tab-click activation.
                    self.activate_tab_by_id(tab_id);
                    if let Some(wv) = self.tab_mut(tab_id).and_then(|t| t.webview.as_ref()) {
                        let _ = wv.load_url("https://accounts.google.com/ServiceLogin?continue=https%3A%2F%2Fwww.youtube.com%2F");
                        let _ = wv.focus();
                    }
                }
                return;
            }
            if value["cmd"].as_str() == Some("yt-nudge-dismiss") {
                write_yt_nudge_dismissed_marker();
                for tab in self.tabs.iter_mut() {
                    if let Some(wv) = tab.webview.as_ref() {
                        let _ = wv.evaluate_script(
                            "window.__rcYtDismissed = true; var __b = document.getElementById('rc-yt-banner'); if (__b) __b.remove();",
                        );
                    }
                }
                return;
            }
            if value["cmd"].as_str() == Some("fs-debug") {
                debug_log(&format!(
                    "fs-debug tab={tab_id} {}",
                    value["msg"].as_str().unwrap_or("")
                ));
                return;
            }
            if value["cmd"].as_str() == Some("save-page-html") {
                let html = value["html"].as_str().unwrap_or("").to_string();
                if !html.is_empty() {
                    self.save_page_html(tab_id, html);
                }
                return;
            }
            if value["cmd"].as_str() == Some("context-menu-dismiss") {
                self.page_menu_open = false;
                self.swallow_next_page_click = if value["swallow"].as_bool().unwrap_or(false) {
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(800))
                } else {
                    None
                };
                return;
            }
            // Backstop for the page-side click swallow: if the menu
            // was dismissed by an outside left-click, drop the next
            // page navigation IPC so that click cannot also activate
            // the link/button under the cursor.
            let cmd_str = value["cmd"].as_str().unwrap_or("");
            if let Some(until) = self.swallow_next_page_click {
                self.swallow_next_page_click = None;
                if std::time::Instant::now() <= until
                    && !matches!(cmd_str, "context-menu" | "context-menu-item" | "context-menu-dismiss" | "shortcut" | "scrollpos" | "url-change" | "fs-debug" | "yt-signin" | "yt-nudge-dismiss")
                {
                    debug_log("context menu: swallowed first page click after dismiss");
                    return;
                }
            }
            if value["cmd"].as_str() == Some("context-menu") {
                // Render the menu IN the page surface (always topmost
                // there) — the UI layer renders under page webviews in
                // DComp order, which made UI-layer menus invisible.
                let x = value["x"].as_f64().unwrap_or(0.0);
                let y = value["y"].as_f64().unwrap_or(0.0);
                let href = value["href"].as_str().unwrap_or("").to_string();
                let image = value["image"].as_str().unwrap_or("").trim().to_string();
                let text_sel = value["text"].as_str().unwrap_or("").to_string();
                let video = value["video"].as_bool().unwrap_or(false);
                let video_src = value["videoSrc"].as_str().unwrap_or("").trim().to_string();
                let video_controls = value["videoControls"].as_bool().unwrap_or(false);
                self.swallow_next_page_click = None;
                let (can_back, can_forward, page_url) =
                    match self.tabs.iter().find(|t| t.id == tab_id) {
                        Some(t) => (
                            t.hist_index.map(|i| i > 0).unwrap_or(false),
                            t.hist_index
                                .map(|i| i + 1 < t.history.len())
                                .unwrap_or(false),
                            t.url.clone(),
                        ),
                        None => (false, false, String::new()),
                    };
                let mut items: Vec<Value> = Vec::new();
                if !href.is_empty() {
                    items.push(json!({"label":"Open link in new tab","action":"open-tab-bg","arg":href}));
                    items.push(json!({"label":"Save link as\u{2026}","action":"save-link","arg":href}));
                    items.push(json!({"sep":true}));
                    items.push(json!({"label":"Copy link address","action":"copy-text","arg":href}));
                    items.push(json!({"sep":true}));
                }
                if !image.is_empty() {
                    items.push(json!({"label":"Open image in new tab","action":"open-tab-bg","arg":image}));
                    items.push(json!({"label":"Copy image address","action":"copy-text","arg":image}));
                    items.push(json!({"label":"Save image as\u{2026}","action":"save-image","arg":image}));
                    items.push(json!({"sep":true}));
                }
                if video {
                    if !video_src.is_empty() {
                        items.push(json!({"label":"Copy video address","action":"copy-text","arg":video_src}));
                    }
                    items.push(json!({"label":"Picture-in-Picture","action":"pip"}));
                    items.push(json!({"label": if video_controls { "Hide controls" } else { "Show controls" },"action":"video-controls"}));
                    items.push(json!({"sep":true}));
                }
                if !text_sel.trim().is_empty() {
                    items.push(json!({"label":"Copy selection","action":"copy-text","arg":text_sel}));
                    items.push(json!({"label":"Search Google for selection","action":"search-selection","arg":text_sel}));
                    items.push(json!({"sep":true}));
                }
                items.push(json!({"label":"Back","action":"back","disabled":!can_back,"shortcut":"Alt+Left"}));
                items.push(json!({"label":"Forward","action":"forward","disabled":!can_forward,"shortcut":"Alt+Right"}));
                items.push(json!({"label":"Reload","action":"reload","shortcut":"Ctrl+R"}));
                if href.is_empty() && !page_url.is_empty() {
                    items.push(json!({"sep":true}));
                    items.push(json!({"label":"Copy page URL","action":"copy-text","arg":page_url}));
                }
                let items_json = Value::Array(items).to_string();
                if let Some(wv) = self
                    .tabs
                    .iter()
                    .find(|t| t.id == tab_id)
                    .and_then(|t| t.webview.as_ref())
                {
                    set_phase(PHASE_CTX_MENU);
                    let script = format!(
                        "window.__rustChromePageMenu && window.__rustChromePageMenu({x:.1},{y:.1},{items_json})"
                    );
                    let _ = wv.evaluate_script(&script);
                }
                self.page_menu_open = true;
                popup_log(&format!("page context menu tab={tab_id} href={href} image={}", !image.is_empty()));
                return;
            }
            if value["cmd"].as_str() == Some("context-menu-item") {
                popup_log(&format!("ctx-item action={}", value["action"].as_str().unwrap_or("?")));
                self.page_menu_open = false;
                self.swallow_next_page_click = None;
                let action = value["action"].as_str().unwrap_or("").to_string();
                let arg = value["arg"].clone();
                match action.as_str() {
                    "open-tab-bg" => {
                        if let Some(u) = arg.as_str() {
                            self.open_tab_background(u.to_string());
                        }
                    }
                    "open-tab" => {
                        if let Some(u) = arg.as_str() {
                            let _ = self.create_tab(TabInit::Web(u.to_string()));
                        }
                    }
                    "copy-text" => {
                        if let Some(t) = arg.as_str() {
                            set_clipboard_text(t);
                        }
                    }
                    "save-image" | "save-link" => {
                        if let Some(u) = arg.as_str() {
                            self.start_save_as(tab_id, u);
                        }
                    }
                    "search-selection" => {
                        if let Some(t) = arg.as_str() {
                            let mut q = String::new();
                            for c in t.trim().chars() {
                                if c == ' ' {
                                    q.push('+');
                                } else if c.is_ascii_alphanumeric() || "-_.~".contains(c) {
                                    q.push(c);
                                } else {
                                    let mut buf = [0u8; 4];
                                    for b in c.encode_utf8(&mut buf).bytes() {
                                        q.push_str(&format!("%{b:02X}"));
                                    }
                                }
                            }
                            self.open_tab_background(format!("https://www.google.com/search?q={q}"));
                        }
                    }
                    "back" => self.history_go(-1),
                    "forward" => self.history_go(1),
                    "reload" => self.reload_active(),
                    "hard-reload" => self.hard_reload_active(),
                    "new-tab-page" => {
                        let r = self.create_tab(TabInit::Internal("newtab".into()));
                        popup_log(&format!("new-tab-page create_tab -> {r:?}"));
                    }
                    "pin-tab" | "unpin-tab" => {
                        if let Some(id) = arg.as_u64() {
                            self.toggle_pin_tab(id);
                        }
                    }
                    "close-tab" => {
                        if let Some(id) = arg.as_u64() {
                            if self.close_tab(id) {
                                self.persist_session();
                                self.push_state();
                            }
                        }
                    }
                    "close-other-tabs" => {
                        if let Some(id) = arg.as_u64() {
                            self.close_other_tabs(id);
                        }
                    }
                    "close-tabs-to-right" => {
                        if let Some(id) = arg.as_u64() {
                            self.close_tabs_to_right(id);
                        }
                    }
                    "duplicate-tab" => {
                        if let Some(id) = arg.as_u64() {
                            self.duplicate_tab(id);
                        }
                    }
                    "reload-tab" => {
                        if let Some(id) = arg.as_u64() {
                            if let Some(wv) = self
                                .tabs
                                .iter()
                                .find(|t| t.id == id)
                                .and_then(|t| t.webview.as_ref())
                            {
                                let _ = wv.reload();
                            }
                        }
                    }
                    "bm-open-all" => {
                        if let Some(urls) = arg.as_array() {
                            for u in urls {
                                if let Some(u) = u.as_str() {
                                    self.open_tab_background(u.to_string());
                                }
                            }
                        }
                    }
                    "bm-delete" => {
                        let guid = arg["guid"].as_str().map(|s| s.to_string());
                        let url = arg["url"].as_str().unwrap_or("").to_string();
                        let local = arg["local"].as_bool().unwrap_or(false);
                        if local {
                            self.local.starred.retain(|s| s.url != url);
                        } else if let Some(g) = guid {
                            if !self.local.hidden_bookmark_guids.contains(&g) {
                                self.local.hidden_bookmark_guids.push(g);
                            }
                        }
                        self.save_and_refresh();
                    }
                    _ => {}
                }
                return;
            }
            if value["cmd"].as_str() == Some("fullscreen") {
                let active = value["active"].as_bool().unwrap_or(false);
                if let Some(t) = self.tab_mut(tab_id) {
                    t.fs_js_state = Some(active);
                    t.fs_js_unix = unix_now();
                } else {
                    return; // stale IPC from a closed tab/webview
                }
                self.set_tab_fullscreen(tab_id, active);
                return;
            }
            // Link clicks from pages (Ctrl+click / middle-click) arrive as
        // {cmd:'open-tab'|'open-tab-bg', url} instead of a shortcut name.
        if let Some(url) = value["url"].as_str() {
            match value["cmd"].as_str() {
                Some("open-tab-bg") => {
                    self.open_tab_background(url.to_string());
                    return;
                }
                Some("open-tab") => {
                    let _ = self.create_tab(TabInit::Web(url.to_string()));
                    return;
                }
                _ => {}
            }
        }
        let action = value["action"].as_str().unwrap_or("");
            let ui_script = |app: &App, script: &str| {
                if let Some(ui) = &app.ui {
                    let _ = ui.evaluate_script(script);
                }
            };
            match action {
                "new-tab" => {
                    let _ = self.create_tab(TabInit::Internal("newtab".into()));
                }
                "new-incognito" => {
                    let _ = self.create_tab(TabInit::Internal("incognito".into()));
                }
                "close-tab" => {
                    let id = self.active_id;
                    if !self.close_tab(id) {
                        // stay running
                    }
                }
                "focus-omnibox" => ui_script(self, "window.__chromeUi && window.__chromeUi.focusOmnibox()"),
                "open-menu" => ui_script(self, "window.__chromeUi && window.__chromeUi.openMainMenu && window.__chromeUi.openMainMenu()"),
                "find" => {
                    ui_script(self, "window.__chromeUi && window.__chromeUi.showFind()");
                    if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                        let _ = wv.focus_parent();
                    }
                }
                "find-next" | "find-prev" => {
                    // Chrome Ctrl+G / Ctrl+Shift+G: next/previous
                    // match of the last query; reopen the find bar.
                    if !self.last_find_query.is_empty() {
                        ui_script(self, "window.__chromeUi && window.__chromeUi.showFind()");
                        let q = serde_json::to_string(&self.last_find_query).unwrap_or_else(|_| "\"\"".into());
                        let dir = if action == "find-prev" { -1 } else { 1 };
                        let _ = self.handle_ipc(&format!(r#"{{"cmd":"find","query":{},"dir":{}}}"#, q, dir));
                    }
                }
                "mute-tab" => {
                    let _ = self.handle_ipc(&format!(r#"{{"cmd":"mute-tab","id":{}}}"#, self.active_id));
                }
                "bookmark" => {
                    if let Some(tab) = self.active_tab() {
                        if tab.internal.is_none() && !tab.url.is_empty() {
                            let (url, title) = (tab.url.clone(), tab.title.clone());
                            self.toggle_bookmark(&url, &title);
                        }
                    }
                }
                "reload" => self.reload_active(),
                "hard-reload" => self.hard_reload_active(),
                "print" => {
                    if let Some(wv) = self.active_tab().and_then(|t| t.webview.as_ref()) {
                        let _ = wv.print();
                    }
                }
                "history" => {
                    let _ = self.handle_ipc(
                        r#"{"cmd":"open-internal","page":"history"}"#,
                    );
                }
                "downloads" => {
                    let _ = self.handle_ipc(
                        r#"{"cmd":"open-internal","page":"downloads"}"#,
                    );
                }
                "bookmarks" => {
                    let _ = self.handle_ipc(
                        r#"{"cmd":"open-internal","page":"bookmarks"}"#,
                    );
                }
                "prev-tab" => self.activate_neighbor(-1),
                "next-tab" => self.activate_neighbor(1),
                "reopen-closed" => {
                    let _ = self.handle_ipc(r#"{"cmd":"reopen-closed"}"#);
                }
                "zoom-in" => self.set_zoom(0.1, false),
                "zoom-out" => self.set_zoom(-0.1, false),
                "zoom-reset" => self.set_zoom(0.0, true),
                "back" => self.history_go(-1),
                "forward" => self.history_go(1),
                "toggle-fullscreen" => {
                    let _ = self.handle_ipc(r#"{"cmd":"toggle-fullscreen"}"#);
                }
                "stop" => {
                    let _ = self.handle_ipc(r#"{"cmd":"stop"}"#);
                }
                "devtools" => {
                    let _ = self.handle_ipc(r#"{"cmd":"devtools"}"#);
                }
                "save-page" => {
                    if let Some(wv) = self.tab_mut(tab_id).and_then(|t| t.webview.as_ref()) {
                        let _ = wv.evaluate_script("window.__rcSavePage && window.__rcSavePage()");
                    }
                }
                "home" => {
                    let _ = self.handle_ipc(r#"{"cmd":"home"}"#);
                }
                "toggle-bookmark-bar" => {
                    let _ = self.handle_ipc(r#"{"cmd":"toggle-bookmark-bar"}"#);
                }
                "view-source" => {
                    let _ = self.handle_ipc(r#"{"cmd":"view-source"}"#);
                }
                "tab-search" => {
                    ui_script(self, "window.__chromeUi && window.__chromeUi.openTabSearch()");
                }
                "clear-data" => {
                    let _ = self.handle_ipc(r#"{"cmd":"open-internal","page":"settings"}"#);
                }
                "close-window" | "quit" => {
                    // Route through the normal IPC quit path so
                    // Ok(true) reaches the event loop exit check.
                    let _ = self.proxy.send_event(UserEvent::Ipc(
                        r#"{"cmd":"close-window"}"#.to_string(),
                    ));
                }
                _ if action.starts_with("switch-tab-") => {
                    if let Ok(n) = action["switch-tab-".len()..].parse::<usize>() {
                        if (1..=9).contains(&n) {
                            let target = if n == 9 {
                                self.tabs.last().map(|t| t.id)
                            } else {
                                self.tabs.get(n - 1).map(|t| t.id)
                            };
                            if let Some(id) = target {
                                let _ = self.handle_ipc(&format!(
                                    r#"{{"cmd":"activate-tab","id":{id}}}"#
                                ));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    enum TabInit {
        Web(String),
        /// Web tab in the ephemeral incognito context.
        WebIncognito(String),
        /// Restored tab whose webview is created lazily on first
        /// activation (Chrome's discarded-session-tab behavior):
        /// url plus the title it had when the session was saved.
        WebDeferred(String, Option<String>),
        Internal(String),
    }

    fn reopen_path(path: &str) {
        let target = Path::new(path);
        let arg = if target.is_file() {
            format!("/select,{path}")
        } else if target.is_dir() {
            path.to_string()
        } else {
            match target.parent() {
                Some(p) => p.display().to_string(),
                None => path.to_string(),
            }
        };
        let _ = std::process::Command::new("explorer").arg(arg).spawn();
    }

    fn serve_app_request(
        request: Request<Vec<u8>>,
        profile_dir: Option<&Path>,
    ) -> Response<Cow<'static, [u8]>> {
        // Runs inside wry's WebResourceRequested COM callback: a panic
        // unwinding across that extern "system" boundary aborts the process.
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            serve_app_request_inner(request, profile_dir)
        })) {
            Ok(resp) => resp,
            Err(_) => {
                popup_log("PANIC recovered in serve_app_request");
                Response::builder()
                    .header(CONTENT_TYPE, "text/plain")
                    .status(500)
                    .body(Cow::Borrowed(b"internal error" as &[u8]))
                    .unwrap_or_else(|_| Response::new(Cow::Borrowed(b"internal error" as &[u8])))
            }
        }
    }

    fn serve_app_request_inner(
        request: Request<Vec<u8>>,
        profile_dir: Option<&Path>,
    ) -> Response<Cow<'static, [u8]>> {
        let path = request.uri().path().to_string();
        let (bytes, mime, status) = match path.as_str() {
            "/" | "/index.html" => (INDEX_HTML.as_bytes().to_vec(), "text/html; charset=utf-8", 200),
            "/styles.css" => (STYLES_CSS.as_bytes().to_vec(), "text/css; charset=utf-8", 200),
            "/app.js" => (APP_JS.as_bytes().to_vec(), "text/javascript; charset=utf-8", 200),
            "/favicon.ico" => (Vec::new(), "image/x-icon", 200),
            "/avatar.png" => match profile_dir.and_then(profile_sync::avatar_bytes) {
                Some(b) => (b, "image/png", 200),
                None => (Vec::new(), "image/png", 404),
            },
            _ if path.starts_with("/exticon/") => {
                let id = &path["/exticon/".len()..];
                match profile_dir.and_then(|p| profile_sync::extension_icon_bytes(p, id)) {
                    Some((b, m)) => (b, m, 200),
                    None => (Vec::new(), "image/png", 404),
                }
            }
            _ => (Vec::new(), "text/plain", 404),
        };
        debug_log(&format!(
            "serve path={path} status={status} bytes={} profile_dir={:?}",
            bytes.len(),
            profile_dir.map(|p| p.display().to_string())
        ));
        Response::builder()
            .header(CONTENT_TYPE, mime)
            .status(status)
            .body(Cow::Owned(bytes))
            .unwrap_or_else(|_| {
                Response::builder()
                    .status(500)
                    .body(Cow::Borrowed(b"internal error" as &[u8]))
                    .unwrap()
            })
    }

    pub fn run(initial_urls: Vec<String>) -> Result<(), String> {
        install_panic_hook();
        let instance_event = match claim_single_instance(&initial_urls) {
            Some(ev) => ev,
            // Another instance owns the window; it has been signalled
            // to unhide (background mode). Exit quietly.
            None => return Ok(()),
        };
        let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
        let proxy = event_loop.create_proxy();
        if instance_event != 0 {
            let waiter_proxy = proxy.clone();
            std::thread::spawn(move || loop {
                let rc = unsafe {
                    WaitForSingleObject(
                        instance_event as *const std::ffi::c_void,
                        u32::MAX,
                    )
                };
                if rc != 0 {
                    break;
                }
                // URL handoff from a second launch: open each as a
                // tab in the running window (Chrome behavior).
                let handoff = second_launch_path();
                if let Ok(text) = std::fs::read_to_string(&handoff) {
                    let _ = std::fs::remove_file(&handoff);
                    for line in text.lines().filter(|l| !l.trim().is_empty()).take(20) {
                        if waiter_proxy
                            .send_event(UserEvent::OpenTab(line.trim().to_string()))
                            .is_err()
                        {
                            break;
                        }
                    }
                }
                if waiter_proxy
                    .send_event(UserEvent::ShowMainWindow)
                    .is_err()
                {
                    break;
                }
            });
        }

        let local = profile_sync::load_local_state();

        // Compute the startup placement before creating the window, so
        // it is created directly on monitor 2 at the target DPI (no
        // first-move DPI change / shadow-inset overflow) and remains
        // hidden until the UI has loaded. Maximized state is deferred to
        // reveal: calling set_maximized on a hidden tao window invokes
        // ShowWindow(SW_MAXIMIZE), which would flash a blank window
        // while WebView2 is still initializing.
        let target_monitor = pick_monitor2(enumerate_display_monitors());
        let target_scale = target_monitor
            .as_ref()
            .and_then(|target| {
                event_loop
                    .available_monitors()
                    .find(|m| m.name().as_deref() == Some(target.name.as_str()))
                    .map(|m| m.scale_factor())
            })
            .unwrap_or(1.0);
        let startup_placement = target_monitor.as_ref().map(|target| {
            let place = plan_monitor2_placement(
                local.window_rect,
                local.window_maximized,
                target,
                target_scale,
            );
            debug_log(&format!(
                "startup placement monitor={} work={:?} rect=({},{} {}x{}) maximized={}",
                target.name, target.work, place.x, place.y, place.w, place.h, place.maximized
            ));
            place
        });
        let mut builder = WindowBuilder::new()
            .with_title("Google Chrome Rust")
            .with_background_color((32, 33, 36, 255))
            .with_visible(false)
            .with_decorations(false)
            .with_inner_size(LogicalSize::new(1366.0, 840.0))
            .with_min_inner_size(LogicalSize::new(640.0, 420.0));
        if let Some(place) = startup_placement {
            builder = builder
                .with_position(tao::dpi::PhysicalPosition::new(place.x, place.y))
                .with_inner_size(tao::dpi::PhysicalSize::new(place.w, place.h));
        }
        let window = builder
            .build(&event_loop)
            .map_err(|e| format!("failed to create window: {e}"))?;

        let pending_maximized = local.window_maximized;
        if let Some(place) = startup_placement {
            // tao adds invisible undecorated shadow insets to the outer
            // size; correct the outer rect exactly while still hidden.
            let hwnd = {
                use tao::platform::windows::WindowExtWindows;
                window.hwnd()
            };
            unsafe {
                const SWP_NOZORDER: u32 = 0x0004;
                const SWP_NOACTIVATE: u32 = 0x0010;
                const SWP_NOOWNERZORDER: u32 = 0x0200;
                let _ = SetWindowPos(
                    hwnd as *mut std::ffi::c_void,
                    std::ptr::null_mut(),
                    place.x,
                    place.y,
                    place.w as i32,
                    place.h as i32,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        } else if !local.window_maximized {
            // Fallback when monitor enumeration somehow failed: validate
            // the saved rect against tao's monitors so it cannot strand
            // off-screen.
            if let Some([x, y, w, h]) = local.window_rect {
                if w >= 400 && h >= 300 {
                    let on_screen = event_loop.available_monitors().any(|m| {
                        let p = m.position();
                        let s = m.size();
                        x + w > p.x && y + h > p.y && x < p.x + s.width as i32 && y < p.y + s.height as i32
                    });
                    if on_screen {
                        window.set_outer_position(tao::dpi::PhysicalPosition::new(x, y));
                        window.set_inner_size(tao::dpi::PhysicalSize::new(w as u32, h as u32));
                    }
                }
            }
        }

        // Read back the window's actual size: on a scaled display the
        // requested logical size may be clamped to the work area, and
        // laying out at the requested size would overflow the window.
        let scale = window.scale_factor();
        let physical = window.inner_size();
        let logical = physical.to_logical::<u32>(scale);
        let (init_width, init_height) = (logical.width.max(1), logical.height.max(1));
        let (_init_phys_w, _init_phys_h) = (physical.width.max(1), physical.height.max(1));
        debug_log(&format!(
            "startup scale={scale} physical={:?} logical={init_width}x{init_height}",
            window.inner_size()
        ));

        let profile_dir = profile_sync::find_chrome_user_data()
            .map(|ud| profile_sync::find_profile_dir(&ud));

        let dl_prefs = std::sync::Arc::new(std::sync::RwLock::new((
            local
                .download_dir
                .as_ref()
                .filter(|s| !s.is_empty())
                .map(|s| PathBuf::from(s)),
            local.ask_where_download,
        )));

        // Placement may have resized/maximized the window; refresh
        // the init sizes so the first layout uses the real geometry.
        let init_phys_w = window.inner_size().width.max(1);
        let init_phys_h = window.inner_size().height.max(1);
        let init_logical = window.inner_size().to_logical::<u32>(window.scale_factor());
        let init_width = init_logical.width.max(1);
        let init_height = init_logical.height.max(1);
        // Start from the cheap empty base snapshot and let the sync
        // thread deliver the real Chrome-profile snapshot moments
        // later: parsing Chrome's History DB (~200ms+ on a large
        // profile) used to block the window's first paint.
        let base_snapshot = profile_sync::read_base_snapshot(None);
        let mut app = App {
            window,
            ui: None,
        ui_hwnd: None,
            tabs: Vec::new(),
            active_id: 0,
            next_id: 1,
            snapshot: profile_sync::merge_local_snapshot(&base_snapshot, &local),
            base_snapshot,
            snapshot_version: 1,
            last_push_sig: std::cell::RefCell::new(String::new()),
            last_sent_snap_ver: std::cell::Cell::new(0),
            history_dirty: false,
            last_state_save_unix: 0,
            last_resize_push_ms: 0,
            last_persist_write_ms: 0,
            session_dirty: false,
            bound_cache: std::cell::Cell::new((0.0, 0)),
            cursor_icon_code: std::cell::Cell::new(0),
            ui_expanded: false,
            ui_expand_css_h: std::cell::Cell::new(0.0),
            bg_dark_applied: true,
            ui_applied_rect: None,
            ui_applied_visible: None,
            ui_applied_dsf: 0.0,
            ui_overlay_rects_css: Vec::new(),
            ui_region_key: None,
            internal_reveal_pending: None,
            internal_reveal_gen: 0,
            show_on_ui_loaded: true,
            win_rect_phys: startup_placement
                .map(|p| (p.x, p.y, p.w as i32, p.h as i32))
                .or_else(|| local.window_rect.map(|r| (r[0], r[1], r[2], r[3]))),
            win_maximized_cached: local.window_maximized,
            win_dirty: false,
            page_menu_open: false,
            prewarm_id: None,
            last_active_web: None,
            outgoing_keep_id: None,
            outgoing_keep_until_ms: 0,
            prev_active_internal: false,
            web_shrink_pending: false,
            web_shrink_at_ms: 0,
            state_push_deferred: std::cell::Cell::new(false),
            pending_maximized,
            hidden_probe_ms: std::cell::Cell::new(0),
            internal_backdrop: None,
            internal_backdrop_retired: None,
            swallow_next_page_click: None,
            local,
            profile_dir: profile_dir.clone(),
            extensions_path: None,
            ext_restaging: false,
            ext_restage_pending: false,
            ext_scroll_pending: std::collections::HashSet::new(),
            ext_scroll_y: std::collections::HashMap::new(),
            ext_scroll_gen: 0,
            ext_recreate_pending: None,
            downloads: Vec::new(),
            dl_ops: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            dl_push_at: std::time::Instant::now(),
            closed_tabs: Vec::new(),
            next_closed_group: 1,
            omni_editing: false,
            cursor_logical: None,
            last_drift_layout_ms: 0,
            fullscreen_tab: None,
            dl_prefs,
            ui_zoom_applied: -1.0,
            width: init_width,
            height: init_height,
            phys_w: init_phys_w,
            phys_h: init_phys_h,
            bound_scale: 0.0,
            scale,
            bookmark_bar_visible: true,
            find_status: String::new(),
            last_find_query: String::new(),
            smtc: None,
            smtc_last: std::cell::RefCell::new(None),
            proxy: proxy.clone(),
            initialized: false,
            pending_urls: initial_urls,
            web_context: std::cell::RefCell::new(wry::WebContext::new(Some(
                profile_sync::webview_data_dir(),
            ))),
            page_web_context: std::cell::RefCell::new(wry::WebContext::new(Some(
                profile_sync::webview_page_data_dir(),
            ))),
            page_web_context_fallback: std::cell::RefCell::new(wry::WebContext::new(Some(
                profile_sync::webview_fallback_data_dir(),
            ))),
            incognito_context: std::cell::RefCell::new(None),
            incognito_dir: std::cell::RefCell::new(None),
        };
        sweep_stale_incognito_dirs();
        app.init_smtc();

        // Sync thread: push a fresh snapshot whenever Chrome's profile
        // files change (also sends the first real snapshot promptly).
        {
            let sync_proxy = proxy.clone();
            std::thread::spawn(move || {
                let mut last_sig = String::new();
                let mut candidate_sig = String::new();
                let mut stable_polls = 0u32;
                let mut first = true;
                loop {
                    // First build goes out immediately (the window
                    // started on the empty base snapshot); later
                    // rebuilds keep the settle-before-build logic.
                    if first {
                        first = false;
                        last_sig = profile_sync::chrome_signature();
                        candidate_sig = last_sig.clone();
                        let snapshot = profile_sync::collect_base_snapshot();
                        if sync_proxy
                            .send_event(UserEvent::ProfileSync(snapshot, String::new()))
                            .is_err()
                        {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(2500));
                        continue;
                    }
                    // Cheap signature first (file stats): only pay for
                    // a full snapshot build (History DB copy + parse)
                    // once Chrome's files have SETTLED — real Chrome
                    // touches Preferences/History mtimes in bursts,
                    // and rebuilding on every burst spiked CPU jank.
                    let sig = profile_sync::chrome_signature();
                    if sig == candidate_sig {
                        stable_polls += 1;
                    } else {
                        candidate_sig = sig.clone();
                        stable_polls = 1;
                    }
                    if stable_polls >= 2 && sig != last_sig {
                        last_sig = sig;
                        let snapshot = profile_sync::collect_base_snapshot();
                        if sync_proxy.send_event(UserEvent::ProfileSync(
                            snapshot,
                            String::new(),
                        )).is_err() {
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(2500));
                }
            });
        }

        {
            let tick_proxy = proxy.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(10));
                if tick_proxy.send_event(UserEvent::IdleTick).is_err() {
                    break;
                }
            });
        }

        // Geometry watchdog: window resize / DPI changes do not always
        // reach us as window events (the system only reports DPI
        // changes to the top-level window, and a resize can arrive
        // with the previous monitor's scale factor). This polls the
        // window's real size and scale twice a second and re-applies
        // the surface layout whenever they drift, so the page always
        // fills the window exactly.
        {
            let geom_proxy = proxy.clone();
            std::thread::spawn(move || {
                let mut stalled = false;
                let mut storm = false;
                let mut hot_windows = 0u32;
                let mut last_cb_count = CALLBACK_COUNT.load(std::sync::atomic::Ordering::Relaxed);
                let mut last_cb_ms = unix_now_ms();
                let mut last_kind_counts = [0u64; 7];
                let mut kind_accum = [0u64; 7];
                loop {
                    std::thread::sleep(Duration::from_millis(500));
                    // Stall watchdog: if the main loop heartbeat has
                    // not advanced for >4s the UI thread is blocked
                    // somewhere — log the breadcrumb phase once per
                    // stall episode so the next freeze is diagnosable
                    // from popup-debug.log alone.
                    let now_ms = unix_now_ms();
                    let last_beat = HEARTBEAT_MS.load(std::sync::atomic::Ordering::Relaxed);
                    if last_beat > 0 && now_ms.saturating_sub(last_beat) > 4000 {
                        if !stalled {
                            stalled = true;
                            popup_log(&format!(
                                "STALL phase={} age_ms={} (main loop unresponsive)",
                                phase_name(PHASE.load(std::sync::atomic::Ordering::Relaxed)),
                                now_ms - last_beat
                            ));
                        }
                    } else {
                        stalled = false;
                    }
                    // Flood detector: keyed on measured GeomTick
                    // queue lag, not raw callback rate (tao expands
                    // each OS message into several callbacks, so
                    // benign fast input legitimately hits 1000s/s
                    // once handlers are cheap). Sustained lag means
                    // expensive handlers are starving the loop while
                    // the heartbeat stays fresh.
                    let cb_now = CALLBACK_COUNT.load(std::sync::atomic::Ordering::Relaxed);
                    let elapsed_s = now_ms.saturating_sub(last_cb_ms).max(1) as f64 / 1000.0;
                    let rate = cb_now.saturating_sub(last_cb_count) as f64 / elapsed_s;
                    last_cb_count = cb_now;
                    last_cb_ms = now_ms;
                    let kinds_now = [
                        KIND_RESIZED.load(std::sync::atomic::Ordering::Relaxed),
                        KIND_MOVED.load(std::sync::atomic::Ordering::Relaxed),
                        KIND_CURSOR.load(std::sync::atomic::Ordering::Relaxed),
                        KIND_WHEEL.load(std::sync::atomic::Ordering::Relaxed),
                        KIND_USER.load(std::sync::atomic::Ordering::Relaxed),
                        KIND_FOCUS.load(std::sync::atomic::Ordering::Relaxed),
                        KIND_OTHER.load(std::sync::atomic::Ordering::Relaxed),
                    ];
                    for i in 0..7 {
                        kind_accum[i] += kinds_now[i].saturating_sub(last_kind_counts[i]);
                        last_kind_counts[i] = kinds_now[i];
                    }
                    let lag = GEOMTICK_LAG_MS.load(std::sync::atomic::Ordering::Relaxed);
                    if lag > 250 {
                        hot_windows += 1;
                        if hot_windows >= 3 && !storm {
                            storm = true;
                            let mut pairs: Vec<(u64, &str)> = kind_accum
                                .iter()
                                .zip(KIND_NAMES.iter())
                                .map(|(c, n)| (*c, *n))
                                .filter(|(c, _)| *c > 0)
                                .collect();
                            pairs.sort_by(|a, b| b.0.cmp(&a.0));
                            let kinds_s = pairs
                                .iter()
                                .take(3)
                                .map(|(c, n)| format!("{n}={c}"))
                                .collect::<Vec<_>>()
                                .join(" ");
                            popup_log(&format!(
                                "LAG geomtick_wait_ms={lag} callbacks/s={rate:.0} phase={} kinds[{kinds_s}] (event loop starved)",
                                phase_name(PHASE.load(std::sync::atomic::Ordering::Relaxed))
                            ));
                        }
                    } else {
                        hot_windows = 0;
                        if lag < 50 {
                            storm = false;
                            kind_accum = [0; 7];
                        }
                    }
                    if geom_proxy.send_event(UserEvent::GeomTick(now_ms)).is_err() {
                        break;
                    }
                }
            });
        }

        // Runtime extension execution in WebView2 (via wry's
        // AddBrowserExtension) is ON by default: enabled MV3 extensions
        // are staged as real copies (see profile_sync::stage_extensions)
        // and loaded into each page webview's environment. Two details
        // make this work on this machine's WebView2 runtime:
        //  - page webviews use a different WebView2 data folder than the
        //    UI surface (a second environment with different options
        //    against the same folder never finishes creation), and
        //  - staged extensions are copies, not junctions into Chrome's
        //    locked profile (loads through junctions silently fail).
        // CHROME_RUST_NO_EXTENSIONS=1 disables runtime loading (the
        // extensions are still listed/synced in the UI);
        // CHROME_RUST_EXT_RUNTIME=0 also disables it;
        // CHROME_RUST_EXT_TEST_ID=<id> / CHROME_RUST_EXT_PATH=<dir>
        // restrict/override what is loaded (debugging).
        let runtime_on = !matches!(std::env::var("CHROME_RUST_NO_EXTENSIONS").as_deref(), Ok("1"))
            && !matches!(std::env::var("CHROME_RUST_EXT_RUNTIME").as_deref(), Ok("0"));
        if runtime_on {
            if let Some(dir) = &profile_dir {
                let mut exts = profile_sync::read_extensions(dir, &app.local);
                if let Ok(only) = std::env::var("CHROME_RUST_EXT_TEST_ID") {
                    exts.retain(|e| e.id == only);
                }
                if let Ok(p) = std::env::var("CHROME_RUST_EXT_PATH") {
                    app.extensions_path = Some(std::path::PathBuf::from(p));
                } else {
                    app.extensions_path = profile_sync::stage_extensions(dir, &exts);
                }
            }
        }
        debug_log(&format!(
            "extensions runtime: on={runtime_on} path={:?}",
            app.extensions_path.as_ref().map(|p| p.display().to_string())
        ));

        debug_log("before make_ui_webview");
        let before_children = webview_child_handles(app.window_hwnd());
        app.ui = Some(app.make_ui_webview(profile_dir)?);
        app.ui_hwnd = webview_child_handles(app.window_hwnd())
            .into_iter()
            .find(|h| !before_children.contains(h));
        debug_log(&format!("ui webview created hwnd={:?}", app.ui_hwnd));

        // NOTE: initial tabs are created inside the event loop (on the
        // Init event below), not here. Creating a second WebView before
        // the loop starts deadlocks: its controller-completion callback
        // needs the main thread to pump messages, which only happens
        // once the loop is running.

        event_loop.run(move |event, _, control_flow| {
            *control_flow = ControlFlow::Wait;
            // Tao dispatches this closure from its extern "system" window
            // procedure: a panic escaping it aborts the process. Catch it,
            // log it, and keep the UI alive for this iteration.
            let iteration = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            heartbeat();
            CALLBACK_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match &event {
                Event::WindowEvent { event: WindowEvent::Resized(_), .. } => {
                    KIND_RESIZED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Event::WindowEvent { event: WindowEvent::Moved(_), .. } => {
                    KIND_MOVED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Event::WindowEvent { event: WindowEvent::CursorMoved { .. }, .. } => {
                    KIND_CURSOR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Event::WindowEvent { event: WindowEvent::MouseWheel { .. }, .. } => {
                    KIND_WHEEL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Event::WindowEvent { event: WindowEvent::Focused(_), .. } => {
                    KIND_FOCUS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Event::UserEvent(_) => {
                    KIND_USER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                _ => {
                    KIND_OTHER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            // Default breadcrumb for arms that set no phase of
            // their own (window events, title/nav ticks): a stall
            // here still names something useful instead of "idle".
            set_phase(PHASE_IPC);
            match event {
                Event::NewEvents(StartCause::Init) => {
                    debug_log("init event");
                    if !app.initialized {
                        app.initialized = true;
                        let urls = std::mem::take(&mut app.pending_urls);
                        let mut created_any = false;
                        // Chrome-like session restore: reopen the tabs
                        // from the last run (explicit launch URLs are
                        // then opened on top, as new active tabs).
                        let saved_tabs = std::mem::take(&mut app.local.session_tabs);
                        let saved_active = app.local.session_active;
                        // Settings > On startup (mirrored from the
                        // Chrome profile's session pref, local
                        // Settings choice wins): "newtab" skips
                        // session restore; "urls" opens the
                        // configured pages instead. (CLI URLs still
                        // open on top as before.) Chrome's default
                        // is "newtab" — previous tabs stay
                        // restorable via Ctrl+Shift+T / Recently
                        // closed, exactly like Chrome.
                        let startup_mode = {
                            let m = app.snapshot.profile.startup_mode.clone();
                            if m.is_empty() {
                                "newtab".to_string()
                            } else {
                                m
                            }
                        };
                        let startup_urls = if startup_mode == "urls" {
                            app.snapshot.profile.startup_urls.clone()
                        } else {
                            Vec::new()
                        };
                        let skip_saved = startup_mode == "newtab" || !startup_urls.is_empty();
                        // Load the persisted Recently-closed entries.
                        // Each entry groups tabs closed together;
                        // legacy entries (group 0, from older builds)
                        // get their own group. When the previous
                        // session isn't being reopened, its tabs are
                        // appended as ONE grouped entry (like Chrome's
                        // closed window / "Restore pages?" session) so
                        // one Ctrl+Shift+T / Restore button brings the
                        // whole session back together.
                        let mut loaded_closed: Vec<ClosedTab> = Vec::new();
                        let mut next_group = 1u32;
                        for c in &app.local.closed_tabs {
                            if c.group >= next_group {
                                next_group = c.group.saturating_add(1).max(1);
                            }
                        }
                        for c in &app.local.closed_tabs {
                            let group = if c.group == 0 {
                                let g = next_group;
                                next_group = next_group.saturating_add(1).max(1);
                                g
                            } else {
                                c.group
                            };
                            loaded_closed.push(ClosedTab {
                                url: c.url.clone(),
                                title: c.title.clone(),
                                internal: c.internal.clone(),
                                group,
                                active: c.active,
                                session: c.session,
                                pinned: c.pinned,
                                zoom: if c.zoom > 0.0 { c.zoom } else { 1.0 },
                            });
                        }
                        app.closed_tabs = loaded_closed;
                        // Enforce the entry cap even for restored/migrated
                        // persisted state (a corrupt or older state file
                        // could otherwise leave an unbounded list).
                        let closed_before_trim = app.closed_tabs.len();
                        app.trim_closed_tabs(25);
                        if app.closed_tabs.len() != closed_before_trim {
                            app.persist_closed_tabs();
                        }
                        if skip_saved {
                            // Seed the previous session as ONE exact group
                            // (same tabs, order, active tab, pinned/zoom) so
                            // restoring brings back exactly the last tabs
                            // that were open. Blank New Tab placeholders are
                            // preserved when they were part of a real
                            // session; a session that was only a blank New
                            // Tab is not restorable (no noisy restore bubble).
                            let is_blank_ntp_tab = |st: &profile_sync::SessionTab| {
                                st.url.is_empty()
                                    && matches!(st.internal.as_deref(), None | Some("newtab"))
                            };
                            let has_meaningful = saved_tabs
                                .iter()
                                .any(|st| !is_transient_popup_url(&st.url) && !is_blank_ntp_tab(st));
                            if has_meaningful {
                                let session_group = next_group;
                                next_group = next_group.saturating_add(1).max(1);
                                let mut added = 0usize;
                                for (orig_idx, st) in saved_tabs.iter().enumerate() {
                                    if is_transient_popup_url(&st.url) {
                                        continue;
                                    }
                                    app.closed_tabs.push(ClosedTab {
                                        url: st.url.clone(),
                                        title: st.title.clone().unwrap_or_default(),
                                        internal: st.internal.clone(),
                                        group: session_group,
                                        active: orig_idx == saved_active,
                                        session: true,
                                        pinned: st.pinned,
                                        zoom: if st.zoom > 0.0 { st.zoom } else { 1.0 },
                                    });
                                    added += 1;
                                }
                                if added > 0 {
                                    if !app
                                        .closed_tabs
                                        .iter()
                                        .rev()
                                        .take(added)
                                        .any(|c| c.active)
                                    {
                                        if let Some(last) = app.closed_tabs.last_mut() {
                                            last.active = true;
                                        }
                                    }
                                    app.trim_closed_tabs(25);
                                    app.persist_closed_tabs();
                                }
                            }
                        }
                        app.next_closed_group = next_group.max(1);
                        let mut restored_active_id: Option<u64> = None;
                        for (orig_idx, st) in saved_tabs.iter().enumerate() {
                            if skip_saved {
                                break;
                            }
                            if is_transient_popup_url(&st.url) {
                                continue;
                            }
                            let is_active_tab = orig_idx == saved_active;
                            let init = match &st.internal {
                                Some(kind) => TabInit::Internal(kind.clone()),
                                None if !st.url.is_empty() => {
                                    // Chrome-like restore: only the
                                    // active tab gets a webview now;
                                    // the rest stay discarded until
                                    // first activation so their cold
                                    // loads (extensions included)
                                    // don't fight the active tab's
                                    // first paint. Pinned tabs are
                                    // the exception: Chrome loads
                                    // them at startup, so they stay
                                    // live across restarts.
                                    if is_active_tab || st.pinned {
                                        TabInit::Web(st.url.clone())
                                    } else {
                                        TabInit::WebDeferred(
                                            st.url.clone(),
                                            st.title.clone(),
                                        )
                                    }
                                }
                                None => continue,
                            };
                            // Build background tabs hidden so startup does
                            // not flip the active tab/surface for every
                            // restored tab (exact active uses orig_idx, not
                            // the post-skip creation count).
                            let result =
                                app.create_tab_inner(init, !is_active_tab);
                            match result {
                                Ok(new_id) => {
                                    created_any = true;
                                    if is_active_tab {
                                        restored_active_id = Some(new_id);
                                    }
                                    if let Some(t) =
                                        app.tabs.iter_mut().find(|t| t.id == new_id)
                                    {
                                        t.pinned = st.pinned;
                                        if st.zoom > 0.0 {
                                            t.zoom = st.zoom;
                                        }
                                        if let Some(wv) = &t.webview {
                                            let _ = wv.zoom(t.zoom);
                                        }
                                    }
                                }
                                Err(e) => {
                                    debug_log(&format!("session tab restore failed: {e}"));
                                }
                            }
                        }
                        if created_any && urls.is_empty() {
                            // The saved-active tab may have been
                            // deferred (index shift from skipped
                            // entries) — make sure the active tab
                            // actually has a webview before showing.
                            let id = restored_active_id
                                .filter(|id| app.tabs.iter().any(|t| t.id == *id))
                                .or_else(|| app.tabs.last().map(|t| t.id))
                                .unwrap_or(app.active_id);
                            app.active_id = id;
                            app.revive_tab_if_discarded(id);
                            app.layout();
                        }
                        for url in &startup_urls {
                            let result = if let Some(kind) = internal_from_chrome_url(url) {
                                app.create_tab(TabInit::Internal(kind.to_string()))
                            } else {
                                app.create_tab(TabInit::Web(url.clone()))
                            };
                            if let Err(e) = result {
                                debug_log(&format!("startup page failed: {e}"));
                            } else {
                                created_any = true;
                            }
                        }
                        for url in &urls {
                            let result = if let Some(kind) = internal_from_chrome_url(url) {
                                app.create_tab(TabInit::Internal(kind.to_string()))
                            } else {
                                app.create_tab(TabInit::Web(url.clone()))
                            };
                            if let Err(e) = result {
                                debug_log(&format!("initial tab failed: {e}"));
                            } else {
                                created_any = true;
                            }
                        }
                        if !created_any {
                            let _ = app.create_tab(TabInit::Internal("newtab".into()));
                        }
                        app.layout();
                        app.apply_ui_zoom();
                        app.push_state();
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    app.flush_local_state();
                    if app.local.background_mode.unwrap_or(false) {
                        // Keep running in the background (like Chrome's
                        // background apps mode); relaunching Google Chrome Rust
                        // unhides the window via the single-instance
                        // event. The sync thread keeps profile data fresh.
                        app.show_on_ui_loaded = false;
                        app.window.set_visible(false);
                    } else {
                        *control_flow = ControlFlow::Exit;
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::Resized(size),
                    ..
                } => {
                    // The payload can carry the *previous* monitor's
                    // scale factor while the window is moving between
                    // DPI contexts, so never trust it for the layout:
                    // re-derive everything from the window itself.
                    let scale = app.window.scale_factor();
                    let logical = size.to_logical::<u32>(scale);
                    debug_log(&format!(
                        "resized physical={size:?} scale={scale} logical={}x{}",
                        logical.width, logical.height
                    ));
                    app.capture_window_placement();
                    // push_state on every Resized event churned
                    // JSON serialization + evaluate_script at input
                    // rate during drags. Push only when geometry
                    // actually applied, throttled to 10/s; the next
                    // user event or GeomTick-era push catches up.
                    if app.sync_geometry() {
                        let now_ms = unix_now_ms();
                        if now_ms.saturating_sub(app.last_resize_push_ms) >= 100 {
                            app.last_resize_push_ms = now_ms;
                            app.push_state();
                        }
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::ScaleFactorChanged { .. },
                    ..
                } => {
                    // Window moved to a monitor with a different DPI
                    // scale: re-derive the logical size and re-layout
                    // every surface.
                    app.sync_geometry();
                    app.push_state();
                }
                Event::WindowEvent {
                    event: WindowEvent::Focused(true),
                    ..
                } => {
                    // Alt-Tab back in: refocus and re-assert any
                    // geometry/visibility that actually drifted
                    // (layout compares against real HWND state, so
                    // healthy surfaces stay untouched — no forced
                    // hide/show repaint flash on every activation).
                    app.layout();
                    if app.omni_editing {
                        // The user was mid-edit in the omnibox when
                        // the window lost activation (Alt-Tab):
                        // return keyboard focus to the UI surface
                        // so the edit (and its text) continues,
                        // Chrome-style, instead of the page
                        // webview stealing it.
                        if let Some(ui) = &app.ui {
                            let _ = ui.focus();
                        }
                    } else if let Some(wv) = app.active_tab().and_then(|t| t.webview.as_ref()) {
                        let _ = wv.focus();
                    }
                    if let Some(ui) = &app.ui {
                        let _ = ui.evaluate_script(
                            "window.__chromeUi && window.__chromeUi.resyncPopups && window.__chromeUi.resyncPopups()",
                        );
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::Moved(_),
                    ..
                } => {
                    // Position-only: record placement, but geometry
                    // (incl. cross-monitor DPI changes mid-drag) is
                    // re-derived by the 500ms GeomTick. Syncing here
                    // enumerated child windows on every drag tick.
                    app.capture_window_placement();
                }
                Event::WindowEvent {
                    event: WindowEvent::CursorMoved { position, .. },
                    ..
                } => {
                    let scale = app.window.scale_factor();
                    let logical = position.to_logical::<f64>(scale);
                    app.cursor_logical = Some((logical.x, logical.y));
                    // NOTE: no sync_geometry() here — CursorMoved fires
                    // continuously while the mouse moves, and syncing
                    // (child-window enumeration + drift checks + often
                    // a full layout) on every move was a major source
                    // of jank/flicker. The 500ms GeomTick watchdog
                    // picks up any missed resize/DPI change instead.
                }
                Event::WindowEvent {
                    event: WindowEvent::MouseWheel { delta, .. },
                    ..
                } => {
                    set_phase(PHASE_WHEEL);
                    // Wheel messages go to the focus window. With several
                    // WebView2 surfaces in one frameless window the page
                    // surface often is not the focus window (wry's focus
                    // forwarding only tracks one controller), so the wheel
                    // dies on the UI surface and pages won't scroll.
                    // Forward it to the active page webview, scrolling the
                    // container under the last known page cursor position
                    // (Chrome hit-tests the wheel the same way). When the
                    // page surface does have focus it receives the wheel
                    // natively and tao never sees this event — no double
                    // scrolling.
                    let (dx, dy): (f32, f32) = match delta {
                        MouseScrollDelta::PixelDelta(p) => (-p.x as f32, -p.y as f32),
                        MouseScrollDelta::LineDelta(x, y) => (-x * 56.0, -y * 56.0),
                        _ => (0.0, 0.0),
                    };
                    // Only forward when the cursor is actually over the
                    // page area — wheeling over the toolbar/bookmark bar
                    // must not scroll the page behind them (phantom
                    // scroll). Unknown position keeps legacy forwarding.
                    // Authoritative cursor position (GetCursorPos):
                    // tao's CursorMoved does not fire while the
                    // pointer is over a page child surface, so
                    // cursor_logical went stale and the gate could
                    // block forwarding — pages that then would not
                    // scroll at all (YouTube comments unreachable).
                    let over_page = {
                        let mut pt = [0i32; 2];
                        let got = unsafe {
                            GetCursorPos(pt.as_mut_ptr() as *mut std::ffi::c_void) != 0
                                && ScreenToClient(
                                    app.window_hwnd() as *mut std::ffi::c_void,
                                    pt.as_mut_ptr() as *mut std::ffi::c_void,
                                ) != 0
                        };
                        if got {
                            let logical_y = pt[1] as f64 / app.window.scale_factor();
                            app.fullscreen_tab.is_some()
                                || (logical_y >= 0.0
                                    && logical_y >= app.chrome_height() as f64)
                        } else {
                            match app.cursor_logical {
                                None => true,
                                Some((_, y)) => {
                                    app.fullscreen_tab.is_some()
                                        || y >= app.chrome_height() as f64
                                }
                            }
                        }
                    };
                    if over_page && (dy != 0.0 || dx != 0.0) {
                        if let Some(wv) = app.active_tab().and_then(|t| t.webview.as_ref()) {
                            // Mirror Chrome's wheel hit-testing:
                            // only real scroll containers (computed
                            // overflow auto/scroll/overlay) consume
                            // the wheel — overflow:hidden ancestors
                            // scrolled invisibly and ate every tick
                            // (the YouTube comments dead zone) — with
                            // scroll chaining: whatever a container
                            // could not absorb continues outward to
                            // the root scroller.
                            let script = format!(
                                "(() => {{ const dy={dy:.2}, dx={dx:.2}; \
                                 const pt = window.__rustChromeMouse || {{x: innerWidth/2, y: innerHeight/2}}; \
                                 let n = document.elementFromPoint(pt.x, pt.y); \
                                 let remX = dx, remY = dy; \
                                 while (n && n !== document.documentElement) {{ \
                                   if (n instanceof Element) {{ \
                                     const cs = getComputedStyle(n); \
                                     const canY = /(auto|scroll|overlay)/.test(cs.overflowY) && n.scrollHeight > n.clientHeight; \
                                     const canX = /(auto|scroll|overlay)/.test(cs.overflowX) && n.scrollWidth > n.clientWidth; \
                                     if ((canY && remY) || (canX && remX)) {{ \
                                       const st = n.scrollTop, sl = n.scrollLeft; \
                                       if (canY) n.scrollTop = st + remY; \
                                       if (canX) n.scrollLeft = sl + remX; \
                                       remY -= (n.scrollTop - st); remX -= (n.scrollLeft - sl); \
                                       if (!remY && !remX) return; \
                                     }} \
                                   }} \
                                   n = n.parentElement; \
                                 }} \
                                 if (remX || remY) window.scrollBy(remX, remY); }})()"
                            );
                            let _ = wv.evaluate_script(&script);
                        }
                    }
                }
                Event::UserEvent(UserEvent::UiLoaded) => {
                    // The UI page just finished loading: pushes sent
                    // before app.js defined window.__chrome were
                    // silently dropped by the evaluate guard, and the
                    // sig dedupe would then suppress the re-send —
                    // leaving the UI on its mock fallback state.
                    // Force this one through.
                    // A fresh UI document has no popups open: if the
                    // pre-reload document left the layer expanded,
                    // collapse it now - otherwise the transparent
                    // full-window UI surface would keep eating every
                    // page click while showing nothing.
                    if app.ui_expanded {
                        app.set_ui_expanded(false, 0.0);
                    }
                    *app.last_push_sig.borrow_mut() = String::new();
                    app.last_sent_snap_ver.set(0);
                    app.push_state();
                    if app.show_on_ui_loaded {
                        app.show_on_ui_loaded = false;
                        if app.pending_maximized {
                            app.pending_maximized = false;
                            // First reveal and maximize in one operation
                            // (tao's set_maximized -> SW_MAXIMIZE shows
                            // the window on monitor 2, already loaded).
                            app.window.set_maximized(true);
                            // Record tao's VISIBLE flag too: SW_MAXIMIZE
                            // showed the window without going through
                            // set_visible, and a later set_visible(false)
                            // would otherwise be a no-op.
                            app.window.set_visible(true);
                            if !app.sync_geometry() {
                                app.layout();
                            }
                        } else {
                            app.window.set_visible(true);
                            app.layout();
                        }
                        app.window.set_focus();
                    }
                }
                Event::UserEvent(UserEvent::Ipc(body)) => {
                    set_phase(PHASE_IPC);
                    match app.handle_ipc(&body) {
                        Ok(true) => *control_flow = ControlFlow::Exit,
                        Ok(false) => {}
                        Err(e) => eprintln!("IPC error: {e}"),
                    }
                }
                Event::UserEvent(UserEvent::PageShortcut(id, body)) => {
                    set_phase(PHASE_PAGE_IPC);
                    let was_last = app.tabs.len() == 1;
                    app.handle_page_shortcut(id, &body);
                    if was_last && app.tabs.is_empty() {
                        app.flush_local_state();
                        *control_flow = ControlFlow::Exit;
                    }
                }
                Event::UserEvent(UserEvent::FullscreenChanged(id, reported)) => {
                    // Ignore events from tabs/webviews that no longer exist
                    // (queued before close/navigation); set_tab_fullscreen
                    // also refuses stale/non-active tabs.
                    if app.tab_mut(id).is_none() {
                        debug_log(&format!(
                            "fs changed id={id} reported={reported} ignored (tab closed)"
                        ));
                    } else {
                        // The report is a snapshot from event time; re-query
                        // the live state so a stale event can't undo a newer
                        // enter/exit (events can queue behind each other).
                        let live = app
                            .tab_mut(id)
                            .and_then(|t| t.fs_core.clone())
                            .map(|core| {
                                let mut contains = Default::default();
                                let _ = unsafe { core.ContainsFullScreenElement(&mut contains) };
                                contains.as_bool()
                            })
                            .unwrap_or(reported);
                        let recent_js = app.tab_mut(id).and_then(|t| {
                            if t.fs_js_state.is_some() && unix_now().saturating_sub(t.fs_js_unix) <= 2 {
                                t.fs_js_state
                            } else {
                                None
                            }
                        });
                        if let Some(js) = recent_js {
                            if js != live {
                                debug_log(&format!(
                                    "fs changed id={id} reported={reported} live={live} ignored (page js={js})"
                                ));
                            } else {
                                app.set_tab_fullscreen(id, live);
                            }
                        } else {
                            debug_log(&format!(
                                "fs changed id={id} reported={reported} live={live}"
                            ));
                            app.set_tab_fullscreen(id, live);
                        }
                    }
                }
                Event::UserEvent(UserEvent::TabTitle(id, title)) => {
                    let tab_url = app.tab_mut(id).map(|tab| {
                        if !title.is_empty() {
                            tab.title = title.clone();
                        }
                        tab.url.clone()
                    });
                    if let Some(u) = &tab_url {
                        app.refine_visit_title(u, &title);
                    }
                    app.push_state();
                }
                Event::UserEvent(UserEvent::TabNavigated(id, url)) => {
                    // Real navigations clear the hovered-link status
                    // text (script url-change posts cover SPA pushes;
                    // this path covers document navigations).
                    if id == app.active_id {
                        if let Some(ui) = &app.ui {
                            let _ = ui.evaluate_script(
                                "window.__chromeUi && window.__chromeUi.setStatusText('')",
                            );
                        }
                    }
                    let mut visit: Option<(String, String)> = None;
                    if let Some(tab) = app.tab_mut(id) {
                        // View-source navigations may be reported with the
                        // prefix stripped; keep the flag (and the prefixed
                        // URL used for display/history) when this nav is
                        // the same underlying document we already track
                        // as view-source.
                        let was_vs = tab.view_source;
                        // A history traversal to a tracked entry knows
                        // its destination kind up front; a stripped nav
                        // report for the same underlying URL otherwise
                        // can't tell "reloaded view-source doc" from
                        // "went Back to the page itself".
                        let pending_vs = tab.pending_hist.and_then(|p| tab.history.get(p)).map(|e| e.starts_with("view-source:"));
                        tab.view_source = match pending_vs {
                            Some(is_vs) => is_vs || url.starts_with("view-source:"),
                            None => {
                                url.starts_with("view-source:")
                                    || (was_vs
                                        && tab
                                            .url
                                            .strip_prefix("view-source:")
                                            .map(|u| u == url.as_str())
                                            .unwrap_or(false))
                            }
                        };
                        let hist_url = if tab.view_source && !url.starts_with("view-source:") {
                            format!("view-source:{url}")
                        } else {
                            url.clone()
                        };
                        tab.url = hist_url.clone();
                        let pending_ok = tab.pending_hist.map_or(false, |p| {
                            p < tab.history.len()
                                && (tab.history[p] == hist_url
                                    || tab
                                        .hist_index
                                        .map(|i| (p as i32 - i as i32).abs() == 1)
                                        .unwrap_or(false))
                        });
                        if url == "about:blank" && tab.history.is_empty() && !pending_ok {
                            // Transient initial blank before the first real
                            // navigation; recording it would make the first
                            // Back press land on a blank page.
                        } else if pending_ok {
                            if let Some(pending) = tab.pending_hist.take() {
                                tab.hist_index = Some(pending);
                                if tab.history.get(pending) != Some(&hist_url) {
                                    if let Some(slot) = tab.history.get_mut(pending) {
                                        *slot = hist_url.clone();
                                    }
                                }
                            }
                        } else {
                            tab.pending_hist = None;
                            // Native traversal triggered without our
                            // history_go (e.g. page script history.back()):
                            // an adjacent-entry URL moves the index instead
                            // of pushing a duplicate entry.
                            let adjacent = match tab.hist_index {
                                Some(i) if i > 0 && tab.history.get(i - 1).map(|s| s == &hist_url).unwrap_or(false) => {
                                    Some(i - 1)
                                }
                                Some(i) if tab.history.get(i + 1).map(|s| s == &hist_url).unwrap_or(false) => {
                                    Some(i + 1)
                                }
                                _ => None,
                            };
                            if let Some(p) = adjacent {
                                tab.hist_index = Some(p);
                            } else {
                                let current = tab
                                    .hist_index
                                    .and_then(|i| tab.history.get(i))
                                    .cloned();
                                if current.as_deref() != Some(hist_url.as_str()) {
                                    let keep = tab.hist_index.map(|i| i + 1).unwrap_or(0);
                                    tab.history.truncate(keep);
                                    tab.history.push(hist_url.clone());
                                    tab.hist_index = Some(tab.history.len() - 1);
                                    while tab.history.len() > 300 {
                                        tab.history.remove(0);
                                        tab.hist_index =
                                            tab.hist_index.map(|i| i.saturating_sub(1));
                                    }
                                }
                            }
                        }
                        debug_log(&format!(
                            "hist tab={id} url={url} stack={:?} idx={:?}",
                            tab.history, tab.hist_index
                        ));
                        if tab.title.is_empty() || tab.title == host_of(&url) {
                            tab.title = host_of(&url);
                        }
                        if !tab.incognito {
                            visit = Some((tab.url.clone(), tab.title.clone()));
                        }
                    }
                    if let Some((u, t)) = &visit {
                        if !u.starts_with("view-source:") {
                            app.record_visit(u, t);
                        }
                    }
                    app.persist_session();
                    app.push_state();
                }
                Event::UserEvent(UserEvent::TabLoad {
                    id,
                    finished,
                    url,
                }) => {
                    if let Some(tab) = app.tab_mut(id) {
                        tab.loading = !finished;
                        if !url.is_empty() && url != "about:blank" {
                            tab.url = if tab.view_source && !url.starts_with("view-source:") {
                                format!("view-source:{url}")
                            } else {
                                url
                            };
                        }
                        if finished {
                            if let Some(y) = tab.pending_scroll.take() {
                                if let Some(wv) = tab.webview.as_ref() {
                                    let _ = wv.evaluate_script(&format!(
                                        "window.scrollTo(0,{y});"
                                    ));
                                }
                            }
                            // First-document fallback: wry's init-script
                            // registration can miss the first document of
                            // a webview born with with_url (see the guard
                            // at the top of PAGE_KEY_SCRIPT). Re-evaluating
                            // is a no-op on documents that got the script.
                            if tab.internal.is_none() {
                                if let Some(wv) = tab.webview.as_ref() {
                                    let _ = wv.evaluate_script(PAGE_KEY_SCRIPT);
                                    // Spawn the audio service now
                                    // (post-load) so per-app capture
                                    // shares see this webview's audio
                                    // path immediately. See
                                    // AUDIO_PRIME_SCRIPT.
                                    let _ = wv.evaluate_script(AUDIO_PRIME_SCRIPT);
                                }
                            }
                        }
                    }
                    app.push_state();
                }
                Event::UserEvent(UserEvent::OpenTab(url)) => {
                    if let Some(kind) = internal_from_chrome_url(&url) {
                        let _ = app.create_tab(TabInit::Internal(kind.to_string()));
                    } else {
                        let _ = app.create_tab(TabInit::Web(url));
                    }
                }
                Event::UserEvent(UserEvent::DownloadStarted { url, path }) => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "download".to_string());
                    app.downloads.push(DownloadEntry {
                        name,
                        url,
                        path: Some(path.display().to_string()),
                        status: "downloading".to_string(),
                        paused: false,
                        received: 0,
                        total: 0,
                    });
                    // Cap the list (oldest first) so long sessions do
                    // not grow it — and every push_state payload — forever.
                    while app.downloads.len() > 50 {
                        app.downloads.remove(0);
                    }
                    app.push_state();
                }
                Event::UserEvent(UserEvent::DownloadDone {
                    url,
                    path,
                    success,
                }) => {
                    // Pause() surfaces as an interrupted DownloadDone
                    // with success=false. When our pause flag is set
                    // that is not a failure: keep the entry downloading
                    // (paused) and keep the operation keyed for Resume.
                    let paused_hold = !success
                        && app
                            .downloads
                            .iter()
                            .rev()
                            .find(|d| d.url == url && d.status == "downloading")
                            .map(|d| d.paused)
                            .unwrap_or(false);
                    if !paused_hold {
                        if let Some(entry) = app
                            .downloads
                            .iter_mut()
                            .rev()
                            .find(|d| d.url == url && d.status == "downloading")
                        {
                            entry.status = if success {
                                "complete".to_string()
                            } else {
                                "failed".to_string()
                            };
                            if let Some(p) = &path {
                                entry.path = Some(p.display().to_string());
                            }
                        }
                        if let Ok(mut m) = app.dl_ops.lock() {
                            if let Some(p) = &path {
                                m.remove(&p.display().to_string());
                            }
                            // Always drop the URI key too: wry can report a
                            // failed/cancelled download with path=None, which
                            // previously left the operation in the map.
                            m.remove(&url);
                        }
                    }
                    app.push_state();
                }
                Event::UserEvent(UserEvent::DownloadProgress {
                    url,
                    path,
                    state,
                    received,
                    total,
                }) => {
                    let mut notify = false;
                    if let Some(entry) = app.downloads.iter_mut().rev().find(|d| {
                        (!path.is_empty() && d.path.as_deref() == Some(path.as_str()))
                            || (path.is_empty()
                                && d.url == url
                                && d.status == "downloading")
                    }) {
                        entry.received = received;
                        if total > 0 {
                            entry.total = total;
                        }
                        let was_paused = entry.paused;
                        // INTERRUPTED covers both Pause() and real
                        // failures; only Pause() (flag set by the
                        // pause arm) may read as paused. A genuine
                        // interruption without the flag falls through
                        // to DownloadDone, which marks it failed.
                        entry.paused = if state == "interrupted" {
                            was_paused
                        } else {
                            state == "paused"
                        };
                        notify = was_paused != entry.paused || state == "completed";
                    }
                    // Progress pushes throttled to ~2.5/sec (the
                    // BytesReceivedChanged callback fires per chunk).
                    if notify || app.dl_push_at.elapsed() >= Duration::from_millis(400) {
                        app.dl_push_at = std::time::Instant::now();
                        app.push_state();
                    }
                }
                Event::UserEvent(UserEvent::LiveSuggestions { id, items }) => {
                    if let Some(ui) = &app.ui {
                        let script = format!(
                            "window.__chromeUi && window.__chromeUi.onLiveSuggestions({}, {});",
                            id,
                            serde_json::to_string(&items).unwrap_or_else(|_| "[]".into())
                        );
                        let _ = ui.evaluate_script(&script);
                    }
                }
                Event::UserEvent(UserEvent::ProfileSync(snapshot, _sig)) => {
                    let was_bar_visible = app.bookmark_bar_visible;
                    debug_log(&format!(
                        "ProfileSync: base_hist={} base_ext={} base_bm={} sync_ok={}",
                        snapshot.history.len(),
                        snapshot.extensions.len(),
                        snapshot.bookmarks.len(),
                        snapshot.sync_ok
                    ));
                    // Keep the in-memory local state: this instance owns it
                    // and may hold throttled session/URL/history/placement
                    // edits not yet on disk. Reloading the file here used to
                    // silently clobber those unsaved edits whenever Chrome's
                    // profile files changed.
                    app.base_snapshot = profile_sync::stead_state_snapshot(
                        &app.base_snapshot,
                        snapshot,
                    );
                    app.refresh_snapshot();
                    // Remember healthy bookmarks/extensions/account
                    // in our own state.json (never in Chrome's
                    // files): if Chrome's profile is ever reset or
                    // read empty, merge_local_snapshot restores
                    // these instead of showing empty lists.
                    if profile_sync::remember_last_good(&mut app.local, &app.snapshot) {
                        if let Err(e) = profile_sync::save_local_state(&app.local) {
                            debug_log(&format!("remember_last_good save failed: {e}"));
                        }
                    }
                    // Only resize the webviews when the bookmark-bar
                    // strip actually appears/disappears — resizing on
                    // every sync repushed/repainted every page.
                    if app.bookmark_bar_visible != was_bar_visible {
                        app.layout();
                    }
                    app.push_state();
                }
                Event::UserEvent(UserEvent::ExtRestaged(path)) => {
                    app.extensions_path = path;
                    app.ext_restaging = false;
                    if app.ext_restage_pending {
                        app.ext_restage_pending = false;
                        app.begin_ext_restage();
                    } else {
                        app.begin_ext_recreate();
                    }
                    app.push_state();
                }
                Event::UserEvent(UserEvent::GeomTick(sent_ms)) => {
                    GEOMTICK_LAG_MS.store(
                        unix_now_ms().saturating_sub(sent_ms),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                    set_phase(PHASE_GEOM);
                    app.sync_geometry();
                }
                Event::UserEvent(UserEvent::SweepSurfaces) => {
                    let now = unix_now_ms();
                    let mut changed = false;
                    let mut next_rem: Option<u64> = None;
                    if app.outgoing_keep_id.is_some() {
                        if now >= app.outgoing_keep_until_ms {
                            app.outgoing_keep_id = None;
                            changed = true;
                        } else {
                            let rem = app.outgoing_keep_until_ms.saturating_sub(now);
                            next_rem = Some(next_rem.map_or(rem, |r: u64| r.min(rem)));
                        }
                    }
                    if app.web_shrink_pending {
                        if now >= app.web_shrink_at_ms {
                            app.web_shrink_pending = false;
                            changed = true;
                        } else {
                            let rem = app.web_shrink_at_ms.saturating_sub(now);
                            next_rem = Some(next_rem.map_or(rem, |r: u64| r.min(rem)));
                        }
                    }
                    if changed {
                        app.layout();
                        if app.state_push_deferred.get() && !app.web_shrink_pending {
                            app.state_push_deferred.set(false);
                            app.push_state();
                        }
                    }
                    if let Some(rem) = next_rem {
                        let proxy = app.proxy.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(rem + 20));
                            let _ = proxy.send_event(UserEvent::SweepSurfaces);
                        });
                    }
                }
                Event::UserEvent(UserEvent::RevealInternal { id, gen }) => {
                    if app.active_id == id
                        && app.internal_reveal_pending == Some(id)
                        && app.internal_reveal_gen == gen
                    {
                        app.internal_reveal_pending = None;
                        app.layout();
                        app.clear_internal_backdrop();
                    }
                }
                Event::UserEvent(UserEvent::IdleTick) => {
                    app.save_window_placement();
                    // Flush throttled SPA URL/title session drift once its
                    // 5s window elapses, even if no further event arrives.
                    app.persist_session();
                    if app.local.memory_saver.unwrap_or(true)
                        && app.ext_recreate_pending.is_none()
                    {
                        let threshold =
                            app.local.memory_saver_minutes.unwrap_or(30).max(1) as u64 * 60;
                        let now = unix_now();
                        let active = app.active_id;
                        let fs_tab = app.fullscreen_tab;
                        let mut changed = false;
                        for tab in app.tabs.iter_mut() {
                            // Never discard an audible tab (Chrome
                            // parity: playing music/video in the
                            // background must not be killed by the
                            // memory saver).
                            if tab.id == active
                                || tab.webview.is_none()
                                || tab.internal.is_some()
                                || tab.loading
                                || tab.audible
                                || fs_tab == Some(tab.id)
                                || app.internal_backdrop == Some(tab.id)
                                || app.prewarm_id == Some(tab.id)
                                || now.saturating_sub(tab.last_active_unix) <= threshold
                            {
                                continue;
                            }
                            if let (Some(core), Some(token)) = (&tab.fs_core, tab.fs_token) {
                                set_phase(PHASE_DISCARD);
                                let _ = unsafe {
                                    core.remove_ContainsFullScreenElementChanged(token)
                                };
                            }
                            if let Some(wv) = &tab.webview {
                                retire_surface(wv, tab.hwnd);
                            }
                            tab.fs_core = None;
                            tab.fs_token = None;
                            tab.webview = None;
                            tab.hwnd = None;
                            tab.applied_rect = None;
                            tab.applied_visible = None;
                            tab.applied_dsf = 0.0;
                            tab.audible = false;
                            tab.muted = false;
                            changed = true;
                            debug_log(&format!("memory saver: discarded tab {}", tab.id));
                        }
                        if changed {
                            app.push_state();
                        }
                    }
                }
                Event::UserEvent(UserEvent::ShowMainWindow) => {
                    // A second launch during startup must not reveal the
                    // window before the UI has loaded; UiLoaded will do it.
                    if !app.show_on_ui_loaded {
                        if app.window.is_minimized() {
                            app.window.set_minimized(false);
                        }
                        // Lay surfaces out while still hidden so the first
                        // visible frame already has the right geometry.
                        app.layout();
                        app.window.set_visible(true);
                        app.window.set_focus();
                        app.push_state();
                    }
                }
                Event::UserEvent(UserEvent::MediaToggle) => {
                    app.toggle_media();
                }
                Event::UserEvent(UserEvent::ExtScrollTimeout(gen)) => {
                    if app.ext_scroll_gen == gen
                        && app.ext_recreate_pending.is_none()
                        && !app.ext_scroll_pending.is_empty()
                    {
                        debug_log(&format!(
                            "ext-toggle scroll collection timed out ({} pending)",
                            app.ext_scroll_pending.len()
                        ));
                        app.start_ext_recreate_phase1();
                    }
                }
                Event::UserEvent(UserEvent::ExtRecreateNow) => {
                    app.finish_ext_recreate();
                }
                Event::UserEvent(UserEvent::PageScroll(id, y)) => {
                    if app.ext_scroll_pending.remove(&id) {
                        app.ext_scroll_y.insert(id, y);
                        if app.ext_scroll_pending.is_empty() {
                            app.start_ext_recreate_phase1();
                        }
                    }
                }
                _ => {}
            }
            }));
            if iteration.is_err() {
                popup_log("PANIC recovered in UI event loop");
            }
        })
    }

    #[cfg(test)]
    mod args_tests {
        use super::*;

        #[test]
        fn split_preserves_quoted_spaces() {
            let t = split_browser_args(
                "--auto-select-desktop-capture-source=\"Entire screen\"  --foo=bar",
            );
            assert_eq!(
                t,
                vec![
                    "--auto-select-desktop-capture-source=Entire screen".to_string(),
                    "--foo=bar".to_string()
                ]
            );
        }

        #[test]
        fn merge_always_disables_occlusion_and_unions_features() {
            let merged = merge_browser_args_from(
                Some("--disable-features=Foo,Bar --foo=\"a b\""),
                &[],
            );
            assert!(merged.contains("--disable-features="));
            let features = merged
                .split_whitespace()
                .find_map(|t| t.strip_prefix("--disable-features="))
                .unwrap();
            assert!(features.contains("Foo"));
            assert!(features.contains("Bar"));
            assert!(features.contains("AudioServiceOutOfProcess"));
            assert!(features.contains("CalculateNativeWinOcclusion"));
            assert!(merged.contains("--disable-backgrounding-occluded-windows"));
            assert!(merged.contains("--disable-renderer-backgrounding"));
            assert!(merged.contains("--disable-background-timer-throttling"));
            assert!(merged.contains("\"--foo=a b\""));
            // No duplicate switches when the user already supplied them.
            let again = merge_browser_args_from(Some(&merged), &[]);
            assert_eq!(again.matches("--disable-renderer-backgrounding").count(), 1);
            assert_eq!(again.matches("--disable-features=").count(), 1);
        }
    }
}
