/*
 * Chrome-identical browser chrome (tab strip, omnibox, bookmark bar,
 * menus, internal pages) rendered in a WebView2 UI surface.
 *
 * Native Rust owns the windows/webviews/tabs/profile-sync. This script is
 * a pure view: Rust pushes full state via window.__chrome.onState(...),
 * and user actions go back as JSON IPC commands via window.ipc.
 *
 * When opened without the native bridge (e.g. in a plain browser preview)
 * it falls back to mock state so the UI can be inspected standalone.
 */
"use strict";

/* ------------------------------------------------------------------ utils */
const $ = (s, r) => (r || document).querySelector(s);
const $$ = (s, r) => Array.from((r || document).querySelectorAll(s));
const esc = (s) =>
  String(s == null ? "" : s).replace(/[&<>"']/g, (c) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  }[c]));

const PATHS = {
  back: "M20 11H7.83l5.59-5.59L12 4l-8 8 8 8 1.41-1.41L7.83 13H20v-2z",
  fwd: "M12 4l-1.41 1.41L16.17 11H4v2h12.17l-5.58 5.59L12 20l8-8z",
  reload: "M17.65 6.35C16.2 4.9 14.21 4 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08c-.82 2.33-3.04 4-5.65 4-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z",
  stop: "M19 6.41 17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z",
  home: "M10 20v-6h4v6h5v-8h3L12 3 2 12h3v8z",
  star: "M12 17.27 18.18 21l-1.64-7.03L22 9.24l-7.19-.62L12 2 9.19 8.62 2 9.24l5.46 4.73L5.82 21z",
  starBorder: "M22 9.24l-7.19-.62L12 2 9.19 8.62 2 9.24l5.46 4.73L5.82 21 12 17.27 18.18 21l-1.63-7.03L22 9.24zM12 15.4l-3.76 2.27 1-4.28-3.32-2.88 4.38-.38L12 6.1l1.71 4.04 4.38.38-3.32 2.88 1 4.28L12 15.4z",
  lock: "M18 8h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2zm-6 9c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2zm3.1-9H8.9V6c0-1.71 1.39-3.1 3.1-3.1 1.71 0 3.1 1.39 3.1 3.1v2z",
  search: "M15.5 14h-.79l-.28-.27C15.41 12.59 16 11.11 16 9.5 16 5.91 13.09 3 9.5 3S3 5.91 3 9.5 5.91 16 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z",
  plus: "M19 13h-6v6h-2v-6H5v-2h6V5h2v6h6v2z",
  close: "M19 6.41 17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z",
  download: "M19 9h-4V3H9v6H5l7 7 7-7zM5 18v2h14v-2H5z",
  puzzle: "M20.5 11H19V7c0-1.1-.9-2-2-2h-4V3.5C13 2.12 11.88 1 10.5 1S8 2.12 8 3.5V5H4c-1.1 0-2 .9-2 2v3.8h1.5c1.49 0 2.7 1.21 2.7 2.7s-1.21 2.7-2.7 2.7H2V20c0 1.1.9 2 2 2h3.8v-1.5c0-1.49 1.21-2.7 2.7-2.7 1.49 0 2.7 1.21 2.7 2.7V22H17c1.1 0 2-.9 2-2v-4h1.5c1.38 0 2.5-1.12 2.5-2.5S21.88 11 20.5 11z",
  history: "M13 3a9 9 0 0 0-9 9H1l4 4 4-4H6a7 7 0 1 1 7 7 7 7 0 0 1-7-7H4a9 9 0 1 0 9-9zm-1 5v5l4.25 2.52.77-1.29-3.52-2.09V8H12z",
  bookmark: "M17 3H7c-1.1 0-2 .9-2 2v16l7-3 7 3V5c0-1.1-.9-2-2-2z",
  bookmarkBorder: "M17 3H7c-1.1 0-2 .9-2 2v16l7-3 7 3V5c0-1.1-.9-2-2-2zm0 15-5-2.18L7 18V5h10v13z",
  settings: "M19.14 12.94c.04-.3.06-.61.06-.94 0-.32-.02-.64-.07-.94l2.03-1.58a.49.49 0 0 0 .12-.61l-1.92-3.32a.49.49 0 0 0-.59-.22l-2.39.96c-.5-.38-1.03-.7-1.62-.94l-.36-2.54a.48.48 0 0 0-.48-.41h-3.84c-.24 0-.43.17-.47.41l-.36 2.54c-.59.24-1.13.57-1.62.94l-2.39-.96a.49.49 0 0 0-.59.22L2.74 8.87a.49.49 0 0 0 .12.61l2.03 1.58c-.05.3-.09.63-.09.94s.02.64.07.94l-2.03 1.58a.49.49 0 0 0-.12.61l1.92 3.32c.12.22.37.29.59.22l2.39-.96c.5.38 1.03.7 1.62.94l.36 2.54c.05.24.24.41.48.41h3.84c.24 0 .44-.17.47-.41l.36-2.54c.59-.24 1.13-.56 1.62-.94l2.39.96c.22.08.47 0 .59-.22l1.92-3.32a.49.49 0 0 0-.12-.61l-2.01-1.58zM12 15.6c-1.98 0-3.6-1.62-3.6-3.6s1.62-3.6 3.6-3.6 3.6 1.62 3.6 3.6-1.62 3.6-3.6 3.6z",
  trash: "M6 19c0 1.1.9 2 2 2h8c1.1 0 2-.9 2-2V7H6v12zM19 4h-3.5l-1-1h-5l-1 1H5v2h14V4z",
  folder: "M10 4H4c-1.1 0-1.99.9-1.99 2L2 18c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V8c0-1.1-.9-2-2-2h-8l-2-2z",
  check: "M9 16.17 4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z",
  chevronDown: "M7.41 8.59 12 13.17l4.59-4.58L18 10l-6 6-6-6z",
  chevronRight: "M10 6 8.59 7.41 13.17 12l-4.58 4.59L10 18l6-6z",
  chevronUp: "M7.41 15.41 12 10.83l4.59 4.58L18 14l-6-6-6 6z",
  print: "M19 8H5c-1.66 0-3 1.34-3 3v6h4v4h12v-4h4v-6c0-1.66-1.34-3-3-3zm-3 11H8v-5h8v5zm3-7c-.55 0-1-.45-1-1s.45-1 1-1 1 .45 1 1-.45 1-1 1zm-1-9H6v4h12V3z",
  zoomIn: "M15.5 14h-.79l-.28-.27C15.41 12.59 16 11.11 16 9.5 16 5.91 13.09 3 9.5 3S3 5.91 3 9.5 5.91 16 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14zm2.5-4h-2v2H8v-2H6v-2h2V6h2v2h2v2z",
  zoomOut: "M15.5 14h-.79l-.28-.27C15.41 12.59 16 11.11 16 9.5 16 5.91 13.09 3 9.5 3S3 5.91 3 9.5 5.91 16 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14zM7 9h5v2H7z",
  sync: "M12 4V1L8 5l4 4V6c3.31 0 6 2.69 6 6 0 1.01-.25 1.97-.7 2.8l1.46 1.46C19.54 15.03 20 13.57 20 12c0-4.42-3.58-8-8-8zm0 14c-3.31 0-6-2.69-6-6 0-1.01.25-1.97.7-2.8L5.24 7.74C4.46 8.97 4 10.43 4 12c0 4.42 3.58 8 8 8v3l4-4-4-4v3z",
  pin: "M16 9V4h1c.55 0 1-.45 1-1s-.45-1-1-1H7c-.55 0-1 .45-1 1s.45 1 1 1h1v5c0 1.66-1.34 3-3 3H4v2h6v6l1.5 1.5L13 20v-6h6v-2h-1c-1.66 0-3-1.34-3-3z",
  speaker: "M3 9v6h4l5 5V4L3 9zm13.5 3c0-1.77-1.02-3.29-2.5-4.03v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77s-2.99-7.86-7-8.77z",
  globe: "M11.99 2C6.47 2 2 6.48 2 12s4.47 10 9.99 10C17.52 22 22 17.52 22 12S17.52 2 11.99 2zm6.93 6h-2.95a15.65 15.65 0 0 0-1.38-3.56A8.03 8.03 0 0 1 18.92 8zM12 4.04c.83 1.2 1.48 2.53 1.91 3.96h-3.82c.43-1.43 1.08-2.76 1.91-3.96zM4.26 14C4.1 13.36 4 12.69 4 12s.1-1.36.26-2h3.38c-.08.66-.14 1.32-.14 2 0 .68.06 1.34.14 2H4.26zm.82 2h2.95c.32 1.25.78 2.45 1.38 3.56A7.987 7.987 0 0 1 5.08 16zm2.95-8H5.08a7.987 7.987 0 0 1 4.33-3.56A15.65 15.65 0 0 0 8.03 8zM12 19.96c-.83-1.2-1.48-2.53-1.91-3.96h3.82c-.43 1.43-1.08 2.76-1.91 3.96zm2.34-4.96c.08-.66.14-1.32.14-2 0-.68-.06-1.34-.14-2h3.38c.16.64.26 1.31.26 2s-.1 1.36-.26 2h-3.38zm.24 4.56c.6-1.11 1.06-2.31 1.38-3.56h2.95a8.03 8.03 0 0 1-4.33 3.56z",
  info: "M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 15h-2v-6h2v6zm0-8h-2V7h2v2z",
  external: "M19 19H5V5h7V3H5c-1.11 0-2 .9-2 2v14c0 1.1.89 2 2 2h14c1.1 0 2-.9 2-2v-7h-2v7zM14 3v2h3.59l-9.83 9.83 1.41 1.41L19 6.41V10h2V3h-7z",
  restoreIcon: "M19 3h-4.18C14.4 1.84 13.3 1 12 1c-3.31 0-6 2.69-6 6 0 .34.03.67.08 1H5c-1.1 0-2 .9-2 2v9c0 1.1.9 2 2 2h9c1.1 0 2-.9 2-2v-1.08C17.16 17.4 18 16.27 18 15V4c0-1.1-.9-2-2-2h-4zM12 3c2.76 0 5 2.24 5 5v11H5V9h1.9a7.7 7.7 0 0 1-.1-1C6.8 5.24 9.04 3 12 3z",
  tabStack: "M3 4h12v2H5v10H3V4zm4 4h14v12H7V8zm2 2v8h10v-8H9z",
  maximizeIcon: "M7 14H5v5h5v-2H7v-3zm-2-4h2V7h3V5H5v5zm12 7h-3v2h5v-5h-2v3zM14 5v2h3v3h2V5h-5z",
  incognito: "M12 3.5c3.5 0 6 2.6 6.3 6H5.7C6 6.6 8.5 3.5 12 3.5zM2 10.8h20v2.4H2zM5.8 15.6h4.4v1.8c0 1.2-1 2.1-2.2 2.1s-2.2-.9-2.2-2.1v-1.8zm8 0h4.4v1.8c0 1.2-1 2.1-2.2 2.1s-2.2-.9-2.2-2.1v-1.8z",
};
function icon(name, size) {
  const p = PATHS[name] || PATHS.globe;
  const st = size ? ` style="width:${size}px;height:${size}px"` : "";
  return `<svg viewBox="0 0 24 24"${st}><path d="${p}"/></svg>`;
}
function chromeLogoSvg(size) {
  const s = size || 16;
  return `<svg viewBox="0 0 24 24" style="width:${s}px;height:${s}px" aria-hidden="true">
    <path fill="#ea4335" d="M12 4.5 5.6 15.6a7.5 7.5 0 0 1 13.4-8.1L12 4.5z" transform="rotate(0 12 12)"/>
    <path fill="#fbbc05" d="M4.6 16.6 12 12l5.2 9A7.5 7.5 0 0 1 4.6 16.6z"/>
    <path fill="#34a853" d="M19.4 16.6 12 12l6.4-8.1a7.5 7.5 0 0 1 1 12.7z"/>
    <circle cx="12" cy="12.8" r="4.4" fill="#fff"/>
    <circle cx="12" cy="12.8" r="3.6" fill="#4285f4"/>
  </svg>`;
}

/* ------------------------------------------------------------- bridge */
const hasBridge = Boolean(window.ipc && window.ipc.postMessage);
function send(obj) {
  if (hasBridge) {
    window.ipc.postMessage(JSON.stringify(obj));
  } else {
    mockApply(obj);
  }
}

/* ------------------------------------------------------------- state */
let S = null;
let nativeReceived = false;
// snapVer of the last full state push merged into S. Light pushes are
// only safe to merge onto that exact snapshot; if a full push was lost
// (evaluate_script raced a reload) we must ignore the partial state and
// ask the host to resend instead of replacing S with a partial object.
let lastFullSnapVer = null;
let omniEditing = false;
// Chrome keeps an in-progress omnibox edit across a window
// Alt-Tab round-trip (text and focus); it only cancels the edit
// on an in-window blur (clicking the page), Escape, Enter, or a
// tab switch. omniDirty tracks "value differs from the URL we
// last synced in" so state pushes never clobber typed text.
let omniDirty = false;
let omniSyncedText = "";
let omniTabId = null;
let winBlurred = false;
let omniWasEditingAtWindowBlur = false;
let omniSavedSelStart = null;
let omniSavedSelEnd = null;
let omniRestoreSelection = false;
let omniSuggestions = [];
let omniSelected = -1;
let internalState = {
  historyQuery: "",
  bookmarksQuery: "",
  bookmarksRoot: "bookmark_bar",
  extensionsQuery: "",
  collapsedFolders: {},
  ntpQueries: {},
  settingsClearDone: false,
  settingsClear: { history: true, downloads: false, cookies: true, cache: true },
};

window.__chrome = {
  onState(state) {
    nativeReceived = true;
    const ver = state.snapVer ?? 0;
    // Light pushes (same snapVer) carry only volatile fields;
    // merge them into the existing state so the heavy arrays
    // (history/bookmarks/extensions) keep their identity and
    // downstream renderers can skip re-rendering unchanged data.
    if (state._light) {
      if (S && lastFullSnapVer === ver) {
        S.tabs = state.tabs;
        S.activeTabId = state.activeTabId;
        S.maximized = state.maximized;
        S.bookmarkBarVisible = state.bookmarkBarVisible;
        S.closedEntries = state.closedEntries;
        S.closedCount = state.closedCount;
        S.downloads = state.downloads;
        S.findStatus = state.findStatus;
        S.appVersion = state.appVersion;
        S.snapVer = ver;
      } else {
        // Never replace S with a partial light state: request a full
        // resend from the host and wait for it.
        send({ cmd: "resync-state" });
        return;
      }
    } else {
      S = state;
      lastFullSnapVer = ver;
      // A full push may carry fresher history (host refreshes the
      // snapshot lazily); rebuild an open omnibox dropdown from it.
      if (window.__omniReadyReady && !omniDrop.hidden) renderSuggestions();
    }
    renderAll();
  },
};

/* ------------------------------------------------------------- theme */
function hexToRgb(hex) {
  const h = String(hex || "").replace("#", "");
  if (h.length !== 6) return null;
  return [0, 2, 4].map((i) => parseInt(h.substr(i, 2), 16));
}
function rgbToHex(r, g, b) {
  const c = (v) => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, "0");
  return `#${c(r)}${c(g)}${c(b)}`;
}
function mix(hexA, hexB, t) {
  const a = hexToRgb(hexA), b = hexToRgb(hexB);
  if (!a || !b) return hexA;
  return rgbToHex(a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t);
}
function luminance(hex) {
  const rgb = hexToRgb(hex);
  if (!rgb) return 0.5;
  return (0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]) / 255;
}
let lastThemeKey = "";
function applyTheme(colorHex, darkHint) {
  const themeKey = `${colorHex}|${darkHint}`;
  if (themeKey === lastThemeKey) return;
  lastThemeKey = themeKey;
  const base = colorHex || (darkHint ? "#202124" : "#dee1e6");
  const dark = luminance(base) < 0.5;
  const root = document.documentElement.style;
  const set = (k, v) => root.setProperty(k, v);
  document.body.dataset.theme = dark ? "dark" : "light";
  if (dark) {
    const frame = mix(base, "#202124", 0.65);
    const toolbar = mix(frame, "#ffffff", 0.11);
    set("--frame", frame);
    set("--toolbar", toolbar);
    set("--tab-active", toolbar);
    set("--tab-inactive-hover", mix(frame, "#ffffff", 0.05));
    set("--omnibox-bg", mix(frame, "#ffffff", 0.015));
    set("--omnibox-focus-bg", mix(toolbar, "#ffffff", 0.05));
    set("--text", "#e8eaed");
    set("--text-dim", "#9aa0a6");
    set("--icon", "#bdc1c6");
    set("--hover", "rgba(255,255,255,0.08)");
    set("--active-press", "rgba(255,255,255,0.16)");
    set("--border", "rgba(255,255,255,0.12)");
    set("--surface", mix(frame, "#202124", 0.5));
    set("--surface-2", mix(mix(frame, "#202124", 0.5), "#ffffff", 0.06));
    set("--menu-bg", mix(toolbar, "#000000", 0.12));
    set("--accent", "#8ab4f8");
    set("--accent-fg", "#202124");
  } else {
    const frame = mix(base, "#dee1e6", 0.45);
    const toolbar = mix(frame, "#ffffff", 0.75);
    set("--frame", frame);
    set("--toolbar", toolbar);
    set("--tab-active", toolbar);
    set("--tab-inactive-hover", mix(frame, "#ffffff", 0.35));
    set("--omnibox-bg", "#f0f4f9");
    set("--omnibox-focus-bg", "#ffffff");
    set("--text", "#1f1f1f");
    set("--text-dim", "#5f6368");
    set("--icon", "#5f6368");
    set("--hover", "rgba(0,0,0,0.06)");
    set("--active-press", "rgba(0,0,0,0.12)");
    set("--border", "rgba(0,0,0,0.14)");
    set("--surface", "#ffffff");
    set("--surface-2", mix(frame, "#ffffff", 0.55));
    set("--menu-bg", "#ffffff");
    set("--accent", "#1a73e8");
    set("--accent-fg", "#ffffff");
  }
}

/* ------------------------------------------------------------- urls */
function hostOf(url) {
  try {
    return new URL(url).hostname;
  } catch (e) {
    return "";
  }
}
function displayUrl(url) {
  if (!url) return "";
  return url.replace(/^https?:\/\//, "").replace(/\/$/, "");
}
function faviconUrl(url) {
  const clean = (url || "").replace(/^view-source:/i, "");
  return `https://www.google.com/s2/favicons?domain_url=${encodeURIComponent(clean)}&sz=32`;
}
function looksLikeUrl(text) {
  const t = text.trim();
  if (!t || /\s/.test(t)) return false;
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(t)) return true;
  if (/^localhost(:\d+)?([/?#]|$)/i.test(t)) return true;
  if (/^\d{1,3}(\.\d{1,3}){3}(:\d+)?([/?#]|$)/.test(t)) return true;
  if (/^(chrome|about):/i.test(t)) return true;
  // domain.tld with at least one dot and a plausible TLD of 2+ letters
  const m = t.match(/^([\w-]+(\.[\w-]+)+)(:\d+)?([/?#].*)?$/);
  if (m) {
    const labels = m[1].split(".");
    const tld = labels[labels.length - 1];
    if (/^[a-zA-Z]{2,}$/.test(tld)) return true;
  }
  return false;
}
function suffixInput(text, suffix) {
  // Chrome Ctrl+Enter (.com) / Ctrl+Shift+Enter (.org): complete
  // a bare single-label host. Dotted hosts fall through to the
  // normal resolve path.
  const t = (text || "").trim();
  if (!t || /\s/.test(t) || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(t)) return null;
  const m = t.match(/^([^/?#]+)(.*)$/);
  if (!m) return null;
  const host = m[1];
  if (host.includes(".") && !host.endsWith(".")) return null;
  const h = host.endsWith(".") ? host.slice(0, -1) : host;
  return "https://" + h + suffix + m[2];
}
function resolveInput(text) {
  const t = (text || "").trim();
  if (!t) return null;
  if (/^(chrome|about):/i.test(t)) return t;
  if (looksLikeUrl(t)) {
    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:\/\//.test(t)) return t;
    if (/^localhost(:\d+)?([/?#]|$)/i.test(t) || /^\d{1,3}(\.\d{1,3}){3}/.test(t)) {
      return "http://" + t;
    }
    return "https://" + t;
  }
  let template =
    (S && S.profile && S.profile.search_url_template) ||
    "https://www.google.com/search?q={searchTerms}";
  template = template.replace("{google:baseURL}", "https://www.google.com/");
  template = template.replace("{google:baseUrl}", "https://www.google.com/");
  if (!template.includes("{searchTerms}")) {
    template = "https://www.google.com/search?q={searchTerms}";
  }
  return template.replace("{searchTerms}", encodeURIComponent(t));
}
function incognitoSvg(size) {
  const s = size || 16;
  return `<svg viewBox="0 0 24 24" style="width:${s}px;height:${s}px" fill="currentColor" aria-hidden="true"><path d="M12 3.5c3.5 0 6 2.6 6.3 6H5.7C6 6.6 8.5 3.5 12 3.5zM2 10.8h20v2.4H2zM5.8 15.6h4.4v1.8c0 1.2-1 2.1-2.2 2.1s-2.2-.9-2.2-2.1v-1.8zm8 0h4.4v1.8c0 1.2-1 2.1-2.2 2.1s-2.2-.9-2.2-2.1v-1.8z"/></svg>`;
}
function internalIcon(kind) {
  switch (kind) {
    case "incognito": return incognitoSvg(16);
    case "newtab": return chromeLogoSvg(16);
    case "history": return icon("history", 16);
    case "bookmarks": return icon("bookmark", 16);
    case "extensions": return icon("puzzle", 16);
    case "downloads": return icon("download", 16);
    case "settings": return icon("settings", 16);
    default: return icon("globe", 16);
  }
}
function internalTitle(kind) {
  return {
    newtab: "New Tab",
    incognito: "New Tab",
    history: "History",
    bookmarks: "Bookmarks",
    extensions: "Extensions",
    downloads: "Downloads",
    settings: "Settings",
  }[kind] || "New Tab";
}
function activeTab() {
  if (!S) return null;
  return S.tabs.find((t) => t.id === S.activeTabId) || S.tabs[0] || null;
}

/* Chrome-style "Recently closed" entries. The host groups tabs that
   were closed together (a single tab, or the previous session /
   window) and each entry is restored as a unit, newest first. */
function closedEntriesList() {
  if (S && Array.isArray(S.closedEntries)) return S.closedEntries;
  const legacy = (S && (S.closedTabs || [])) || [];
  return legacy.map((c) => ({ count: 1, session: false, tabs: [c] }));
}
function closedEntryTabLabel(c) {
  if (!c) return "";
  return c.internal ? internalTitle(c.internal) : (c.title || hostOf(c.url) || c.url || "New Tab");
}
function closedEntryLabel(e) {
  if (!e) return "";
  const n = e.count || (e.tabs || []).length || 0;
  if (n > 1) return `${n} tabs`;
  return closedEntryTabLabel((e.tabs || [])[0]);
}
function closedEntryTooltip(e) {
  return ((e && e.tabs) || []).map(closedEntryTabLabel).filter(Boolean).join("\n");
}
function closedEntryFavHtml(e, cls) {
  const tabs = (e && e.tabs) || [];
  const n = (e && e.count) || tabs.length || 0;
  let inner = "";
  if (n > 1) {
    inner = icon("tabStack", 16);
  } else {
    const c = tabs[0] || {};
    inner = c.internal
      ? internalIcon(c.internal)
      : `<img src="${esc(faviconUrl(c.url || ""))}" alt="" onerror="this.classList.add('fav-broken')">`;
  }
  return `<span class="closed-fav${cls ? " " + cls : ""}">${inner}</span>`;
}
function closedEntriesSig() {
  return JSON.stringify(closedEntriesList().map((e) => [
    e.count, !!e.session,
    (e.tabs || []).map((t) => [t.url || "", t.internal || "", t.title || ""]),
  ]));
}
function flattenBookmarks(nodes, out) {
  out = out || [];
  for (const n of nodes || []) {
    if (n.url) out.push(n);
    if (n.children) flattenBookmarks(n.children, out);
  }
  return out;
}
let bookmarkUrlSetCache = null;
let bookmarkUrlSetRef = null;
function allBookmarkUrls() {
  if (bookmarkUrlSetRef === S.bookmarks && bookmarkUrlSetCache) return bookmarkUrlSetCache;
  const set = new Set();
  for (const root of S.bookmarks || []) {
    for (const n of flattenBookmarks(root.children)) set.add(n.url);
  }
  bookmarkUrlSetCache = set;
  bookmarkUrlSetRef = S.bookmarks;
  return set;
}
function isBookmarked(url) {
  return allBookmarkUrls().has(url);
}

/* ------------------------------------------------------------- render */
let lastChromeOffset = "";
function renderAll() {
  if (!S) return;
  applyTheme(S.profile.theme_color, S.profile.dark_theme);
  const chromeOffset = (92 + (S.bookmarkBarVisible ? 30 : 0)) + "px";
  if (chromeOffset !== lastChromeOffset) {
    lastChromeOffset = chromeOffset;
    document.documentElement.style.setProperty("--chrome-offset", chromeOffset);
  }
  renderTabs();
  if (tsOpen) renderTabSearch();
  renderToolbar();
  renderBookmarkBar();
  renderInternal();
  renderRestoreBubble();
  renderWindowControls();
  const tab = activeTab();
  if (!tab || !tab.internal) setStatus("");
  const wantTitle = tab ? tab.title : "Google Chrome Rust";
  if (document.title !== wantTitle) document.title = wantTitle;
}

/* Chrome's "Restore pages?" bubble (shown after the previous session
   wasn't reopened): top-right of the content area, with a Restore
   button and X. Restores the previous-session entry as one unit. */
let restoreDismissed = false;
function renderRestoreBubble() {
  const el = $("#restore-bubble");
  if (!el) return;
  const tab = activeTab();
  const entries = closedEntriesList();
  const si = entries.findIndex((e) => e && e.session);
  if (!entries.length) restoreDismissed = false;
  if (!tab || tab.internal !== "newtab" || tab.incognito || si < 0 || restoreDismissed) {
    if (!el.hidden) {
      el.hidden = true;
      el.innerHTML = "";
      delete el.dataset.sig;
    }
    return;
  }
  const sig = si + "|" + closedEntriesSig();
  if (!el.hidden && el.dataset.sig === sig) return;
  el.dataset.sig = sig;
  el.hidden = false;
  el.innerHTML = `
    <div class="rb-head">
      <div class="rb-title">Restore pages?</div>
      <button id="restore-close" class="rb-x" type="button" title="Close" aria-label="Close">${icon("close", 16)}</button>
    </div>
    <div class="rb-body">Chrome didn't shut down correctly.</div>
    <div class="rb-actions">
      <button id="restore-btn" class="rb-btn" type="button">Restore</button>
    </div>`;
  $("#restore-close").addEventListener("click", () => {
    restoreDismissed = true;
    renderRestoreBubble();
  });
  $("#restore-btn").addEventListener("click", () => {
    restoreDismissed = true;
    const idx = closedEntriesList().findIndex((e) => e && e.session);
    if (idx >= 0) send({ cmd: "reopen-closed-index", index: idx });
    else send({ cmd: "reopen-closed" });
    renderRestoreBubble();
  });
}

function renderWindowControls() {
  const path = S.maximized ? PATHS.restoreIcon : PATHS.maximizeIcon;
  const maxIcon = $("#win-max-icon path");
  if (maxIcon && maxIcon.getAttribute("d") !== path) maxIcon.setAttribute("d", path);
  const wantTitle = S.maximized ? "Restore" : "Maximize";
  const winMax = $("#win-max");
  if (winMax && winMax.title !== wantTitle) winMax.title = wantTitle;
}

let lastTabsSig = "";
let lastEnsuredActiveId = null;
let lastRenderedActiveTabId = null;
/* Chrome: the tab strip scrolls when tabs overflow instead of
   clipping them unreachable. Wheel over the strip scrolls
   horizontally, arrow buttons appear at the strip ends, and
   the active tab is always scrolled into view. */
/* Chrome rich tab-hover card: page title + URL after a short
   hover dwell, replacing the plain native tooltip. */
let tabTipOpen = false;
let tabTipTimer = 0;
function hideTabTooltip() {
  clearTimeout(tabTipTimer);
  tabTipTimer = 0;
  if (tabTipOpen) {
    tabTipOpen = false;
    ungateReveal($("#tab-tooltip"));
    $("#tab-tooltip").hidden = true;
    syncPopupExpanded();
  }
}
function showTabTooltip(el) {
  const tip = $("#tab-tooltip");
  const title = el.dataset.tipTitle || "";
  const url = el.dataset.tipUrl || "";
  const titleEl = $("#tab-tip-title");
  const tipText = title || url;
  if (titleEl.textContent !== tipText) titleEl.textContent = tipText;
  const favEl = $("#tab-tip-fav");
  const fav = el.dataset.tipFav || "";
  const favDisplay = fav ? "" : "none";
  if (favEl.style.display !== favDisplay) favEl.style.display = favDisplay;
  if (fav && favEl.dataset.src !== fav) {
    favEl.dataset.src = fav;
    favEl.classList.remove("fav-broken");
    favEl.onerror = () => { favEl.classList.add("fav-broken"); };
    favEl.src = fav;
  }
  const urlEl = $("#tab-tip-url");
  if (urlEl.textContent !== url) urlEl.textContent = url;
  const urlDisplay = url && url !== title ? "" : "none";
  if (urlEl.style.display !== urlDisplay) urlEl.style.display = urlDisplay;
  if (tip.hidden) tip.hidden = false;
  const r = el.getBoundingClientRect();
  const tw = tip.offsetWidth || 200;
  const left = Math.max(4, Math.min(r.left, window.innerWidth - tw - 4)) + "px";
  const top = r.bottom + 6 + "px";
  if (tip.style.left !== left) tip.style.left = left;
  if (tip.style.top !== top) tip.style.top = top;
  // Gate AFTER positioning: before left/top are set the fixed tooltip sits
  // at its static layout position (possibly below the strip), which made
  // the fit check hide a tooltip that actually fits inside the strip.
  gateUntilExpanded(tip);
  tabTipOpen = true;
  syncPopupExpanded();
}
function armTabTooltip(el) {
  if (document.querySelector(".tab-dragging")) return;
  clearTimeout(tabTipTimer);
  tabTipTimer = setTimeout(() => showTabTooltip(el), 700);
}
// Background page WebViews stay suspended (controller hidden) so they
// don't render every tab at full speed. Hovering or pressing a tab
// pre-warms its hidden surface just before the click, keeping the
// switch instant without paying the CPU cost of warm background tabs.
let tabPrewarmTimer = 0;
let tabPrewarmId = null;
function prewarmTabNow(id) {
  if (!S || id === S.activeTabId) return;
  clearTimeout(tabPrewarmTimer);
  tabPrewarmId = id;
  send({ cmd: "prewarm-tab", id });
}
function queueTabPrewarm(id) {
  // Wake the hidden surface as soon as the pointer enters the tab:
  // software rendering (hw_accel off) needs the full hover dwell before
  // a click to have the first frame ready. Leaving cancels/cools it.
  prewarmTabNow(id);
}
window.addEventListener("blur", () => {
  if (tabPrewarmId != null) cancelTabPrewarm(tabPrewarmId);
});
function cancelTabPrewarm(id) {
  if (tabPrewarmId !== id) return;
  clearTimeout(tabPrewarmTimer);
  tabPrewarmId = null;
  if (!S || id !== S.activeTabId) send({ cmd: "cool-tab", id });
}
function ensureTabVisible(wrap, el) {
  if (!wrap || !el) return;
  const wr = wrap.getBoundingClientRect();
  const tr = el.getBoundingClientRect();
  if (tr.left < wr.left) wrap.scrollLeft -= wr.left - tr.left;
  else if (tr.right > wr.right) wrap.scrollLeft += tr.right - wr.right;
}
function updateTabScrollButtons() {
  const wrap = $("#tabs");
  if (!wrap) return;
  const max = wrap.scrollWidth - wrap.clientWidth;
  setVisible($("#tab-scroll-left"), max > 1 && wrap.scrollLeft > 1);
  setVisible($("#tab-scroll-right"), max > 1 && wrap.scrollLeft < max - 1);
}
// Active native tab drag (set on dragstart, cleared on dragend).
let tabDrag = null;
function isTabDragEvent(e) {
  const dt = e && e.dataTransfer;
  if (!dt) return false;
  const t = dt.types || [];
  for (let i = 0; i < t.length; i++) {
    if (t[i] === "application/x-rustchrome-tab") return true;
  }
  return false;
}
function tabStripContainsY(clientY) {
  const strip = document.getElementById("tabstrip");
  if (!strip) return false;
  const r = strip.getBoundingClientRect();
  return clientY >= r.top - 2 && clientY <= r.bottom + 2;
}
document.addEventListener("dragover", (e) => {
  if (!tabDrag || !isTabDragEvent(e) || !tabStripContainsY(e.clientY)) return;
  e.preventDefault();
  try { if (e.dataTransfer) e.dataTransfer.dropEffect = "move"; } catch (err) {}
  tabDrag.animate(tabDrag.insertAt(e.clientX));
}, false);
document.addEventListener("drop", (e) => {
  if (!tabDrag || !isTabDragEvent(e) || !tabStripContainsY(e.clientY)) return;
  e.preventDefault();
  e.stopPropagation();
  tabDrag.commit(tabDrag.insertAt(e.clientX));
}, true);
function renderTabs() {
  if (S.activeTabId !== lastRenderedActiveTabId) {
    lastRenderedActiveTabId = S.activeTabId;
    hideTabTooltip();
  }
  // Structural sig: tab ids (in order), internal kind, pinned.
  // Everything else — title, favicon, loading spinner, audible
  // speaker, discarded fade, active highlight — patches in place
  // below. Rebuilding the strip on loading/audio flips (every
  // navigation, every play/pause) recreated favicon <img>s
  // (decode flash), restarted spinners, dropped hover states,
  // and destroyed a tab element mid-drag. Pinned stays
  // structural because drag handlers close over tab.pinned.
  const sig = S.tabs
    .map((t) => [t.id, t.internal || "", t.pinned ? 1 : 0].join(","))
    .join(";");
  if (sig === lastTabsSig) {
    const wrap0 = $("#tabs");
    let ok = true;
    for (const tab of S.tabs) {
      const el = wrap0.querySelector(`[data-tab-id="${tab.id}"]`);
      if (!el) { ok = false; break; }
      const wantTitle = tab.title || "New Tab";
      const titleEl = el.querySelector(".tab-title");
      if (titleEl && titleEl.textContent !== wantTitle) titleEl.textContent = wantTitle;
      const tipTitle = tab.title || "";
      if (el.dataset.tipTitle !== tipTitle) el.dataset.tipTitle = tipTitle;
      const tipUrl = tab.url || (tab.internal ? internalTitle(tab.internal) : "");
      if (el.dataset.tipUrl !== tipUrl) el.dataset.tipUrl = tipUrl;
      const tipFav = tab.url && !tab.internal ? faviconUrl(tab.url) : "";
      if (el.dataset.tipFav !== tipFav) el.dataset.tipFav = tipFav;
      if (el.title) el.title = "";
      const isActive = tab.id === S.activeTabId;
      if (el.classList.contains("active") !== isActive) el.classList.toggle("active", isActive);
      const ariaSelected = isActive ? "true" : "false";
      if (el.getAttribute("aria-selected") !== ariaSelected) el.setAttribute("aria-selected", ariaSelected);
      if (el.classList.contains("tab-loading") !== !!tab.loading) el.classList.toggle("tab-loading", !!tab.loading);
      if (el.classList.contains("discarded") !== !!tab.discarded) el.classList.toggle("discarded", !!tab.discarded);
      if (el.classList.contains("audible") !== !!tab.audible) el.classList.toggle("audible", !!tab.audible);
      if (el.classList.contains("muted") !== !!tab.muted) el.classList.toggle("muted", !!tab.muted);
      const spk = el.querySelector(".tab-audio");
      if (spk) {
        const wantTip = tab.muted ? "Audio is muted \u2014 click to unmute" : "Audio is playing \u2014 click to mute";
        if (spk.title !== wantTip) spk.title = wantTip;
      }
      const fav = el.querySelector(".tab-favicon");
      if (fav && tab.loading) {
        if (!fav.querySelector(".spinner")) {
          el.dataset.fav = "";
          fav.innerHTML = `<span class="spinner"></span>`;
        }
      } else if (fav && tab.internal) {
        // Internal pages have their own icons (Chrome logo, history,
        // settings...). Re-rendering them as a generic globe on a later
        // state push was a visible regression.
        const wantFav = "__internal__:" + tab.internal;
        if (el.dataset.fav !== wantFav || fav.querySelector(".spinner") || !fav.firstElementChild) {
          el.dataset.fav = wantFav;
          fav.innerHTML = internalIcon(tab.internal);
        }
      } else if (fav && tab.url && !tab.internal) {
        const wantFav = faviconUrl(tab.url);
        const img = fav.querySelector("img");
        if (img) {
          if (el.dataset.fav !== wantFav) {
            el.dataset.fav = wantFav;
            img.src = wantFav;
          }
        } else if (el.dataset.fav !== wantFav || fav.querySelector(".spinner")) {
          // New URL (or replaced the loading spinner): create the favicon.
          // If the favicon already failed for this exact URL the cell holds
          // the globe fallback and dataset.fav matches — keep it instead of
          // recreating the failing <img> on every state push.
          el.dataset.fav = wantFav;
          fav.innerHTML = `<img src="${esc(wantFav)}" alt="">`;
          const nimg = fav.querySelector("img");
          if (nimg) {
            nimg.addEventListener("error", () => {
              if (nimg.parentNode === fav) {
                el.dataset.fav = "__globe__";
                fav.innerHTML = icon("globe", 16);
              }
            });
          }
        }
      } else if (fav) {
        // Navigation finished without a URL (or to a non-web page):
        // clear a leftover loading spinner / broken favicon instead of
        // leaving it spinning forever.
        if (el.dataset.fav !== "__globe__" || fav.querySelector(".spinner")) {
          el.dataset.fav = "__globe__";
          fav.innerHTML = icon("globe", 16);
        }
      }
    }
    if (ok) {
      if (S.activeTabId !== lastEnsuredActiveId) {
        lastEnsuredActiveId = S.activeTabId;
        ensureTabVisible(wrap0, wrap0.querySelector(".tab.active"));
        updateTabScrollButtons();
      }
      return;
    }
  }
  lastTabsSig = sig;
  hideTabTooltip();
  const wrap = $("#tabs");
  wrap.innerHTML = "";
  for (const tab of S.tabs) {
    const el = document.createElement("div");
    el.className = "tab" + (tab.id === S.activeTabId ? " active" : "") + (tab.loading ? " tab-loading" : "") + (tab.discarded ? " discarded" : "") + (tab.pinned ? " pinned" : "") + (tab.audible ? " audible" : "") + (tab.muted ? " muted" : "") + (tab.incognito ? " incognito" : "");
    el.setAttribute("role", "tab");
    el.setAttribute("aria-selected", tab.id === S.activeTabId ? "true" : "false");
    el.dataset.tabId = tab.id;
    el.dataset.tipTitle = tab.title || "";
    el.dataset.tipUrl = tab.url || (tab.internal ? internalTitle(tab.internal) : "");
    el.dataset.tipFav = tab.url && !tab.internal ? faviconUrl(tab.url) : "";
    el.addEventListener("mouseenter", () => { armTabTooltip(el); queueTabPrewarm(tab.id); });
    el.addEventListener("mouseleave", () => { hideTabTooltip(); cancelTabPrewarm(tab.id); });
    let fav;
    if (tab.loading) {
      el.dataset.fav = "";
      fav = `<span class="tab-favicon"><span class="spinner"></span></span>`;
    } else if (tab.internal) {
      el.dataset.fav = "__internal__:" + tab.internal;
      fav = `<span class="tab-favicon">${internalIcon(tab.internal)}</span>`;
    } else if (tab.url) {
      const wantFav = faviconUrl(tab.url);
      el.dataset.fav = wantFav;
      fav = `<span class="tab-favicon"><img src="${esc(wantFav)}" alt=""></span>`;
    } else {
      el.dataset.fav = "__globe__";
      fav = `<span class="tab-favicon">${icon("globe", 16)}</span>`;
    }
    const audioTitle = tab.muted ? "Audio is muted \u2014 click to unmute" : "Audio is playing \u2014 click to mute";
    el.innerHTML = `${fav}<span class="tab-title">${esc(tab.title || "New Tab")}</span><span class="tab-audio" title="${audioTitle}">${icon("speaker", 14)}</span>
      <button class="tab-close" title="Close tab" aria-label="Close tab">${icon("close", 14)}</button>`;
    let justDragged = false;
    el.addEventListener("click", (e) => {
      if (e.button !== 0) return; // right/middle clicks must never activate a tab
      if (justDragged) return; // drop from a drag is not an activation click
      if (e.target.closest(".tab-close")) return;
      if (e.target.closest(".tab-audio")) {
        send({ cmd: "mute-tab", id: tab.id });
        return;
      }
      if (S.activeTabId !== tab.id) {
        // Optimistic highlight/navigation chrome update: the host
        // confirms with a push_state right after switching surfaces,
        // but waiting for that round-trip made the old tab stay
        // highlighted for a beat after the click.
        S.activeTabId = tab.id;
        renderTabs();
        renderToolbar();
      }
      send({ cmd: "activate-tab", id: tab.id });
    });
    el.addEventListener("auxclick", (e) => {
      if (e.button === 1 && !tab.pinned) send({ cmd: "close-tab", id: tab.id });
    });
    // Drag to reorder (Chrome tab dragging) + native drag-out: tabs are
    // HTML5-draggable and carry the tab URL as text/uri-list/text/plain,
    // so dropping a tab on another browser window, tab strip or address
    // bar opens it there. Reordering inside this window is handled by
    // the document drag/drop listeners installed above renderTabs().
    el.draggable = !tab.pinned;
    el.addEventListener("mousedown", (e) => {
      // Dragging from the close/audio button must never start a tab drag.
      el.draggable = !tab.pinned && !(e.target && e.target.closest && e.target.closest(".tab-close, .tab-audio"));
      if (e.button === 0 && tab.id !== S.activeTabId) prewarmTabNow(tab.id);
    });
    el.addEventListener("dragstart", (e) => {
      hideTabTooltip();
      if (tab.pinned || !el.draggable) {
        e.preventDefault();
        return;
      }
      const cur = (S.tabs || []).find((t) => t.id === tab.id) || tab;
      const url = cur.url || "";
      const dt = e.dataTransfer;
      if (dt) {
        try {
          dt.setData("application/x-rustchrome-tab", String(tab.id));
          if (url) {
            dt.setData("text/uri-list", url);
            dt.setData("text/plain", url);
          }
          dt.effectAllowed = "copyMove";
        } catch (err) {}
      }
      justDragged = true;
      // Home rects captured before any transform: the sibling-slide
      // animation and the drop-index computation both work from
      // these, never from live (transformed) rects.
      const tabEls = Array.from(wrap.querySelectorAll(".tab"));
      const origIdx = tabEls.indexOf(el);
      const homes = tabEls.map((t) => { const r = t.getBoundingClientRect(); return { el: t, left: r.left, width: r.width }; });
      const pinnedCount = tabEls.filter((t) => t.classList.contains("pinned")).length;
      const GAP = 2;
      // Insert-before index (host semantics: positions in the
      // pre-removal list), clamped out of the pinned section the
      // same way the host clamps, so the animation target always
      // matches the committed order.
      const insertAt = (clientX) => {
        let ins = tabEls.length;
        for (let i = 0; i < homes.length; i++) {
          if (homes[i].el === el) continue;
          if (clientX < homes[i].left + homes[i].width / 2) { ins = i; break; }
        }
        return Math.max(pinnedCount, ins);
      };
      const clearAnim = () => {
        for (const h of homes) { h.el.style.transition = ""; h.el.style.transform = ""; }
        el.style.zIndex = "";
      };
      const animate = (ins) => {
        // Slide siblings to their simulated positions for the current
        // insertion point (Chrome-style live gap), instead of leaving
        // them parked and snapping on drop.
        const order = homes.slice();
        order.splice(origIdx, 1);
        order.splice(ins > origIdx ? ins - 1 : ins, 0, homes[origIdx]);
        let x = homes.length ? homes[0].left : 0;
        for (const h of order) {
          if (h.el !== el) h.el.style.transform = `translateX(${x - h.left}px)`;
          x += h.width + GAP;
        }
      };
      const slideHome = () => {
        // Siblings have transitions armed, so clearing transforms
        // animates everything back to its original slot.
        el.classList.remove("tab-dragging");
        for (const h of homes) if (h.el !== el) h.el.style.transform = "";
        el.style.transition = "transform .18s ease";
        void el.offsetWidth;
        el.style.transform = "";
        setTimeout(clearAnim, 200);
      };
      el.classList.add("tab-dragging");
      for (const h of homes) if (h.el !== el) h.el.style.transition = "transform .18s ease";
      el.style.zIndex = "5";
      tabDrag = {
        el,
        insertAt,
        animate,
        cleanup: slideHome,
        committed: false,
        commit: (ins) => {
          if (!tabDrag || tabDrag.el !== el) return;
          tabDrag.committed = true;
          el.classList.remove("tab-dragging");
          if (ins === origIdx || ins === origIdx + 1) {
            // Dropped back home: animate the slide-back, no commit.
            slideHome();
            return;
          }
          // Commit: keep the animated transforms in place (transition
          // off) — the host reorder rebuilds the strip at exactly
          // these positions, so there is no snap-back frame.
          for (const h of homes) h.el.style.transition = "";
          send({ cmd: "move-tab", id: tab.id, toIndex: ins });
        },
      };
    });
    el.addEventListener("dragend", () => {
      if (justDragged) {
        setTimeout(() => { justDragged = false; }, 80);
      }
      if (tabDrag && tabDrag.el === el) {
        if (!tabDrag.committed) tabDrag.cleanup();
        tabDrag = null;
      }
    });
    const favImg = el.querySelector(".tab-favicon img");
    if (favImg) {
      el.dataset.fav = faviconUrl(tab.url);
      favImg.addEventListener("error", () => {
        if (favImg.parentNode) favImg.parentNode.innerHTML = icon("globe", 16);
      });
    } else if (tab.url && !tab.internal && !tab.loading) {
      el.dataset.fav = faviconUrl(tab.url);
    }
    el.querySelector(".tab-close").addEventListener("click", (e) => {
      e.stopPropagation();
      send({ cmd: "close-tab", id: tab.id });
    });
    wrap.appendChild(el);
  }
  lastEnsuredActiveId = S.activeTabId;
  ensureTabVisible(wrap, wrap.querySelector(".tab.active"));
  updateTabScrollButtons();
}

function setVisible(el, show) {
  if (!el) return;
  const wantHidden = !show;
  if (el.hidden !== wantHidden) el.hidden = wantHidden;
  const wantDisplay = show ? "" : "none";
  if (el.style.display !== wantDisplay) el.style.display = wantDisplay;
}

function renderToolbar() {
  const fc = $("#find-count");
  if (fc && fc.textContent !== (S.findStatus || "")) fc.textContent = S.findStatus || "";
  const tab = activeTab();
  if (!tab) return;
  const back = $("#nav-back");
  if (back && back.disabled !== !tab.can_back) back.disabled = !tab.can_back;
  const fwd = $("#nav-fwd");
  if (fwd && fwd.disabled !== !tab.can_forward) fwd.disabled = !tab.can_forward;
  setVisible($("#nav-home"), !S.profile || S.profile.show_home_button !== false);
  const loading = tab.loading;
  setVisible($("#reload-icon"), !loading);
  setVisible($("#stop-icon"), loading);
  const reload = $("#nav-reload");
  const reloadTitle = loading ? "Stop" : "Reload (Ctrl+R)";
  if (reload && reload.title !== reloadTitle) reload.title = reloadTitle;

  const input = $("#omni-input");
  if (omniTabId !== tab.id) {
    // Tab switch cancels any in-progress omnibox edit (Chrome), even
    // while the input is still focused (Ctrl+Tab / Ctrl+PageDown).
    omniTabId = tab.id;
    omniDirty = false;
    const switchedUrl = tab.internal ? "" : displayUrl(tab.url || "");
    if (input.value !== switchedUrl) input.value = switchedUrl;
    omniSyncedText = switchedUrl;
    if (!omniDrop.hidden) hideSuggestions();
  }
  if (!omniEditing && !omniDirty) {
    const wantUrl = tab.internal ? "" : displayUrl(tab.url || "");
    if (input.value !== wantUrl) input.value = wantUrl;
    omniSyncedText = input.value;
  }
  const showLock = Boolean(tab.url && tab.url.startsWith("https://") && !tab.internal);
  setVisible($("#omni-lock"), showLock);
  const showInfo = !showLock && Boolean(tab.url && !tab.internal);
  setVisible($("#omni-info"), showInfo);
  setVisible($("#omni-search"), !showLock && !showInfo);
  const omniIcon = $("#omni-icon");
  const omniIconTitle = showLock
    ? "Connection is secure"
    : showInfo
      ? "Not secure"
      : tab.internal
      ? internalTitle(tab.internal)
      : "Search or type a URL";
  if (omniIcon && omniIcon.title !== omniIconTitle) omniIcon.title = omniIconTitle;

  const star = $("#star-btn");
  const bookmarked = Boolean(!tab.internal && tab.url && isBookmarked(tab.url));
  if (star) {
    if (star.classList.contains("bookmarked") !== bookmarked) star.classList.toggle("bookmarked", bookmarked);
    const starTitle = bookmarked ? "Edit bookmark (Ctrl+D)" : "Bookmark this tab (Ctrl+D)";
    if (star.title !== starTitle) star.title = starTitle;
  }
  setVisible($("#star-outline"), !bookmarked);
  setVisible($("#star-filled"), bookmarked);

  // Profile button
  const avatar = $("#profile-avatar");
  const initial = $("#profile-initial");
  const pic = (S.profile.name || "Y").charAt(0).toUpperCase();
  if (S.profile.avatar_url && avatar.dataset.failedSrc !== S.profile.avatar_url) {
    if (avatar.hidden) avatar.hidden = false;
    if (!initial.hidden) initial.hidden = true;
    // Only assign src when the URL actually changed: resetting it on
    // every renderAll reloaded/redecoded the image (visible flicker).
    if (avatar.dataset.loadedSrc !== S.profile.avatar_url) {
      avatar.dataset.loadedSrc = S.profile.avatar_url;
      avatar.onerror = () => {
        avatar.dataset.failedSrc = S.profile.avatar_url;
        avatar.hidden = true;
        initial.hidden = false;
        initial.textContent = pic;
      };
      avatar.src = S.profile.avatar_url;
    }
  } else {
    if (!avatar.hidden) avatar.hidden = true;
    if (initial.hidden) initial.hidden = false;
    if (initial.textContent !== pic) initial.textContent = pic;
  }
  const profileBtn = $("#profile-btn");
  if (profileBtn && profileBtn.title !== S.profile.name) profileBtn.title = S.profile.name;

  // Pinned extensions (rebuilt only when the pinned set changes;
  // clearing innerHTML here on every push reload-flickered icons)
  const pinnedSig = S.extensions
    .filter((e) => e.pinned)
    .map((e) => `${e.id}@${e.icon_url}#${e.enabled ? 1 : 0}`)
    .join("|");
  if (pinnedSig !== renderToolbar._pinnedSig) {
    renderToolbar._pinnedSig = pinnedSig;
    const pinnedWrap = $("#pinned-extensions");
    pinnedWrap.innerHTML = "";
    for (const ext of S.extensions.filter((e) => e.pinned)) {
      const img = document.createElement("img");
      img.src = ext.icon_url;
      img.alt = ext.name;
      img.title = ext.name;
      img.onerror = () => img.classList.add("fav-broken");
      img.addEventListener("click", () => showExtensionPopup(ext));
      pinnedWrap.appendChild(img);
    }
  }

  // Downloads button
  const dls = S.downloads || [];
  const active = dls.filter((d) => d.status === "downloading").length;
  const dlBtn = $("#download-btn");
  if (dlBtn && dlBtn.hidden !== (dls.length === 0)) dlBtn.hidden = dls.length === 0;
  const badge = $("#download-badge");
  if (badge) {
    const badgeHidden = active === 0;
    if (badge.hidden !== badgeHidden) badge.hidden = badgeHidden;
    const badgeText = String(active);
    if (badge.textContent !== badgeText) badge.textContent = badgeText;
  }
}

function bookmarkBarRoot() {
  return (S.bookmarks || []).find((r) => r.key === "bookmark_bar");
}

let lastBookmarkBarSig = "";
let lastBbRef = null;
function renderBookmarkBar() {
  const bar = $("#bookmark-bar");
  const visible = Boolean(S.bookmarkBarVisible);
  if (bar && bar.classList.contains("shown") !== visible) bar.classList.toggle("shown", visible);
  if (!visible) {
    lastBookmarkBarSig = "";
    lastBbRef = null;
    return;
  }
  // Fast path: same bookmarks array identity as last render (light
  // state pushes preserve it) — skip the JSON.stringify entirely.
  if (S.bookmarks === lastBbRef && lastBookmarkBarSig) return;
  const bbSig = JSON.stringify(S.bookmarks || []);
  if (bbSig === lastBookmarkBarSig) { lastBbRef = S.bookmarks; return; }
  lastBookmarkBarSig = bbSig;
  lastBbRef = S.bookmarks;
  const wrap = $("#bb-items");
  wrap.querySelectorAll(".bb-item").forEach((n) => n.remove());
  const root = bookmarkBarRoot();
  for (const node of (root && root.children) || []) {
    wrap.appendChild(bookmarkBarItem(node));
  }
  // Measure synchronously in the same task as the DOM update: deferring
  // to rAF let the browser paint one frame with every overflowing
  // bookmark visible before the overflow items were hidden.
  measureBookmarkBar();
}

function bookmarkBarItem(node) {
  const el = document.createElement("button");
  el.className = "bb-item";
  el.dataset.bbNode = "1";
  el._bmNode = node;
  if (node.type === "folder") {
    el.innerHTML = `<span class="bb-label">${esc((node.name || "").trim() || "Bookmarks")}</span><svg class="caret" viewBox="0 0 24 24"><path d="${PATHS.chevronDown}"/></svg>`;
    el.addEventListener("click", (e) => showFolderMenu([node], e.currentTarget));
    el.addEventListener("auxclick", (e) => {
      if (e.button === 1) {
        for (const child of flattenBookmarks(node.children || [])) {
          if (child.url) send({ cmd: "open-tab-bg", url: child.url });
        }
      }
    });
  } else {
    const label = bookmarkLabel(node);
    el.innerHTML = `<img src="${esc(faviconUrl(node.url))}" alt="" onerror="this.classList.add('fav-broken')"><span class="bb-label">${esc(shortLabel(label))}</span>`;
    el.title = label;
    el.addEventListener("click", (e) => {
      if (e.button !== 0) return; // right/middle clicks must never navigate
      if (e.ctrlKey || e.metaKey) send({ cmd: "open-tab-bg", url: node.url });
      else send({ cmd: "navigate", url: node.url });
    });
    el.addEventListener("auxclick", (e) => {
      if (e.button === 1) send({ cmd: "open-tab-bg", url: node.url });
    });
    el.addEventListener("mouseenter", (e) => setStatus(node.url));
    el.addEventListener("mouseleave", () => setStatus(null));
  }
  return el;
}

// Chrome never shows a bookmark's raw URL as its label — the
// fallback is the site/host name (google.com), not the link.
function bookmarkHostOf(url) {
  try { return new URL(url).hostname || url; } catch (e) { return url || ""; }
}
function bookmarkLabel(node) {
  const name = node && node.name ? String(node.name).trim() : "";
  const url = (node && node.url) || "";
  // Never render a raw scheme URL as a bookmark label; fall back to
  // the site host like Chrome does for untitled bookmarks.
  if (name && name !== url && !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(name)) return name;
  return bookmarkHostOf(url) || name || "";
}
function shortLabel(name) {
  return name && name.length > 42 ? name.slice(0, 42) + "…" : name || "";
}

let bbOverflowNodes = [];
function measureBookmarkBar() {
  if (!S || !S.bookmarkBarVisible) return;
  const bar = $("#bookmark-bar");
  const wrap = $("#bb-items");
  if (!bar || !wrap) return;
  // Reserve room for the overflow (») and "All Bookmarks" buttons.
  const avail = Math.max(bar.clientWidth - wrap.offsetLeft - 190, 0);
  const items = Array.from(wrap.querySelectorAll(".bb-item"));
  // Measure each item's natural width once and cache it. Previously
  // every measurement unhid all items (display:"") and then hid the
  // overflow again, rewriting style.display on every bookmark
  // (hundreds of mutations) on each popup expand/collapse resize —
  // enough layout churn to flicker the whole bookmark bar.
  let missing = false;
  for (const item of items) {
    if (!item._bbW) { missing = true; break; }
  }
  if (missing) {
    // Items created hidden sideways need a layout pass to report their
    // natural width. Newly built items are visible by default, so this
    // is normally a read-only measurement pass.
    for (const item of items) {
      if (!item._bbW && item.style.display === "none") item.style.display = "";
    }
    for (const item of items) {
      if (!item._bbW) {
        const w = item.offsetWidth;
        if (w > 0) item._bbW = w;
      }
    }
  }
  bbOverflowNodes = [];
  let used = 0;
  let overflowing = false;
  let visibleCount = 0;
  for (const item of items) {
    const w = item._bbW || 0;
    let show;
    if (!overflowing && used + w <= avail) {
      used += w + 2;
      show = true;
      visibleCount++;
    } else {
      overflowing = true;
      show = false;
    }
    const wantDisplay = show ? "" : "none";
    if (item.style.display !== wantDisplay) item.style.display = wantDisplay;
  }
  const overflowBtn = $("#bb-overflow");
  if (overflowBtn && overflowBtn.hidden === overflowing) overflowBtn.hidden = !overflowing;
  if (overflowing) {
    const root = bookmarkBarRoot();
    bbOverflowNodes = ((root && root.children) || []).slice(visibleCount);
  }
}

function setStatus(text) {
  const bar = $("#statusbar");
  if (!bar) return;
  const tab = activeTab();
  // The UI surface is only strip-height while a web page is active, so
  // the fixed bottom-left status bar would paint over the bookmark bar
  // / toolbar. The host renders page link-hover status inside the page
  // webview; the UI status bar is only for full-window internal pages.
  const show = Boolean(text) && Boolean(tab && tab.internal);
  if (bar.hidden === show) bar.hidden = !show;
  if (!show) {
    if (bar.textContent !== "") bar.textContent = "";
  } else if (bar.textContent !== text) {
    bar.textContent = text;
  }
}

/* ------------------------------------------------------------- popups */
let popupAnchorCleanup = null;
let popupGen = 0;
// Popups are positioned while visibility:hidden and only revealed
// when the host confirms the UI layer expanded full-window
// (__chromeUi.onPopupExpanded) — previously they flashed at a
// strip-clamped position, then jumped to the cursor position.
let popupPosFn = null;
let popupRevealPending = false;
// Single source of truth for the host's expanded-UI state: the UI
// layer is expanded iff a menu popup, the omnibox suggestions, or
// the find bar is open. (Suggestions previously never expanded the
// layer at all — invisible on web pages, with their clicks landing
// on the page underneath; and any unbalanced open/close left the
// transparent full-window UI surface eating page clicks.)
// Coalesced through a microtask so sequences like
// hideSuggestions()+openPopup() within one task don't emit a
// collapse->expand flicker cycle.
let popupExpandedDesired = false;
let popupSyncQueued = false;
let popupSentH = 0; // 0 = collapsed, -1 = full window, >0 = bounded css px from top
function popupFitsViewport(el) {
  if (!el || el.hidden) return false;
  if (el.id === "menu-popup") {
    // Menus want the full window. While the surface is still just the
    // chrome strip, CSS max-height calc(100vh - 24px) shrinks the menu to
    // ~68px, which would falsely "fit" the strip and paint a clipped
    // stub before the host expands. Require both the full-window host
    // request AND an actual viewport taller than the chrome strip (the
    // onPopupExpanded eval can race the webview's resize event).
    const tab = activeTab();
    const internalFull = Boolean(tab && tab.internal);
    if (!internalFull) {
      const chromeH = 92 + (S && S.bookmarkBarVisible ? 30 : 0);
      if (popupSentH !== -1 || window.innerHeight <= chromeH + 2) return false;
    }
  }
  const r = el.getBoundingClientRect();
  return r.top >= -0.5 && r.bottom <= window.innerHeight + 0.5;
}
function syncPopupExpanded() {
  if (popupSyncQueued) return;
  popupSyncQueued = true;
  queueMicrotask(() => {
    popupSyncQueued = false;
    const menuOpen = !document.getElementById("menu-popup").hidden;
    const ddOpen = !document.getElementById("omni-dropdown").hidden;
    const fbOpen = !document.getElementById("find-bar").hidden;
    const chromeH = 92 + (S && S.bookmarkBarVisible ? 30 : 0);
    // Menus may extend anywhere: full window. The suggestions
    // dropdown, find bar, tab search and tooltip only need enough
    // height to show their own bottom edge (+8px margin). Measuring
    // the real rect avoids clipping (old chromeH+offsetHeight math
    // was off by the toolbar/dropdown offset) and shrinking the UI
    // surface below the chrome strip. If the popup already fits in
    // the strip (tab hover card), no host expansion is needed.
    let want = 0;
    if (menuOpen) {
      want = -1;
    } else {
      // All open popups must be fully inside the expanded slice: use
      // the maximum bottom, not the first match in a priority chain
      // (find bar + omnibox dropdown otherwise clipped the find bar).
      const bottoms = [];
      if (ddOpen) bottoms.push(Math.ceil(omniDrop.getBoundingClientRect().bottom + 8));
      if (tsOpen) bottoms.push(Math.ceil($("#tabsearch-popup").getBoundingClientRect().bottom + 8));
      if (fbOpen) bottoms.push(Math.ceil($("#find-bar").getBoundingClientRect().bottom + 8));
      if (!document.getElementById("tab-tooltip").hidden) {
        bottoms.push(Math.ceil($("#tab-tooltip").getBoundingClientRect().bottom + 8));
      }
      if (bottoms.length) want = Math.max(...bottoms);
    }
    if (want > 0 && want <= chromeH) want = 0;
    const activeInternal = Boolean(activeTab() && activeTab().internal);
    if (activeInternal && popupSentH === 0) {
      // On internal pages the UI surface is already full-window; no
      // host expand/collapse round-trip is needed (it used to call
      // apply_surface_rect + raise on every omnibox focus).
      return;
    }
    if (want !== popupSentH) {
      popupSentH = want;
      popupExpandedDesired = want !== 0;
      if (want === 0) send({ cmd: "popup-closed" });
      else if (want < 0) send({ cmd: "popup-open" });
      else send({ cmd: "popup-open", h: want });
    }
  });
}
/* Reveal gating for every popup that extends below the chrome
   strip (menu, context menu, omnibox dropdown, find bar, tab
   search, tab tooltip). The host expands the UI surface in
   response to syncPopupExpanded's IPC, which lands a task later;
   painting in between shows the popup clipped at the strip
   bottom (or vh-clamped to a stub then jumping) — the classic
   one-frame flicker. So: while the popup does not fit in the
   current viewport, keep it visibility-hidden until the host's
   onPopupExpanded confirms the expand, then reposition (menus)
   and reveal in the same frame. When the popup already fits
   (surface already expanded, internal full-window page, or a
   tooltip that fits inside the strip), paint immediately — no
   gating cost. A 250ms fallback reveals in place if the host
   callback never arrives (standalone preview, dropped eval). */
const revealPendingEls = new Set();
function gateUntilExpanded(el, afterReveal) {
  if (!el) return;
  // Never blink out a popup that is already painted (e.g. the omnibox
  // dropdown growing past the current slice as suggestions arrive):
  // keep it visible while syncPopupExpanded grows the host slice. New
  // menus still go through the viewport/menu checks below.
  const alreadyShown =
    !el.hidden && el.style.visibility !== "hidden" && !revealPendingEls.has(el);
  if (popupFitsViewport(el) || (alreadyShown && el.id !== "menu-popup")) {
    el._afterReveal = null;
    ungateReveal(el);
    if (afterReveal) afterReveal();
    return;
  }
  el._afterReveal = afterReveal || null;
  revealPendingEls.add(el);
  popupRevealPending = true;
  if (el.style.visibility !== "hidden") el.style.visibility = "hidden";
  clearTimeout(el._revealTimer);
  el._revealTimer = setTimeout(() => ungateReveal(el), 250);
}
function retryRevealPending() {
  // Only reveal elements that genuinely fit the *current* viewport.
  // onPopupExpanded can run before this webview has processed the
  // host's resize, and revealing a menu measured against the stale
  // strip-height viewport caused a 68px stub at the top of the screen.
  for (const el of [...revealPendingEls]) {
    if (popupFitsViewport(el)) ungateReveal(el);
  }
  if (!revealPendingEls.size) popupRevealPending = false;
}
function ungateReveal(el) {
  if (!el) return;
  revealPendingEls.delete(el);
  clearTimeout(el._revealTimer);
  el._revealTimer = 0;
  if (el.style.visibility === "hidden") el.style.visibility = "";
  if (!revealPendingEls.size) popupRevealPending = false;
  const cb = el._afterReveal;
  el._afterReveal = null;
  if (cb && !el.hidden) cb();
}
function armPopupReveal(el, apply) {
  popupPosFn = apply;
  if (popupFitsViewport(el)) {
    // Surface already tall enough (full-window menu/internal page or
    // a popup that fits the current expanded slice): reveal now.
    ungateReveal(el);
    return;
  }
  popupRevealPending = true;
  revealPendingEls.add(el);
  if (el.style.visibility !== "hidden") el.style.visibility = "hidden";
  clearTimeout(el._revealTimer);
  el._revealTimer = setTimeout(() => ungateReveal(el), 250);
}
function closePopup() {
  popupGen++;
  const p = $("#menu-popup");
  const wasOpen = !p.hidden;
  p.hidden = true;
  p.innerHTML = "";
  popupPosFn = null;
  popupRevealPending = false;
  ungateReveal(p);
  syncPopupExpanded();
  if (popupAnchorCleanup) {
    popupAnchorCleanup();
    popupAnchorCleanup = null;
  }
}
function openPopup(html, anchorEl, alignRight) {
  hideTabTooltip();
  if (tsOpen) closeTabSearch();
  hideSuggestions();
  // Reopening without an intervening close must not leak the
  // previous document-listener pair (the cleanup slot holds
  // only the newest pair).
  if (popupAnchorCleanup) { popupAnchorCleanup(); popupAnchorCleanup = null; }
  const gen = ++popupGen;
  const p = $("#menu-popup");
  // Latch the anchor rect BEFORE p.innerHTML replaces its contents:
  // folder drill-in / Back anchors are menu items inside the old popup,
  // which would otherwise be detached and measure as (0,0). Callers
  // drilling folders pass a synthetic anchor with _rcAnchorRect so the
  // submenu stays exactly where the previous menu was.
  const fakeRect = anchorEl && anchorEl._rcAnchorRect ? anchorEl._rcAnchorRect : null;
  const latched = fakeRect || anchorEl.getBoundingClientRect();
  const hasLiveAnchor = !fakeRect && anchorEl && anchorEl.isConnected;
  const getAnchorRect = () => {
    if (fakeRect) return fakeRect;
    if (hasLiveAnchor && anchorEl.isConnected) return anchorEl.getBoundingClientRect();
    return latched;
  };
  p.innerHTML = html;
  p.hidden = false;
  const apply = () => {
    const r = getAnchorRect();
    const pw = p.offsetWidth || 260;
    const ph = p.offsetHeight || 200;
    let x = alignRight ? r.right - pw : r.left;
    x = Math.max(4, Math.min(x, window.innerWidth - pw - 4));
    const maxTop = Math.max(4, window.innerHeight - ph - 4);
    p.style.left = x + "px";
    p.style.top = Math.max(4, Math.min(r.bottom + 4, maxTop)) + "px";
  };
  apply();
  armPopupReveal(p, apply);
  syncPopupExpanded();
  const onDown = (e) => {
    if (!p.contains(e.target) && e.target !== anchorEl && !(anchorEl && anchorEl.contains && anchorEl.contains(e.target))) {
      closePopup();
    }
  };
  const onKey = (e) => { if (e.key === "Escape") closePopup(); };
  // NOTE: no resize closer — expanding the UI layer for the popup
  // fires a resize in this webview, which used to instantly close
  // (and flicker-reopen) the very menu that caused it.
  setTimeout(() => {
    if (gen !== popupGen) return; // closed/reopened before arming
    document.addEventListener("mousedown", onDown, true);
    document.addEventListener("keydown", onKey, true);
  }, 0);
  popupAnchorCleanup = () => {
    document.removeEventListener("mousedown", onDown, true);
    document.removeEventListener("keydown", onKey, true);
  };
  return p;
}
function menuItem(iconName, label, action, arg, shortcut) {
  const a = arg === undefined ? "" : ` data-arg="${esc(encodeURIComponent(JSON.stringify(arg)))}"`;
  return `<div class="menu-item" data-action="${esc(action)}"${a}>
    ${iconName ? icon(iconName, 18) : ""}<span class="menu-label">${esc(label)}</span>
    ${shortcut ? `<span class="menu-shortcut">${esc(shortcut)}</span>` : ""}</div>`;
}
function decodeArg(el) {
  const raw = el.dataset.arg;
  return raw ? JSON.parse(decodeURIComponent(raw)) : null;
}
/* Synthetic anchor keeping a drilled folder submenu at the same screen
   position (top = previous top via bottom = top - 4, since openPopup
   adds the 4px gap). */
function currentPopupAnchor() {
  const p = $("#menu-popup");
  const r = p.getBoundingClientRect();
  return {
    _rcAnchorRect: { left: r.left, right: r.right, top: r.top, bottom: r.top - 4, width: r.width, height: 0 },
    contains: () => false,
  };
}

/* folder popup with drill-in stack */
let folderStack = [];
function showFolderMenu(stack, anchorEl) {
  folderStack = stack;
  const current = stack[stack.length - 1];
  let html = "";
  if (stack.length > 1) {
    html += `<div class="menu-item" data-action="folder-back">${icon("chevronRight", 18)}<span class="menu-label">Back</span></div><div class="menu-separator"></div>`;
  }
  for (const child of current.children || []) {
    if (child.type === "folder") {
      html += `<div class="menu-item" data-action="folder-open" data-arg="${esc(encodeURIComponent(JSON.stringify(child)))}">${icon("folder", 18)}<span class="menu-label">${esc((child.name || "").trim() || "Bookmarks")}</span><span style="color:var(--text-dim)">${icon("chevronRight", 16)}</span></div>`;
    } else {
      html += `<div class="menu-item" data-action="bm-open" data-arg="${esc(encodeURIComponent(JSON.stringify(child)))}"><img src="${esc(faviconUrl(child.url))}" alt="" onerror="this.classList.add('fav-broken')"><span class="menu-label">${esc(bookmarkLabel(child))}</span></div>`;
    }
  }
  if (!(current.children || []).length) {
    html += `<div class="menu-item disabled"><span class="menu-label">Empty folder</span></div>`;
  }
  openPopup(html, anchorEl, false);
}

/* ------------------------------------------------------------- menus */
function closedEntryMenuItem(e, i) {
  const arg = esc(encodeURIComponent(JSON.stringify(i)));
  return `<div class="menu-item closed-entry" data-action="reopen-closed-index" data-arg="${arg}" title="${esc(closedEntryTooltip(e))}">${closedEntryFavHtml(e)}<span class="menu-label">${esc(closedEntryLabel(e))}</span></div>`;
}
function historySubmenuHtml() {
  const entries = closedEntriesList();
  const closedRows = entries.slice(0, 8).map((e, i) => closedEntryMenuItem(e, i)).join("");
  return `
    <div class="menu-item" data-action="history-menu-back">${icon("back", 18)}<span class="menu-label">History</span></div>
    <div class="menu-separator"></div>
    ${entries.length ? `<div class="menu-section-title">Recently closed</div>${closedRows}<div class="menu-separator"></div>` : ""}
    ${menuItem("history", "History", "open-internal", "history", "Ctrl+H")}`;
}
function showMainMenu(anchor, view) {
  if (view === "history") {
    openPopup(historySubmenuHtml(), anchor, true);
    return;
  }
  const tab = activeTab();
  const zoomPct = Math.round(((tab && tab.zoom) || 1) * 100);
  const html = `
    ${menuItem("plus", "New tab", "new-tab", null, "Ctrl+T")}
    ${menuItem("incognito", "New incognito tab", "new-incognito", null, "Ctrl+Shift+N")}
    <div class="menu-separator"></div>
    <div class="menu-item" data-action="history-menu">${icon("history", 18)}<span class="menu-label">History</span><span class="menu-chevron">${icon("chevronRight", 16)}</span></div>
    ${menuItem("download", "Downloads", "open-internal", "downloads", "Ctrl+J")}
    ${menuItem("bookmark", "Bookmarks manager", "open-internal", "bookmarks", "Ctrl+Shift+O")}
    ${menuItem("puzzle", "Extensions", "open-internal", "extensions")}
    ${menuItem("settings", "Settings", "open-internal", "settings")}
    <div class="menu-separator"></div>
    <div class="menu-item" data-action="zoom-out">${icon("zoomOut", 18)}<span class="menu-label">Zoom out</span><span class="menu-shortcut">Ctrl+-</span></div>
    <div class="menu-item" data-action="zoom-reset"><span class="menu-label" style="padding-left:30px">Zoom: ${zoomPct}%</span><span class="menu-shortcut">Ctrl+0</span></div>
    <div class="menu-item" data-action="zoom-in">${icon("zoomIn", 18)}<span class="menu-label">Zoom in</span><span class="menu-shortcut">Ctrl++</span></div>
    <div class="menu-separator"></div>
    ${menuItem("print", "Print…", "print", null, "Ctrl+P")}
    ${menuItem("search", "Find…", "find", null, "Ctrl+F")}
    <div class="menu-separator"></div>
    <div class="menu-item" data-action="toggle-bookmark-bar"><span class="menu-label" style="padding-left:30px">Show bookmarks bar</span><span class="switch ${S.profile.bookmark_bar_shown ? "on" : ""}"></span></div>
    <div class="menu-separator"></div>
    ${menuItem("close", "Exit", "close-window")}`;
  openPopup(html, anchor, true);
}

function showProfileMenu(anchor) {
  const p = S.profile;
  const syncText = S.sync_ok
    ? "Sync is on — bookmarks, extensions & history mirror your Chrome profile"
    : "Not synced — no Chrome profile found on this machine";
  const html = `
    <div class="profile-head">
      ${p.avatar_url ? `<img src="${esc(p.avatar_url)}" alt="" onerror="this.outerHTML='<span class=&quot;avatar-fallback&quot;>${esc((p.name || "Y").charAt(0).toUpperCase())}</span>'">` : `<span class="avatar-fallback">${esc((p.name || "Y").charAt(0).toUpperCase())}</span>`}
      <div><div class="p-name">${esc(p.name)}</div><div class="p-sub">${esc(p.account_email || p.profile_source)}</div></div>
    </div>
    <div class="menu-separator"></div>
    ${menuItem("sync", syncText, "open-internal", "settings")}
    ${menuItem("bookmark", "Bookmarks manager", "open-internal", "bookmarks")}
    ${menuItem("puzzle", "Manage extensions", "open-internal", "extensions")}
    ${menuItem("history", "History", "open-internal", "history")}
    <div class="menu-separator"></div>
    ${menuItem("settings", "Settings", "open-internal", "settings")}`;
  openPopup(html, anchor, true);
}

function extensionPopupHtml() {
  let html = `<div class="menu-section-title">Extensions</div>`;
  if (!(S.extensions || []).length) {
    html += `<div class="menu-item disabled"><span class="menu-label">No extensions synced from Chrome</span></div>`;
  }
  for (const ext of S.extensions || []) {
    html += `<div class="menu-item" data-action="ext-popup" data-arg="${esc(encodeURIComponent(JSON.stringify(ext.id)))}" style="height:auto;padding-top:6px;padding-bottom:6px;align-items:flex-start">
      <img class="ext-icon" src="${esc(ext.icon_url)}" alt="" onerror="this.classList.add('fav-broken')">
      <span class="menu-label" style="white-space:normal;line-height:1.35">${esc(ext.name)}${ext.enabled ? "" : '<br><span style="color:var(--text-dim);font-size:11.5px">Disabled</span>'}</span>
      <span class="switch ${ext.enabled ? "on" : ""}" data-action="ext-toggle" data-arg="${esc(encodeURIComponent(JSON.stringify(ext.id)))}" title="${ext.enabled ? "Disable" : "Enable"}"></span>
    </div>`;
  }
  html += `<div class="menu-separator"></div>
    ${menuItem("puzzle", "Manage extensions", "open-internal", "extensions")}`;
  return html;
}
function showPuzzleMenu(anchor) {
  openPopup(extensionPopupHtml(), anchor, true);
}
function showExtensionPopup(ext) {
  const html = `
    <div class="profile-head">
      <img src="${esc(ext.icon_url)}" alt="" onerror="this.classList.add('fav-broken')">
      <div><div class="p-name" style="font-size:14px">${esc(ext.name)}</div>
      <div class="p-sub">Version ${esc(ext.version)} • Manifest V${ext.manifest_version}</div></div>
    </div>
    <div class="menu-separator"></div>
    <div class="menu-item" data-action="ext-toggle" data-arg="${esc(encodeURIComponent(JSON.stringify(ext.id)))}"><span class="menu-label" style="padding-left:30px">${ext.enabled ? "Disable extension" : "Enable extension"}</span><span class="switch ${ext.enabled ? "on" : ""}"></span></div>
    <div class="menu-item" data-action="ext-pin" data-arg="${esc(encodeURIComponent(JSON.stringify(ext.id)))}">${icon("pin", 18)}<span class="menu-label">${ext.pinned ? "Unpin from toolbar" : "Pin to toolbar"}</span></div>
    <div class="menu-separator"></div>
    ${ext.homepage_url ? menuItem("globe", "Visit extension homepage", "open-url", ext.homepage_url) : ""}${menuItem("settings", "Extension options", "open-internal", "extensions")}`;
  openPopup(html, $("#ext-btn"), true);
}

function showDownloadsMenu(anchor) {
  const dls = S.downloads || [];
  let html = `<div class="menu-section-title">Downloads</div>`;
  for (const d of dls.slice().reverse().slice(0, 8)) {
    const status = d.status === "downloading" ? "Downloading…" : d.status === "complete" ? "Completed" : "Failed";
    html += `<div class="menu-item" data-action="download-open-folder" data-arg="${esc(encodeURIComponent(JSON.stringify(d.path || "")))}" style="height:auto;padding-top:6px;padding-bottom:6px;align-items:flex-start">
      ${icon("download", 18)}<span class="menu-label" style="white-space:normal;line-height:1.35">${esc(d.name)}<br><span style="color:var(--text-dim);font-size:11.5px">${esc(status)}</span></span></div>`;
  }
  html += `<div class="menu-separator"></div>${menuItem("download", "Open downloads page", "open-internal", "downloads")}`;
  openPopup(html, anchor, true);
}

/* popup action dispatch (event delegation, survives re-renders) */
document.addEventListener("click", (e) => {
  if (e.button !== 0) return; // right-click release must never activate a menu item
  const el = e.target.closest("[data-action]");
  if (!el) return;
  const action = el.dataset.action;
  const arg = decodeArg(el);
  const keepOpen = ["ext-toggle"].includes(action);
  if (!keepOpen && !["folder-open", "folder-back", "ext-popup", "history-menu", "history-menu-back"].includes(action)) {
    if (!el.closest("#menu-popup")) return;
    closePopup();
  }
  switch (action) {
    case "new-tab": send({ cmd: "new-tab" }); break;
    case "new-window": send({ cmd: "new-window" }); break;
    case "close-window": send({ cmd: "close-window" }); break;
    case "open-internal": send({ cmd: "open-internal", page: arg }); break;
    case "print": send({ cmd: "print" }); break;
    case "siteinfo-clear": send({ cmd: "open-internal", page: "settings" }); break;
    case "siteinfo-source": send({ cmd: "view-source" }); break;
    case "find": showFindBar(true); break;
    case "zoom-in": send({ cmd: "zoom", delta: 0.1 }); break;
    case "zoom-out": send({ cmd: "zoom", delta: -0.1 }); break;
    case "zoom-reset": send({ cmd: "zoom", reset: true }); break;
    case "toggle-bookmark-bar":
      send({ cmd: "set-bookmark-bar", shown: !S.profile.bookmark_bar_shown });
      break;
    case "reopen-closed": send({ cmd: "reopen-closed" }); break;
    case "reopen-closed-index": send({ cmd: "reopen-closed-index", index: arg }); break;
    case "history-menu": showMainMenu($("#menu-btn"), "history"); break;
    case "history-menu-back": showMainMenu($("#menu-btn"), "main"); break;
    case "folder-open": showFolderMenu([...folderStack, arg], currentPopupAnchor()); break;
    case "folder-back": {
      const stack = folderStack.slice(0, -1);
      showFolderMenu(stack.length ? stack : [folderStack[0]], currentPopupAnchor());
      break;
    }
    case "bm-open": closePopup(); send({ cmd: "navigate", url: arg.url }); break;
    case "ext-toggle": {
      const ext = (S.extensions || []).find((x) => x.id === arg);
      if (ext) {
        const next = !ext.enabled;
        ext.enabled = next; // optimistic; host full push confirms
        send({ cmd: "ext-set-enabled", id: ext.id, enabled: next });
        const isSwitch = el.classList.contains("switch");
        const sw = isSwitch ? el : el.querySelector(".switch");
        if (sw) {
          sw.classList.toggle("on", next);
          sw.setAttribute("aria-checked", String(next));
          sw.title = next ? "Disable" : "Enable";
        }
        const lbl = isSwitch
          ? el.closest(".menu-item")?.querySelector(".menu-label")
          : el.querySelector(".menu-label");
        if (lbl) {
          if (isSwitch) {
            lbl.innerHTML = `${esc(ext.name)}${next ? "" : '<br><span style="color:var(--text-dim);font-size:11.5px">Disabled</span>'}`;
          } else {
            lbl.textContent = next ? "Disable extension" : "Enable extension";
          }
        }
      }
      break;
    }
    case "ext-pin": {
      const ext = (S.extensions || []).find((x) => x.id === arg);
      if (ext) send({ cmd: "ext-set-pinned", id: ext.id, pinned: !ext.pinned });
      break;
    }
    case "ext-popup": {
      const ext = (S.extensions || []).find((x) => x.id === arg);
      if (ext) showExtensionPopup(ext);
      break;
    }
    case "open-url":
      closePopup();
      send({ cmd: "open-tab", url: arg });
      break;
    case "download-open-folder":
      if (arg) send({ cmd: "open-path", path: arg });
      break;
    case "ctx-open-tab-bg": send({ cmd: "open-tab-bg", url: arg }); break;
    case "ctx-open-incognito": send({ cmd: "open-incognito", url: arg }); break;
    case "ctx-open-tab": send({ cmd: "open-tab", url: arg }); break;
    case "ctx-copy": send({ cmd: "copy-text", text: arg }); break;
    case "ctx-save-image": send({ cmd: "save-image-url", url: arg }); break;
    case "ctx-back": send({ cmd: "back" }); break;
    case "ctx-forward": send({ cmd: "forward" }); break;
    case "ctx-reload": send({ cmd: "reload" }); break;
    case "ctx-close-tab": send({ cmd: "close-tab", id: arg }); break;
    case "ctx-pin-tab": send({ cmd: "toggle-pin-tab", id: arg }); break;
    case "ctx-close-others": send({ cmd: "close-other-tabs", id: arg }); break;
    case "ctx-close-right": send({ cmd: "close-tabs-to-right", id: arg }); break;
    case "ctx-duplicate-tab": send({ cmd: "duplicate-tab", id: arg }); break;
    case "ctx-reload-tab": send({ cmd: "reload-tab", id: arg }); break;
    case "ctx-bm-open-all": {
      for (const child of flattenBookmarks(arg.children || [])) {
        if (child.url) send({ cmd: "open-tab-bg", url: child.url });
      }
      break;
    }
    case "ctx-bm-delete":
      send({ cmd: "delete-bookmark", guid: arg.guid, url: arg.url, local: false });
      break;
  }
});

/* ------------------------------------------------------------- internal pages */
let lastInternalSig = null;
let lastInternalPage = null;
let lastInternalTabId = null;
let internalAckRaf = 0;
function internalSignature(tab) {
  const p = S.profile;
  // Signatures describe only the data each page actually displays.
  // Including the global snapVer made every snapshot push rebuild the
  // whole internal page (wiping settings controls, "Done" messages,
  // scroll-behaviour helpers and forcing image re-decodes).
  switch (tab.internal) {
    case "settings": {
      let bmCount = 0;
      for (const root of S.bookmarks || []) {
        bmCount += flattenBookmarks(root.children).filter((n) => n.url).length;
      }
      return JSON.stringify([
        settingsSection, settingsQuery, p.name, p.account_email, p.avatar_url, p.theme_color,
        p.dark_theme, p.bookmark_bar_mode, p.color_mode, p.font_size, p.show_home_button,
        p.homepage, p.search_url_template, p.startup_mode, p.startup_urls, p.download_dir,
        p.ask_where_download, p.profile_source, p.profile_dir, S.sync_ok, S.appVersion,
        p.hw_accel, p.background_mode, p.memory_saver, p.memory_saver_minutes,
        bmCount, (S.extensions || []).length,
      ]);
    }
    case "history": {
      const h = S.history || [];
      const first = h[0] || {};
      const last = h[h.length - 1] || {};
      return [internalState.historyQuery, h.length, S.history_total ?? "", first.url || "", first.title || "", first.last_visit_unix || 0, last.url || "", last.title || "", closedEntriesSig()].join("|");
    }
    case "bookmarks": {
      let count = 0;
      let first = "";
      let lastLabel = "";
      for (const root of S.bookmarks || []) {
        const flat = flattenBookmarks(root.children);
        const urls = flat.filter((n) => n.url);
        count += urls.length;
        if (!first && flat[0]) first = flat[0].name || "";
        if (flat.length) {
          const lastNode = flat[flat.length - 1];
          lastLabel = (lastNode.name || lastNode.url || "") + "|" + urls.length;
        }
      }
      const roots = (S.bookmarks || []).map((r) => [r.key, r.name || ""]);
      return [internalState.bookmarksQuery, internalState.bookmarksRoot, count, first, lastLabel, JSON.stringify(roots), JSON.stringify(internalState.collapsedFolders)].join("|");
    }
    case "extensions":
      return (
        JSON.stringify((S.extensions || []).map((e) => [e.id, e.enabled ? 1 : 0, e.pinned ? 1 : 0, e.name, e.description, e.version, e.icon_url, (e.permissions || []).join("\u0001")])) +
        "|" + internalState.extensionsQuery
      );
    case "downloads":
      return JSON.stringify(S.downloads || []);
    case "newtab":
      return JSON.stringify([
        (S.top_sites || []).slice(0, 10), p.name, p.account_email || "",
        S.sync_ok ? 1 : 0, S.bookmark_count ?? 0, (S.extensions || []).length,
      ]);
    default:
      return tab.internal || "";
  }
}

function renderInternal() {
  const tab = activeTab();
  const page = $("#internal-page");
  if (!page) return;
  if (!tab || !tab.internal) {
    if (!page.hidden) page.hidden = true;
    if (internalAckRaf) { cancelAnimationFrame(internalAckRaf); internalAckRaf = 0; }
    lastInternalPage = null;
    lastInternalTabId = null;
    lastInternalSig = null;
    return;
  }
  if (page.hidden) page.hidden = false;
  // Skip the full re-render when nothing this page displays has
  // changed: onState fires many times per page load, and rebuilding
  // the DOM each time flickered, dropped input focus, and reset
  // scroll. Real re-renders also preserve the scroll position.
  const samePage = tab.id === lastInternalTabId && tab.internal === lastInternalPage;
  const sig = internalSignature(tab);
  if (samePage && sig === lastInternalSig) return;
  const prevScroll = samePage ? page.scrollTop : 0;
  // Remember the focused field (if any) so a host-driven
  // re-render (sync/navigation changing the sig) does not steal
  // focus/caret or wipe uncommitted text in settings/NTP inputs.
  const ae = document.activeElement;
  const focusId = samePage && ae && page.contains(ae) ? ae.id : null;
  const focusValue = focusId && "value" in ae ? ae.value : null;
  const focusChecked = focusId && typeof ae.checked === "boolean" ? ae.checked : null;
  const selStart = ae && typeof ae.selectionStart === "number" ? ae.selectionStart : null;
  const selEnd = ae && typeof ae.selectionEnd === "number" ? ae.selectionEnd : selStart;
  const c = $("#internal-content");
  switch (tab.internal) {
    case "incognito": c.innerHTML = renderIncognito(); break;
    case "newtab": c.innerHTML = renderNewTab(); wireNewTab(); break;
    case "history": c.innerHTML = renderHistory(); wireHistory(); break;
    case "bookmarks": c.innerHTML = renderBookmarksManager(); wireBookmarksManager(); break;
    case "extensions": c.innerHTML = renderExtensions(); wireExtensions(); break;
    case "downloads":
      if (!(samePage && patchDownloadsPage())) c.innerHTML = renderDownloads();
      break;
    case "settings": c.innerHTML = renderSettings(); wireSettings(); break;
    default: c.innerHTML = "";
  }
  lastInternalPage = tab.internal;
  lastInternalTabId = tab.id;
  lastInternalSig = sig;
  // Tell the host this internal page has painted so it can release the
  // previous web page held visible behind the full-window UI surface.
  // Wait two frames: the first paints the internal DOM, the second
  // ensures that frame was presented before the backdrop is hidden
  // (no one-frame window-background flash). The ack carries tab id +
  // page so a stale ack from a previous internal tab can never hide
  // the new tab's freshly primed backdrop.
  if (internalAckRaf) cancelAnimationFrame(internalAckRaf);
  const ackPage = tab.internal;
  const ackTabId = tab.id;
  internalAckRaf = requestAnimationFrame(() => {
    internalAckRaf = requestAnimationFrame(() => {
      internalAckRaf = 0;
      const t = activeTab();
      if (t && t.id === ackTabId && t.internal === ackPage) {
        send({ cmd: "internal-rendered", id: ackTabId, page: ackPage });
      }
    });
  });
  page.scrollTop = samePage ? prevScroll : 0;
  if (focusId) {
    const el = document.getElementById(focusId);
    if (el) {
      if (focusValue !== null && "value" in el && el.value !== focusValue) el.value = focusValue;
      if (focusChecked !== null && "checked" in el) el.checked = focusChecked;
      el.focus();
      if (selStart !== null && el.setSelectionRange) {
        try { el.setSelectionRange(selStart, selEnd === null ? selStart : selEnd); } catch (e) {}
      }
    }
  }
}

function renderIncognito() {
  return `<div class="incognito-page">
    <div class="incognito-hat">${incognitoSvg(72)}</div>
    <h1>You've gone incognito</h1>
    <p class="incognito-sub">Now you can browse privately, and other people who use this device won't see your activity. Your downloads and bookmarks will be saved.</p>
    <ul class="incognito-points">
      <li>Chrome won't save your browsing history, cookies and site data, or information you enter in forms</li>
      <li>Your activity might still be visible to websites you visit, your employer or school, and your internet service provider</li>
      <li>Downloads and bookmarks will be saved</li>
    </ul>
  </div>`;
}
function renderNewTab() {
  const p = S.profile || {};
  const sites = (S.top_sites || []).slice(0, 10);
  const tiles = sites
    .map((s) => `<div class="ntp-tile" data-ntp-url="${esc(s.url)}" title="${esc(s.title)}">
        <span class="tile-icon"><img src="${esc(faviconUrl(s.url))}" alt="" onerror="this.classList.add('fav-broken')"></span>
        <span class="tile-name">${esc(s.title || s.host)}</span></div>`)
    .join("");
  return `<div id="ntp">
    <div id="ntp-logo" aria-label="Google"><span class="l1">G</span><span class="l2">o</span><span class="l3">o</span><span class="l4">g</span><span class="l5">l</span><span class="l6">e</span></div>
    <form id="ntp-search">${icon("search", 20)}<input id="ntp-input" type="text" placeholder="Search Google or type a URL" autocomplete="off" value="${esc((internalState.ntpQueries || {})[S.activeTabId || 0] || "")}"></form>
    <div id="ntp-shortcuts">${tiles}</div>
    ${S.sync_ok ? `<div id="ntp-sync-chip">${icon("sync", 15)}<span>Synced from your Chrome profile — ${S.bookmark_count} bookmarks • ${(S.extensions || []).length} extensions${p.account_email ? " • " + esc(p.account_email) : ""}</span></div>` : ""}
  </div>`;
}
function wireNewTab() {
  const ntpInput = $("#ntp-input");
  if (ntpInput) ntpInput.addEventListener("input", () => {
    internalState.ntpQueries[S.activeTabId || 0] = ntpInput.value;
  });
  $("#ntp-search").addEventListener("submit", (e) => {
    e.preventDefault();
    const url = resolveInput($("#ntp-input").value);
    if (url) {
      delete internalState.ntpQueries[S.activeTabId || 0];
      send({ cmd: "navigate", url });
    }
  });
  $$(".ntp-tile").forEach((t) =>
    t.addEventListener("click", () => send({ cmd: "navigate", url: t.dataset.ntpUrl }))
  );
}

function fmtTime(unixSecs) {
  if (!unixSecs) return "";
  const d = new Date(unixSecs * 1000);
  const today = new Date();
  const sameDay = d.toDateString() === today.toDateString();
  const time = d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  return sameDay ? time : `${d.toLocaleDateString([], { month: "short", day: "numeric" })} ${time}`;
}

function recentlyClosedCardHtml(limit) {
  const entries = closedEntriesList();
  if (!entries.length) return "";
  const rows = entries.slice(0, limit).map((e, i) => {
    const single = (e.count || (e.tabs || []).length || 0) <= 1;
    const t = (e.tabs || [])[0] || {};
    const sub = single ? (t.internal ? "" : (t.url || "")) : (e.tabs || []).map(closedEntryTabLabel).join(" • ");
    return `<div class="list-row rc-row" data-reopen-index="${i}" title="${esc(closedEntryTooltip(e))}">
        ${closedEntryFavHtml(e)}
        <div class="row-main"><div class="row-title">${esc(closedEntryLabel(e))}</div>${sub ? `<div class="row-sub">${esc(sub)}</div>` : ""}</div>
        <button class="btn small rc-restore" type="button">Restore</button>
      </div>`;
  }).join("");
  return `<div class="rc-block">
    <div class="rc-heading">Recently closed</div>
    <div class="card">${rows}</div>
  </div>`;
}

function historyRowsHtml(q) {
  const items = (S.history || []).filter(
    (h) => !q || h.title.toLowerCase().includes(q) || h.url.toLowerCase().includes(q)
  );
  // Cap DOM rows: rendering thousands of entries froze the page.
  const shown = items.slice(0, 250);
  const rows = shown
    .map((h) => `<div class="list-row" data-history-url="${esc(h.url)}">
        <img class="fav" src="${esc(faviconUrl(h.url))}" alt="" onerror="this.classList.add('fav-broken')">
        <div class="row-main"><div class="row-title">${esc(h.title || h.url)}</div>
        <div class="row-sub">${esc(h.url)}</div></div>
        <span class="row-time">${fmtTime(h.last_visit_unix)}</span></div>`)
    .join("");
  return `${rows || `<div class="empty-state">No history found.<br>Pages you visit in Chrome will appear here.</div>`}${items.length > shown.length ? `<div class="empty-state">Showing latest ${shown.length} of ${items.length} matching entries — refine your search to find older pages.</div>` : ""}`;
}
function wireHistoryRows() {
  $$("[data-history-url]").forEach((r) =>
    r.addEventListener("click", () => send({ cmd: "navigate", url: r.dataset.historyUrl }))
  );
  $$("#internal-content [data-reopen-index]").forEach((r) =>
    r.addEventListener("click", () => send({ cmd: "reopen-closed-index", index: Number(r.dataset.reopenIndex) }))
  );
}
function renderHistory() {
  const q = internalState.historyQuery.toLowerCase();
  const rcHtml = q ? "" : recentlyClosedCardHtml(8);
  return `<div class="page-wrap">
    <div class="page-title">History</div>
    <div class="page-sub">Synced from your Chrome profile history. Clearing here hides entries in this browser's synced view; real Chrome keeps its own history.${S.history_total > (S.history || []).length ? ` Only the most recent ${(S.history || []).length} of ${S.history_total} visits are kept in this view.` : ""}</div>
    <div id="history-rc">${rcHtml}</div>
    <div class="search-box">${icon("search", 18)}<input id="history-search" type="text" placeholder="Search history" value="${esc(internalState.historyQuery)}"></div>
    <div style="margin-bottom:16px"><button class="btn" id="clear-history-btn">${icon("trash", 16)} Clear synced history view</button></div>
    <div class="card" id="history-card">${historyRowsHtml(q)}</div>
  </div>`;
}
function wireHistory() {
  $("#history-search").addEventListener("input", (e) => {
    internalState.historyQuery = e.target.value;
    const q = internalState.historyQuery.toLowerCase();
    // Patch only the list card; rebuilding the whole page (including
    // the search input) on every keystroke flickered and lagged on
    // large histories.
    const card = $("#history-card");
    if (card) card.innerHTML = historyRowsHtml(q);
    const rc = $("#history-rc");
    if (rc) rc.innerHTML = q ? "" : recentlyClosedCardHtml(8);
    wireHistoryRows();
    const t = activeTab();
    if (t && t.internal === "history") lastInternalSig = internalSignature(t);
  });
  $("#clear-history-btn").addEventListener("click", () => send({ cmd: "clear-history" }));
  wireHistoryRows();
}

function bookmarkTreeHtml(nodes, depth, query) {
  let html = "";
  for (const n of nodes || []) {
    if (n.type === "folder") {
      const collapsed = internalState.collapsedFolders[n.guid || n.name];
      if (query) {
        html += bookmarkTreeHtml(n.children, depth + 1, query);
      } else {
        const folderLabel = (n.name || "").trim() || "Bookmarks";
        html += `<div class="folder-head" style="padding-left:${20 + depth * 18}px" data-folder-toggle="${esc(n.guid || n.name)}">${icon(collapsed ? "chevronRight" : "chevronDown", 18)} ${esc(folderLabel)}</div>`;
        if (!collapsed) html += bookmarkTreeHtml(n.children, depth + 1, query);
      }
    } else if (n.url) {
      if (query && !bookmarkLabel(n).toLowerCase().includes(query) && !n.url.toLowerCase().includes(query)) continue;
      html += `<div class="list-row" style="padding-left:${20 + depth * 18}px" data-bm-url="${esc(n.url)}">
        <img class="fav" src="${esc(faviconUrl(n.url))}" alt="" onerror="this.classList.add('fav-broken')">
        <div class="row-main"><div class="row-title">${esc(bookmarkLabel(n))}</div><div class="row-sub">${esc(n.url)}</div></div>
        <button class="row-btn" title="Delete bookmark" data-bm-delete="${esc(encodeURIComponent(JSON.stringify({ guid: n.guid || null, url: n.url, local: Boolean(n.local) })))}">${icon("trash", 18)}</button></div>`;
    }
  }
  return html;
}

function bookmarksCardHtml(q) {
  const roots = S.bookmarks || [];
  const query = (q || "").trim();
  if (query) {
    // Chrome's bookmark manager searches across every root/folder.
    const body = roots.map((root) => bookmarkTreeHtml(root.children, 0, query)).join("");
    return body || `<div class="empty-state">No bookmarks match your search.</div>`;
  }
  const root = roots.find((r) => r.key === internalState.bookmarksRoot) || roots[0];
  const body = root ? bookmarkTreeHtml(root.children, 0, "") : "";
  return body || `<div class="empty-state">No bookmarks here yet.</div>`;
}
function wireBookmarkCards() {
  $$("[data-folder-toggle]").forEach((f) =>
    f.addEventListener("click", () => {
      const k = f.dataset.folderToggle;
      internalState.collapsedFolders[k] = !internalState.collapsedFolders[k];
      renderInternal();
    })
  );
  $$("[data-bm-url]").forEach((r) =>
    r.addEventListener("click", (e) => {
      if (e.target.closest("[data-bm-delete]")) return;
      send({ cmd: "navigate", url: r.dataset.bmUrl });
    })
  );
  $$("[data-bm-delete]").forEach((b) =>
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      const arg = JSON.parse(decodeURIComponent(b.dataset.bmDelete));
      send({ cmd: "delete-bookmark", guid: arg.guid, url: arg.url, local: arg.local });
    })
  );
}
function renderBookmarksManager() {
  const roots = S.bookmarks || [];
  const rootButtons = roots
    .map((r) => `<button class="btn ${internalState.bookmarksRoot === r.key ? "filled" : ""}" data-bm-root="${esc(r.key)}">${esc(r.label)}</button>`)
    .join(" ");
  const q = internalState.bookmarksQuery.toLowerCase();
  return `<div class="page-wrap">
    <div class="page-title">Bookmarks</div>
    <div class="page-sub">Synced live from your Chrome profile (${S.bookmark_count} bookmarks). Edits made in Chrome appear here automatically; deletions here are stored in this browser's local sync state (real Chrome owns its bookmarks file).</div>
    <div style="display:flex;gap:8px;margin-bottom:16px;flex-wrap:wrap">${rootButtons}</div>
    <div class="search-box">${icon("search", 18)}<input id="bm-search" type="text" placeholder="Search bookmarks" value="${esc(internalState.bookmarksQuery)}"></div>
    <div class="card" id="bm-card">${bookmarksCardHtml(q)}</div>
  </div>`;
}
function wireBookmarksManager() {
  $$("[data-bm-root]").forEach((b) =>
    b.addEventListener("click", () => {
      internalState.bookmarksRoot = b.dataset.bmRoot;
      renderInternal();
    })
  );
  const search = $("#bm-search");
  if (search) {
    search.addEventListener("input", (e) => {
      internalState.bookmarksQuery = e.target.value;
      const card = $("#bm-card");
      if (card) {
        card.innerHTML = bookmarksCardHtml(internalState.bookmarksQuery.toLowerCase());
        wireBookmarkCards();
      }
      const t = activeTab();
      if (t && t.internal === "bookmarks") lastInternalSig = internalSignature(t);
    });
  }
  wireBookmarkCards();
}

function extensionsGridHtml(q) {
  const list = (S.extensions || []).filter(
    (x) => !q || x.name.toLowerCase().includes(q) || x.description.toLowerCase().includes(q)
  );
  const cards = list
    .map((x) => `<div class="ext-card">
      <div class="ext-card-head">
        <img src="${esc(x.icon_url)}" alt="" onerror="this.classList.add('fav-broken')">
        <div><div class="ext-card-name">${esc(x.name)}</div>
        <div style="color:var(--text-dim);font-size:11.5px;margin-top:2px">Version ${esc(x.version)} • Manifest V${x.manifest_version}</div></div>
      </div>
      <div class="ext-card-desc">${esc(x.description || "No description.")}</div>
      ${x.permissions && x.permissions.length ? `<div>${x.permissions.slice(0, 5).map((p) => `<span class="chip">${esc(p)}</span>`).join("")}</div>` : ""}
      <div class="ext-card-actions">
        <button class="btn" data-ext-pin="${esc(x.id)}">${icon("pin", 16)} ${x.pinned ? "Unpin" : "Pin to toolbar"}</button>
        <span class="spacer"></span>
        <button type="button" class="switch ${x.enabled ? "on" : ""}" data-ext-toggle="${esc(x.id)}" role="switch" aria-checked="${Boolean(x.enabled)}" aria-label="${esc(x.name)}" title="${x.enabled ? "Disable" : "Enable"}"></button>
        <button class="btn danger" data-ext-remove="${esc(x.id)}">Remove</button>
      </div></div>`)
    .join("");
  return cards || `<div class="empty-state">No extensions found in your Chrome profile.</div>`;
}
function renderExtensions() {
  const q = internalState.extensionsQuery.toLowerCase();
  return `<div class="page-wrap">
    <div class="page-title">Extensions</div>
    <div class="page-sub">Synced from your Chrome profile — names, icons, permissions and enabled/pinned state match what Chrome has installed. Enabled MV3 extensions run inside pages (staged copies loaded into WebView2); toggles reload your open pages immediately with the new extension set. WebView2 cannot host extension action popups, so a pinned extension's toolbar button opens its homepage here instead.</div>
    <div class="search-box">${icon("search", 18)}<input id="ext-search" type="text" placeholder="Search extensions" value="${esc(internalState.extensionsQuery)}"></div>
    <div class="ext-grid" id="ext-grid">${extensionsGridHtml(q)}</div>
  </div>`;
}
function wireExtensionCards() {
  $$("[data-ext-toggle]").forEach((el) =>
    el.addEventListener("click", () => {
      const on = el.classList.toggle("on");
      el.setAttribute("aria-checked", String(on));
      el.title = on ? "Disable" : "Enable";
      send({ cmd: "ext-set-enabled", id: el.dataset.extToggle, enabled: on });
    })
  );
  $$("[data-ext-pin]").forEach((b) =>
    b.addEventListener("click", () => {
      const ext = (S.extensions || []).find((x) => x.id === b.dataset.extPin);
      if (ext) send({ cmd: "ext-set-pinned", id: ext.id, pinned: !ext.pinned });
    })
  );
  $$("[data-ext-remove]").forEach((b) =>
    b.addEventListener("click", () => send({ cmd: "ext-remove", id: b.dataset.extRemove }))
  );
}
function wireExtensions() {
  const search = $("#ext-search");
  if (search) {
    search.addEventListener("input", (e) => {
      internalState.extensionsQuery = e.target.value;
      const grid = $("#ext-grid");
      if (grid) {
        grid.innerHTML = extensionsGridHtml(internalState.extensionsQuery.toLowerCase());
        wireExtensionCards();
      }
      const t = activeTab();
      if (t && t.internal === "extensions") lastInternalSig = internalSignature(t);
    });
  }
  wireExtensionCards();
}

function fmtBytes(n) {
  if (n < 1024) return n + " B";
  if (n < 1048576) return (n / 1024).toFixed(1) + " KB";
  return (n / 1048576).toFixed(1) + " MB";
}
function dlRowKey(d) {
  return [d.url || "", d.path || "", d.name || ""].join("\u0000");
}
function dlSubText(d) {
  let sub;
  if (d.status === "complete") sub = "Completed";
  else if (d.status === "failed") sub = "Failed";
  else if (d.status === "cancelled") sub = "Cancelled";
  else if (d.paused) sub = "Paused" + (d.received ? " • " + fmtBytes(d.received) + (d.total ? " of " + fmtBytes(d.total) : "") : "");
  else sub = d.received ? fmtBytes(d.received) + (d.total ? " of " + fmtBytes(d.total) + " (" + Math.min(100, Math.round((d.received / d.total) * 100)) + "%)" : "") : "Downloading\u2026";
  return sub + (d.path ? " \u2022 " + d.path : "");
}
function dlButtonsHtml(d) {
  if (d.status !== "downloading" || !d.path) return "";
  const attrs = `data-dl-path="${esc(encodeURIComponent(JSON.stringify(d.path)))}" data-dl-url="${esc(d.url || "")}"`;
  return d.paused
    ? `<button class="dl-btn" title="Resume" data-dl-resume ${attrs}>\u25B6</button><button class="dl-btn" title="Cancel" data-dl-cancel ${attrs}>\u2715</button>`
    : `<button class="dl-btn" title="Pause" data-dl-pause ${attrs}>\u275A\u275A</button><button class="dl-btn" title="Cancel" data-dl-cancel ${attrs}>\u2715</button>`;
}
function renderDownloads() {
  const dls = S.downloads || [];
  const rows = dls
    .slice()
    .reverse()
    .map((d) => {
      const btns = dlButtonsHtml(d);
      return `<div class="list-row dl-row" data-dl-key="${esc(encodeURIComponent(dlRowKey(d)))}" ${d.path ? `data-dl-open="${esc(encodeURIComponent(JSON.stringify(d.path)))}"` : ""}>
      ${icon("download", 20)}
      <div class="row-main"><div class="row-title">${esc(d.name)}</div>
      <div class="row-sub" data-dl-sub>${esc(dlSubText(d))}</div></div><div class="dl-actions" data-dl-actions>${btns}</div></div>`;
    })
    .join("");
  return `<div class="page-wrap">
    <div class="page-title">Downloads</div>
    <div class="page-sub">Files you download in this browser. (Your real Chrome download history stays in Chrome.)</div>
    <div class="card">${rows || `<div class="empty-state">No downloads yet.<br>Downloads will appear here.</div>`}</div>
  </div>`;
}
// Progress updates stream in many times per second. Patching the existing
// rows in place avoids rebuilding the whole Downloads page (and losing
// hover/scroll/button focus) on every state push.
function patchDownloadsPage() {
  const card = $("#internal-content .card");
  if (!card) return false;
  const dls = (S.downloads || []).slice().reverse();
  const rows = $$(".dl-row", card);
  if (rows.length !== dls.length) return false;
  for (let i = 0; i < dls.length; i++) {
    if (rows[i].dataset.dlKey !== encodeURIComponent(dlRowKey(dls[i]))) return false;
  }
  for (let i = 0; i < dls.length; i++) {
    const d = dls[i];
    const row = rows[i];
    const title = row.querySelector(".row-title");
    if (title && title.textContent !== d.name) title.textContent = d.name;
    const subEl = row.querySelector("[data-dl-sub]");
    const sub = dlSubText(d);
    if (subEl && subEl.textContent !== sub) subEl.textContent = sub;
    const slot = row.querySelector("[data-dl-actions]");
    if (slot) {
      const bhtml = dlButtonsHtml(d);
      if (slot._dlSig !== bhtml) {
        slot._dlSig = bhtml;
        if (slot.innerHTML !== bhtml) slot.innerHTML = bhtml;
      }
    }
  }
  return true;
}

const THEME_SWATCHES = ["#202124", "#000000", "#1a73e8", "#7b1fa2", "#00695c", "#c5221f", "#e37400", "#dee1e6", "#ffffff"];
/* ------------------------------------------------------------- settings
 * Layout mirrors chrome://settings: left category nav, "Search settings"
 * box, and one section card column. All sections are rendered; switching
 * nav items (or searching) shows/filters them in the DOM. Every control
 * is wired to a real preference (see wireSettings). */
let settingsSection = "you";
let settingsQuery = "";
let settingsPanelsOpen = {};

const SET_NAV_ICONS = {
  you: `<circle cx="12" cy="8" r="3.6"/><path d="M5 20c1.2-3.2 3.9-4.8 7-4.8s5.8 1.6 7 4.8"/>`,
  key: `<circle cx="8" cy="15" r="4"/><path d="M11 12 20.5 2.5"/><path d="M15.5 7.5l3 3"/>`,
  shield: `<path d="M12 3l7 2.8V11c0 4.8-3.4 8.1-7 9.5C8.4 19.1 5 15.8 5 11V5.8L12 3z"/><path d="M9 11.5l2.2 2.2L15.5 9"/>`,
  gauge: `<path d="M4.5 16.5a8 8 0 1 1 15 0"/><path d="M12 16.5l4.2-4.2"/><circle cx="12" cy="16.5" r="1" fill="currentColor" stroke="none"/>`,
  ai: `<path fill="currentColor" stroke="none" d="M11 3l1.7 5.8L18.5 10.5l-5.8 1.7L11 18l-1.7-5.8L3.5 10.5l5.8-1.7L11 3z"/><path fill="currentColor" stroke="none" d="M18.6 13.4l.8 2.6 2.6.8-2.6.8-.8 2.6-.8-2.6-2.6-.8 2.6-.8.8-2.6z"/>`,
  palette: `<circle cx="12" cy="12" r="8.6"/><circle cx="8.6" cy="9.6" r="1.05" fill="currentColor" stroke="none"/><circle cx="12.2" cy="7.7" r="1.05" fill="currentColor" stroke="none"/><circle cx="15.9" cy="10.1" r="1.05" fill="currentColor" stroke="none"/><path d="M12 20.5c2.9-.4 4.3-1.9 4.3-3.8 0-1.3-1-2.2-2.3-2.2h-1.4c-1 0-1.7-.8-1.7-1.7 0-.5.1-.9.4-1.3"/>`,
  monitor: `<rect x="3" y="4.5" width="18" height="12" rx="2"/><path d="M9.5 20h5M12 16.5V20"/>`,
  power: `<path d="M12 3v7.5"/><path d="M6.4 6.2a7.5 7.5 0 1 0 11.2 0"/>`,
  globeSt: `<circle cx="12" cy="12" r="8.6"/><path d="M3.4 12h17.2"/><path d="M12 3.4c2.6 2.4 3.9 5.3 3.9 8.6s-1.3 6.2-3.9 8.6c-2.6-2.4-3.9-5.3-3.9-8.6s1.3-6.2 3.9-8.6z"/>`,
  access: `<circle cx="12" cy="5" r="1.9" fill="currentColor" stroke="none"/><path d="M4 9.2h16M12 9.2v4.6M12 13.8 8.8 20M12 13.8l3.2 6.2"/>`,
  sliders: `<path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2.2"/><circle cx="9" cy="17" r="2.2"/>`,
  reset: `<path d="M4.6 9.2A8 8 0 1 1 4 13.8"/><path d="M4 3.8V9h5.2"/>`,
};
function navStrokeIcon(inner, size) {
  const s = size || 20;
  return `<svg viewBox="0 0 24 24" style="width:${s}px;height:${s}px;fill:none" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${inner}</svg>`;
}
function navIconFor(id) {
  switch (id) {
    case "downloads": return icon("download", 20);
    case "extensions": return icon("puzzle", 20);
    case "search": return icon("search", 20);
    case "about": return chromeLogoSvg(20);
    case "reset": return navStrokeIcon(SET_NAV_ICONS.reset, 20);
    default: return navStrokeIcon(SET_NAV_ICONS[id], 20);
  }
}
const SET_NAV_GROUPS = [
  [
    ["you", "You and Google", "you"],
    ["autofill", "Autofill and passwords", "key"],
    ["privacy", "Privacy and security", "shield"],
    ["performance", "Performance", "gauge"],
    ["ai", "AI in Chrome", "ai"],
    ["appearance", "Appearance", "palette"],
    ["search", "Search engine", "search"],
    ["defaultbrowser", "Default browser", "monitor"],
    ["startup", "On startup", "power"],
  ],
  [
    ["languages", "Languages", "globeSt"],
    ["downloads", "Downloads", "downloads"],
    ["accessibility", "Accessibility", "access"],
    ["system", "System", "sliders"],
    ["reset", "Reset settings", "reset"],
  ],
  [
    ["extensions", "Extensions", "extensions", true],
    ["about", "About Chrome", "about"],
  ],
];

function applySettingsFilter() {
  const q = settingsQuery.trim().toLowerCase();
  $$(".set-section").forEach((sec) => {
    if (!q) {
      sec.hidden = sec.dataset.setSec !== settingsSection;
      sec.style.display = "";
      sec.querySelectorAll(".set-row, .set-heading, .set-card, .set-panel").forEach((el) => (el.style.display = ""));
      sec.querySelectorAll(".set-row").forEach((r) => (r.style.borderTop = ""));
      sec.querySelectorAll(".set-panel").forEach((pan) => {
        pan.hidden = !settingsPanelsOpen[pan.id];
      });
      return;
    }
    let any = false;
    sec.hidden = false;
    const panels = Array.from(sec.querySelectorAll(".set-panel"));
    const panelHits = new Map();
    const toggleRows = new Set();
    panels.forEach((pan) => {
      const toggle = pan.dataset.for ? document.getElementById(pan.dataset.for) : null;
      const hit = Boolean(
        (toggle && toggle.textContent.toLowerCase().includes(q)) ||
        pan.textContent.toLowerCase().includes(q)
      );
      panelHits.set(pan, hit);
      if (toggle) toggleRows.add(toggle);
    });
    sec.querySelectorAll(".set-row").forEach((r) => {
      let insidePanel = null;
      for (const pan of panels) {
        if (pan.contains(r)) { insidePanel = pan; break; }
      }
      // A row with the hidden attribute (e.g. the Memory Saver delay
      // row when Memory Saver is off) is never visible, even if its
      // text matches the query. Counting it as visible left an empty
      // "Performance" card with only a stray separator.
      const hit = !r.hidden && (insidePanel
        ? panelHits.get(insidePanel)
        : (toggleRows.has(r) || r.textContent.toLowerCase().includes(q)));
      r.style.display = hit ? "" : "none";
      if (hit) any = true;
    });
    panels.forEach((pan) => {
      const hit = Boolean(panelHits.get(pan));
      pan.style.display = hit ? "" : "none";
      pan.hidden = !hit;
    });
    sec.querySelectorAll(".set-heading").forEach((h) => (h.style.display = any ? "" : "none"));
    sec.querySelectorAll(".set-card").forEach((c) => {
      let anyRowVisible = false;
      c.querySelectorAll(".set-row").forEach((r) => {
        const vis = !r.hidden && r.style.display !== "none";
        // Suppress the sibling-border on the first visible row so a
        // filtered card never opens with a stray horizontal line.
        r.style.borderTop = vis && !anyRowVisible ? "none" : "";
        if (vis) anyRowVisible = true;
      });
      c.style.display = anyRowVisible ? "" : "none";
    });
    sec.style.display = any ? "" : "none";
  });
}

function renderSettings() {
  const p = S.profile;
  const chev = `<span class="set-chev">${icon("chevronRight", 20)}</span>`;
  const extIco = `<span class="set-chev">${icon("external", 18)}</span>`;
  const row = (title, sub, control, attrs) =>
    `<div class="set-row" ${attrs || ""}><div class="s-main"><div class="s-title">${title}</div>${sub ? `<div class="s-sub">${sub}</div>` : ""}</div>${control || ""}</div>`;
  const section = (id, heading, inner) =>
    `<section class="set-section" data-set-sec="${id}" ${settingsSection === id || settingsQuery ? "" : "hidden"}>${heading ? `<div class="set-heading">${heading}</div>` : ""}${inner}</section>`;

  /* ---- You and Google ---- */
  let bookmarkCount = 0;
  for (const root of S.bookmarks || []) {
    bookmarkCount += flattenBookmarks(root.children).filter((n) => n.url).length;
  }
  const bannerArt = `<svg viewBox="0 0 120 64" style="width:130px;height:70px" aria-hidden="true">
    <rect x="34" y="14" width="52" height="36" rx="3" fill="none" stroke="#8ab4f8" stroke-width="2.4"/>
    <path d="M28 54h64" stroke="#8ab4f8" stroke-width="2.4" stroke-linecap="round"/>
    <rect x="44" y="24" width="13" height="9" rx="1.5" fill="#fbbc05"/>
    <rect x="61" y="24" width="13" height="9" rx="1.5" fill="#34a853"/>
    <rect x="92" y="8" width="12" height="22" rx="2.5" fill="none" stroke="#8ab4f8" stroke-width="2.2"/>
    <circle cx="98" cy="14" r="1.8" fill="#ea4335"/>
    <circle cx="22" cy="16" r="2.6" fill="#4285f4"/><circle cx="14" cy="28" r="2" fill="#fbbc05"/>
    <circle cx="98" cy="40" r="2.4" fill="#34a853"/><circle cx="108" cy="16" r="2" fill="#fbbc05"/>
  </svg>`;
  const youInner = `<div class="set-card">
      <div class="set-banner">${bannerArt}</div>
      <div class="set-row">
        ${p.avatar_url ? `<img class="set-avatar" src="${esc(p.avatar_url)}" alt="" onerror="this.classList.add('fav-broken')">` : `<span class="set-avatar">${esc((p.name || "Y").charAt(0).toUpperCase())}</span>`}
        <div class="s-main"><div class="s-title set-name">${esc(p.name)}</div>
        <div class="s-sub">${esc(p.account_email || (S.sync_ok ? "Sync on — " + p.profile_source : "Sync unavailable — " + p.profile_source))}</div>
        <div class="s-sub set-path" title="${esc(p.profile_dir)}">${esc(p.profile_dir)}</div></div>
        <button class="set-btn-primary" id="set-acct-btn">Google Account</button>
      </div>
      ${row("Bookmarks", `${bookmarkCount} bookmarks synced from Chrome`, chev, `data-open-internal="bookmarks"`)}
      ${row("History", "Pages visited in this browser and synced from Chrome", chev, `data-open-internal="history"`)}
      ${row("Extensions", `${(S.extensions || []).length} extensions synced from Chrome`, chev, `data-open-internal="extensions"`)}
    </div>
    <div class="set-note">This browser syncs (read-only) from your Google Chrome profile. Preferences changed in Settings are stored in this browser's local sync state and merged over the synced profile.</div>`;

  /* ---- Autofill and passwords ---- */
  const autofillInner = `<div class="set-card">
      ${row("Passwords", "Encrypted by Chrome per user — manage them in Google Password Manager", extIco, `data-open-url="https://passwords.google.com"`)}
      ${row("Payment methods", "", extIco, `data-open-url="https://pay.google.com"`)}
      ${row("Addresses and more", "", extIco, `data-open-url="https://myaccount.google.com/addresses"`)}
    </div>`;

  /* ---- Privacy and security ---- */
  const clearState = internalState.settingsClear || {};
  const privacyInner = `<div class="set-card">
      ${row(
        "Delete browsing data",
        "History and download history recorded in this browser",
        `<span class="set-chev">${icon("chevronDown", 20)}</span>`,
        `id="set-clear-btn"`
      )}
      <div class="set-panel" id="set-clear-panel" data-for="set-clear-btn" ${settingsPanelsOpen["set-clear-panel"] ? "" : "hidden"}>
        ${row("Time range", "", `<select class="set-select" id="set-clear-range">
            <option value="3600">Last hour</option>
            <option value="86400">Last 24 hours</option>
            <option value="604800">Last 7 days</option>
            <option value="2592000">Last 4 weeks</option>
            <option value="0" selected>All time</option>
          </select>`)}
        <label class="set-check"><input type="checkbox" id="set-clear-history" ${clearState.history !== false ? "checked" : ""}> Browsing history</label>
        <label class="set-check"><input type="checkbox" id="set-clear-downloads" ${clearState.downloads ? "checked" : ""}> Download history</label>
        <label class="set-check"><input type="checkbox" id="set-clear-cookies" ${clearState.cookies !== false ? "checked" : ""}> Cookies and other site data</label>
        <label class="set-check"><input type="checkbox" id="set-clear-cache" ${clearState.cache !== false ? "checked" : ""}> Cached images and files</label>
        <div class="set-panel-btns">
          <span class="s-sub" id="set-clear-done" ${internalState.settingsClearDone ? "" : "hidden"}>Done — browsing data cleared.</span>
          <button class="set-btn-primary" id="set-clear-go">Clear data</button>
        </div>
      </div>
      ${row("Your Chrome profile is untouched", "History, cookies, passwords and bookmarks in Google Chrome are never modified by this browser.", "")}
    </div>`;

  /* ---- Performance ---- */
  const msOn = p.memory_saver !== false;
  const msMins = p.memory_saver_minutes || 30;
  const msOptions = [[5, "5 minutes"], [15, "15 minutes"], [30, "30 minutes"], [60, "1 hour"]]
    .map(([v, l]) => `<option value="${v}" ${msMins === v ? "selected" : ""}>${l}</option>`).join("");
  const performanceInner = `<div class="set-card">
      ${row("Memory Saver", msOn ? `Inactive tabs are discarded after ${msMins === 60 ? "1 hour" : msMins + " minutes"} to free memory. Their place (and sign-ins) are kept; clicking the tab reloads it.` : "Disabled", `<button type="button" class="switch ${msOn ? "on" : ""}" id="set-ms-toggle" role="switch" aria-checked="${msOn}" aria-label="Memory Saver"></button>`)}
      ${row("Discard inactive tabs after", "", `<select class="set-select" id="set-ms-minutes">${msOptions}</select>`, `id="set-ms-row" ${msOn ? "" : "hidden"}`)}
      ${row("Energy Saver", "Managed by the WebView2 engine and your Windows power settings.", `<button class="set-btn" data-open-url="https://support.google.com/chrome">Learn more</button>`)}
    </div>`;
  const aiInner = `<div class="set-card">
      ${row("Gemini in Chrome", "AI features aren't available in this rewritten browser.", `<button class="set-btn" data-open-url="https://support.google.com/chrome">Learn more</button>`)}
    </div>`;

  /* ---- Appearance ---- */
  const swatches = THEME_SWATCHES.map((c) => {
    const selected = (p.theme_color || "").toLowerCase() === c.toLowerCase();
    return `<button class="swatch ${selected ? "selected" : ""}" data-theme-swatch="${c}" style="background:${c}" title="${c}"></button>`;
  }).join("");
  const modeOptions = [["device", "Device"], ["dark", "Dark"], ["light", "Light"]]
    .map(([v, l]) => `<option value="${v}" ${(p.color_mode || "device") === v ? "selected" : ""}>${l}</option>`).join("");
  const bbMode = p.bookmark_bar_mode || (p.bookmark_bar_shown ? "always" : "ntp");
  const bbOptions = [
    ["always", "Show on all pages"],
    ["ntp", "Only show on New Tab page"],
    ["never", "Never show"],
  ].map(([v, l]) => `<option value="${v}" ${bbMode === v ? "selected" : ""}>${l}</option>`).join("");
  const fontOptions = [
    ["very_small", "Very small"], ["small", "Small"], ["medium", "Medium (Recommended)"], ["large", "Large"], ["very_large", "Very large"],
  ].map(([v, l]) => `<option value="${v}" ${(p.font_size || "medium") === v ? "selected" : ""}>${l}</option>`).join("");
  const homeOn = p.show_home_button !== false;
  const homeCustom = Boolean(p.homepage);
  const appearanceInner = `<div class="set-card">
      ${row("Theme", `Colour synced from your Chrome theme: ${esc(p.theme_color || "default")}. Pick a colour to override it locally.`, `<div style="display:flex;gap:7px;flex:none">${swatches}</div>`)}
      ${row("Mode", "", `<select class="set-select" id="set-color-mode">${modeOptions}</select>`)}
      ${row("Show home button", homeOn ? "Enabled" : "Disabled", `<button type="button" class="switch ${homeOn ? "on" : ""}" id="set-home-toggle" role="switch" aria-checked="${homeOn}" aria-label="Show home button"></button>`)}
      <div id="set-home-rows" ${homeOn ? "" : "hidden"}>
        <label class="set-row set-row-sub set-row-click">
          <input type="radio" name="home-kind" value="ntp" ${homeCustom ? "" : "checked"}>
          <span class="s-main"><span class="s-title">New Tab page</span></span>
        </label>
        <div class="set-row set-row-sub">
          <input type="radio" name="home-kind" value="custom" ${homeCustom ? "checked" : ""}>
          <input class="set-input" id="set-homepage" type="text" style="flex:1" placeholder="https://example.com/" value="${esc(p.homepage || "")}" ${homeCustom ? "" : "disabled"}>
        </div>
      </div>
      ${row("Bookmarks bar", "", `<select class="set-select" id="set-bb-mode">${bbOptions}</select>`)}
      ${row("Font size", "Size of text in this browser's own UI and pages", `<select class="set-select" id="set-font-size">${fontOptions}</select>`)}
    </div>`;

  /* ---- Search engine ---- */
  const engines = {
    "https://www.google.com/search?q={searchTerms}": "Google",
    "https://www.duckduckgo.com/?q={searchTerms}": "DuckDuckGo",
    "https://www.bing.com/search?q={searchTerms}": "Bing",
  };
  const isCustomEngine = !Object.prototype.hasOwnProperty.call(engines, p.search_url_template);
  const engineOptions = (isCustomEngine ? `<option value="${esc(p.search_url_template || "")}" selected>Custom search engine</option>` : "") +
    Object.entries(engines)
      .map(([tpl, name]) => `<option value="${esc(tpl)}" ${p.search_url_template === tpl ? "selected" : ""}>${esc(name)}</option>`)
      .join("");
  const searchInner = `<div class="set-card">
      ${row("Search engine used in the address bar", "", `<select class="set-select" id="set-search-engine">${engineOptions}</select>`)}
      ${row(
        "Custom search engine",
        "URL template containing {searchTerms}, e.g. https://example.com/search?q={searchTerms}",
        `<input class="set-input" id="set-custom-engine" type="text" style="width:230px" placeholder="https://…?q={searchTerms}" value="${isCustomEngine ? esc(p.search_url_template || "") : ""}"><button class="set-btn" id="set-custom-engine-save">Save</button>`
      )}
    </div>`;

  /* ---- Default browser ---- */
  const defaultInner = `<div class="set-card">
      ${row("Google Chrome Rust", "Make Google Chrome Rust the default browser", `<button class="set-btn-primary" id="set-def-btn">Make default</button>`)}
      ${row("In Windows Settings, choose Google Chrome Rust under Default apps → Web browser.", "", "")}
    </div>`;

  /* ---- On startup ---- */
  const startupMode = p.startup_mode || "newtab";
  const sRadio = (value, label) =>
    `<label class="set-row set-row-click"><input type="radio" name="startup-mode" value="${value}" ${startupMode === value ? "checked" : ""}><span class="s-main"><span class="s-title">${label}</span></span></label>`;
  const startupInner = `<div class="set-card">
      ${sRadio("newtab", "Open the New Tab page")}
      ${sRadio("restore", "Continue where you left off")}
      ${sRadio("urls", "Open a specific page or set of pages")}
      <div class="set-row" id="set-startup-url-row"><div class="s-main"><textarea class="set-textarea" id="set-startup-urls" rows="3" placeholder="https://example.com/" ${startupMode === "urls" ? "" : "disabled"}>${esc((p.startup_urls || []).join("\n"))}</textarea></div></div>
    </div>`;

  /* ---- Languages ---- */
  const languagesInner = `<div class="set-card">
      ${row("Preferred languages", "The browser chrome follows your Windows display language.", `<button class="set-btn" data-open-url="https://translate.google.com">Google Translate</button>`)}
    </div>`;

  /* ---- Downloads ---- */
  const downloadsInner = `<div class="set-card">
      ${row(
        "Location",
        p.download_dir ? "Custom download folder." : "Your Windows Downloads folder.",
        `<input class="set-input" id="set-dl-dir" type="text" style="width:210px" placeholder="Downloads folder" value="${esc(p.download_dir || "")}"><button class="set-btn" id="set-dl-choose">Choose…</button><button class="set-btn" id="set-dl-open">Open</button>`
      )}
      ${row("Ask where to save each file before downloading", "", `<button type="button" class="switch ${p.ask_where_download ? "on" : ""}" id="set-ask-toggle" role="switch" aria-checked="${Boolean(p.ask_where_download)}" aria-label="Ask where to save each file before downloading"></button>`)}
    </div>`;

  /* ---- Accessibility ---- */
  const fontLabel = [["very_small", "Very small"], ["small", "Small"], ["medium", "Medium (Recommended)"], ["large", "Large"], ["very_large", "Very large"]]
    .find(([v]) => v === (p.font_size || "medium"))?.[1] || "Medium (Recommended)";
  const a11yInner = `<div class="set-card">
      ${row("Font size", esc(fontLabel), chev, `data-set-section="appearance"`)}
      ${row("Zoom", "Press Ctrl and +, Ctrl and −, or Ctrl 0 to zoom pages.", "")}
    </div>`;

  /* ---- System ---- */
  const hwOn = p.hw_accel !== false;
  const bgOn = Boolean(p.background_mode);
  const systemInner = `<div class="set-card">
      ${row("Use hardware acceleration when available", hwOn ? "" : "Web pages use software rendering (slower, but works around GPU driver issues).", `<button type="button" class="switch ${hwOn ? "on" : ""}" id="set-hwaccel-toggle" role="switch" aria-checked="${hwOn}" aria-label="Use hardware acceleration when available"></button>`)}
      ${row("Continue running background apps when Google Chrome Rust is closed", bgOn ? "Closing the window hides Google Chrome Rust instead of quitting it. Relaunch Google Chrome Rust to bring the window back." : "", `<button type="button" class="switch ${bgOn ? "on" : ""}" id="set-bg-toggle" role="switch" aria-checked="${bgOn}" aria-label="Continue running background apps when Google Chrome Rust is closed"></button>`)}
      ${row("Open your computer's system settings", "", extIco, `data-open-path="ms-settings:"`)}
    </div>`;

  /* ---- Reset settings ---- */
  const resetInner = `<div class="set-card">
      ${row("Restore all settings to their original defaults", "Theme, search engine, font size, mode, startup, downloads and homepage. Bookmarks and history are kept.", `<button class="set-btn" id="set-reset-settings">Reset settings</button>`)}
      ${row("Reset local sync state", "Clears bookmarks you starred, hidden bookmarks, extension toggles/pins and appearance overrides made in this browser, and re-syncs purely from Chrome.", `<button class="set-btn" id="set-reset-local">Reset</button>`)}
    </div>`;

  /* ---- About ---- */
  const aboutInner = `<div class="set-card"><div class="set-about">
      ${chromeLogoSvg(56)}
      <div class="set-about-title">Google Chrome Rust</div>
      <div class="s-sub">Version ${esc(S.appVersion || "—")}</div>
      <div class="s-sub" style="max-width:460px;margin:14px auto 4px;line-height:1.55">Google Chrome Rust is a Rust rewrite of Google Chrome. Your profile, bookmarks, history and extensions sync from Google Chrome; the page engine is WebView2 (Chromium).</div>
      <div class="set-about-btns">
        <button class="set-btn-primary" id="set-about-btn">Open on GitHub</button>
        <button class="set-btn" data-open-url="https://github.com/dj3400/rust-chrome/releases">Release notes</button>
      </div>
    </div></div>`;

  const sectionsHtml = [
    section("you", "You and Google", youInner),
    section("autofill", "Autofill and passwords", autofillInner),
    section("privacy", "Privacy and security", privacyInner),
    section("performance", "Performance", performanceInner),
    section("ai", "AI in Chrome", aiInner),
    section("appearance", "Appearance", appearanceInner),
    section("search", "Search engine", searchInner),
    section("defaultbrowser", "Default browser", defaultInner),
    section("startup", "On startup", startupInner),
    section("languages", "Languages", languagesInner),
    section("downloads", "Downloads", downloadsInner),
    section("accessibility", "Accessibility", a11yInner),
    section("system", "System", systemInner),
    section("reset", "Reset settings", resetInner),
    section("about", "", aboutInner),
  ].join("");

  const navHtml = SET_NAV_GROUPS.map((group, gi) => {
    const items = group.map(([id, label, ico, ext]) => {
      const active = !settingsQuery && settingsSection === id && id !== "you";
      return `<button class="set-nav-item${active ? " active" : ""}" data-set-section="${id}">${navIconFor(ico)}<span class="set-nav-lbl">${label}</span>${ext ? `<span class="set-nav-ext">${icon("external", 15)}</span>` : ""}</button>`;
    }).join("");
    return (gi ? `<div class="set-nav-div"></div>` : "") + items;
  }).join("");

  return `<div class="set-shell${document.body.dataset.theme === "light" ? " light" : ""}">
    <aside class="set-nav">
      <div class="set-brand">${chromeLogoSvg(26)}<span>Settings</span></div>
      ${navHtml}
    </aside>
    <div class="set-main">
      <div class="set-search">${icon("search", 18)}<input id="set-search" type="text" placeholder="Search settings" autocomplete="off" value="${esc(settingsQuery)}"></div>
      ${sectionsHtml}
    </div>
  </div>`;
}

let settingsDlWired = false;
// Downloads click delegation lives at top level (not inside
// wireSettings): the downloads internal page must work without
// visiting Settings first. Pause/resume/cancel buttons and
// click-to-open rows all route through here.
if (!settingsDlWired) {
  settingsDlWired = true;
  document.addEventListener("click", (e) => {
    const pb = e.target.closest("[data-dl-pause],[data-dl-resume],[data-dl-cancel]");
    if (pb) {
      const cmd = pb.hasAttribute("data-dl-pause") ? "download-pause" : pb.hasAttribute("data-dl-resume") ? "download-resume" : "download-cancel";
      let path = "";
      try { path = JSON.parse(decodeURIComponent(pb.dataset.dlPath || "")); } catch (err) {}
      send({ cmd, path, url: pb.dataset.dlUrl || "" });
      return;
    }
    const rowEl = e.target.closest("[data-dl-open]");
    if (rowEl) send({ cmd: "open-path", path: JSON.parse(decodeURIComponent(rowEl.dataset.dlOpen)) });
  });
}
function wireSettings() {
  const p = S.profile;
  const goto = (id) => {
    if (id === "extensions") {
      send({ cmd: "open-internal", page: "extensions" });
      return;
    }
    settingsSection = id;
    settingsQuery = "";
    renderInternal();
    const pg = $("#internal-page");
    if (pg) pg.scrollTop = 0;
  };
  $$("[data-set-section]").forEach((el) =>
    el.addEventListener("click", () => goto(el.dataset.setSection))
  );
  $$("[data-open-url]").forEach((el) =>
    el.addEventListener("click", (e) => { e.stopPropagation(); send({ cmd: "open-tab", url: el.dataset.openUrl }); })
  );
  $$("[data-open-path]").forEach((el) =>
    el.addEventListener("click", () => send({ cmd: "open-path", path: el.dataset.openPath }))
  );
  $$("[data-open-internal]").forEach((el) =>
    el.addEventListener("click", () => send({ cmd: "open-internal", page: el.dataset.openInternal }))
  );
  const searchBox = $("#set-search");
  if (searchBox) searchBox.addEventListener("input", () => {
    settingsQuery = searchBox.value;
    $$(".set-nav-item").forEach((b) =>
      b.classList.toggle("active", !settingsQuery && b.dataset.setSection === settingsSection && settingsSection !== "you")
    );
    applySettingsFilter();
  });

  $$("[data-theme-swatch]").forEach((b) =>
    b.addEventListener("click", () => send({ cmd: "set-theme", color: b.dataset.themeSwatch }))
  );
  const colorMode = $("#set-color-mode");
  if (colorMode) colorMode.addEventListener("change", () => send({ cmd: "set-color-mode", mode: colorMode.value }));
  const bbMode = $("#set-bb-mode");
  if (bbMode) bbMode.addEventListener("change", () => send({ cmd: "set-bookmark-bar-mode", mode: bbMode.value }));
  const fontSel = $("#set-font-size");
  if (fontSel) fontSel.addEventListener("change", () => send({ cmd: "set-font-size", size: fontSel.value }));

  const homeToggle = $("#set-home-toggle");
  if (homeToggle) homeToggle.addEventListener("click", () => {
    const on = homeToggle.classList.toggle("on");
    homeToggle.setAttribute("aria-checked", String(on));
    send({ cmd: "set-show-home", shown: on });
  });
  const hwToggle = $("#set-hwaccel-toggle");
  if (hwToggle) hwToggle.addEventListener("click", () => {
    const on = hwToggle.classList.toggle("on");
    hwToggle.setAttribute("aria-checked", String(on));
    send({ cmd: "set-hw-accel", enabled: on });
  });
  const bgToggle = $("#set-bg-toggle");
  if (bgToggle) bgToggle.addEventListener("click", () => {
    const on = bgToggle.classList.toggle("on");
    bgToggle.setAttribute("aria-checked", String(on));
    send({ cmd: "set-background-mode", enabled: on });
  });
  const msToggle = $("#set-ms-toggle");
  if (msToggle) msToggle.addEventListener("click", () => {
    const on = msToggle.classList.toggle("on");
    msToggle.setAttribute("aria-checked", String(on));
    const msRow = $("#set-ms-row");
    if (msRow) msRow.hidden = !on;
    send({ cmd: "set-memory-saver", enabled: on });
  });
  const msMinsSel = $("#set-ms-minutes");
  if (msMinsSel) msMinsSel.addEventListener("change", () => send({ cmd: "set-memory-saver-minutes", minutes: Number(msMinsSel.value) }));
  const homeInput = $("#set-homepage");
  const syncHomeInput = () => {
    const custom = (document.querySelector('input[name="home-kind"]:checked') || {}).value === "custom";
    if (homeInput) homeInput.disabled = !custom;
  };
  $$('input[name="home-kind"]').forEach((r) => r.addEventListener("change", () => {
    syncHomeInput();
    if (r.value === "ntp") send({ cmd: "set-homepage", url: "" });
    else if (homeInput && homeInput.value.trim()) send({ cmd: "set-homepage", url: homeInput.value });
  }));
  if (homeInput) homeInput.addEventListener("change", () => {
    if ((document.querySelector('input[name="home-kind"]:checked') || {}).value === "custom") {
      send({ cmd: "set-homepage", url: homeInput.value });
    }
  });

  const acct = $("#set-acct-btn");
  if (acct) acct.addEventListener("click", () => send({ cmd: "open-tab", url: "https://accounts.google.com/" }));
  const defBtn = $("#set-def-btn");
  if (defBtn) defBtn.addEventListener("click", () => send({ cmd: "open-path", path: "ms-settings:defaultapps" }));

  const sel = $("#set-search-engine");
  if (sel) sel.addEventListener("change", () => send({ cmd: "set-search-template", template: sel.value }));
  const customSave = $("#set-custom-engine-save");
  if (customSave) customSave.addEventListener("click", () => {
    const input = $("#set-custom-engine");
    const tpl = input.value.trim();
    if (!tpl.includes("{searchTerms}")) {
      input.style.borderColor = "var(--danger)";
      input.focus();
      return;
    }
    input.style.borderColor = "";
    send({ cmd: "set-search-template", template: tpl });
  });

  const sendStartup = () => {
    const mode = (document.querySelector('input[name="startup-mode"]:checked') || {}).value || "restore";
    const urls = ($("#set-startup-urls")?.value || "").split(/\r?\n/).map((s) => s.trim()).filter((s) => s.includes("://"));
    send({ cmd: "set-startup", mode, urls });
    const ta = $("#set-startup-urls");
    if (ta) ta.disabled = mode !== "urls";
  };
  $$('input[name="startup-mode"]').forEach((r) => r.addEventListener("change", sendStartup));
  const startupUrls = $("#set-startup-urls");
  if (startupUrls) startupUrls.addEventListener("change", sendStartup);

  const dlDir = $("#set-dl-dir");
  if (dlDir) dlDir.addEventListener("change", () => send({ cmd: "set-download-dir", path: dlDir.value }));
  const dlChoose = $("#set-dl-choose");
  if (dlChoose) dlChoose.addEventListener("click", () => send({ cmd: "choose-download-dir" }));
  const dlOpen = $("#set-dl-open");
  if (dlOpen) dlOpen.addEventListener("click", () => send({ cmd: "open-downloads-dir" }));
  const askToggle = $("#set-ask-toggle");
  if (askToggle) askToggle.addEventListener("click", () => {
    const on = askToggle.classList.toggle("on");
    askToggle.setAttribute("aria-checked", String(on));
    send({ cmd: "set-ask-where", ask: on });
  });

  const clearBtn = $("#set-clear-btn");
  if (clearBtn) clearBtn.addEventListener("click", () => {
    const panel = $("#set-clear-panel");
    if (panel) {
      const open = panel.hidden;
      panel.hidden = !open;
      settingsPanelsOpen[panel.id] = open;
      if (open) {
        internalState.settingsClearDone = false;
        const done = $("#set-clear-done");
        if (done) done.hidden = true;
      }
    }
  });
  for (const [id, key] of [
    ["set-clear-history", "history"],
    ["set-clear-downloads", "downloads"],
    ["set-clear-cookies", "cookies"],
    ["set-clear-cache", "cache"],
  ]) {
    const cb = $("#" + id);
    if (cb) cb.addEventListener("change", () => {
      internalState.settingsClear[key] = cb.checked;
    });
  }
  const clearGo = $("#set-clear-go");
  if (clearGo) clearGo.addEventListener("click", () => {
    const opts = {
      history: $("#set-clear-history")?.checked ?? true,
      downloads: $("#set-clear-downloads")?.checked ?? false,
      cookies: $("#set-clear-cookies")?.checked ?? false,
      cache: $("#set-clear-cache")?.checked ?? false,
    };
    internalState.settingsClear = { ...internalState.settingsClear, ...opts };
    send({
      cmd: "clear-browsing-data",
      secs: Number($("#set-clear-range")?.value || 0),
      ...opts,
    });
    internalState.settingsClearDone = true;
    const done = $("#set-clear-done");
    if (done) done.hidden = false;
  });

  const resetSettings = $("#set-reset-settings");
  if (resetSettings) resetSettings.addEventListener("click", () => {
    if (!resetSettings.classList.contains("danger-armed")) {
      resetSettings.classList.add("danger-armed");
      resetSettings.textContent = "Click again to confirm";
      setTimeout(() => {
        resetSettings.classList.remove("danger-armed");
        resetSettings.textContent = "Reset settings";
      }, 3000);
      return;
    }
    send({ cmd: "reset-settings" });
  });
  const reset = $("#set-reset-local");
  if (reset) reset.addEventListener("click", () => send({ cmd: "reset-local-state" }));
  const aboutBtn = $("#set-about-btn");
  if (aboutBtn) aboutBtn.addEventListener("click", () => send({ cmd: "open-tab", url: "https://github.com/dj3400/rust-chrome" }));

  if (settingsQuery) applySettingsFilter();
}

/* ------------------------------------------------------------- omnibox */
const omniInput = $("#omni-input");
const omniBox = $("#omnibox");
const omniDrop = $("#omni-dropdown");
window.__omniReadyReady = true;

function buildSuggestions(query) {
  const q = query.trim().toLowerCase();
  const out = [];
  // Empty query: don't emit a blank search row with a dead click.
  if (!q) return out;
  const searchUrl = resolveInput(query);
  out.push({ kind: "search", label: query.trim(), url: searchUrl, hint: "Google Search" });
  const seen = new Set();
  const add = (item) => {
    if (seen.has(item.url)) return;
    seen.add(item.url);
    out.push(item);
  };
  for (const h of S.history || []) {
    if (h.url.toLowerCase().includes(q) || (h.title || "").toLowerCase().includes(q)) {
      add({ kind: "history", label: h.title || h.url, url: h.url, hint: hostOf(h.url) });
      if (out.length >= 7) break;
    }
  }
  for (const root of S.bookmarks || []) {
    for (const n of flattenBookmarks(root.children)) {
      const bLabel = bookmarkLabel(n);
      if (bLabel.toLowerCase().includes(q) || n.url.toLowerCase().includes(q)) {
        add({ kind: "bookmark", label: bLabel, url: n.url, hint: hostOf(n.url) });
        if (out.length >= 9) break;
      }
    }
    if (out.length >= 9) break;
  }
  return out;
}

/* Live search-engine suggestions (host-fetched; see "suggest" IPC). */
let liveSuggestions = [];
let liveForQuery = "";
let suggestSeq = 0;
let pendingSuggestId = 0;
let pendingSuggestQ = "";
let suggestTimer = 0;
let omniBlurTimer = 0;
let lastSugKey = "";
function renderSuggestions() {
  const q = omniInput.value;
  omniSuggestions = buildSuggestions(q);
  if (liveForQuery === q && liveSuggestions.length) {
    const seen = new Set(omniSuggestions.map((s) => (s.label || "").toLowerCase()));
    for (const text of liveSuggestions) {
      const key = text.toLowerCase();
      if (seen.has(key)) continue;
      seen.add(key);
      omniSuggestions.push({ kind: "live", label: text, url: resolveInput(text), hint: "" });
    }
  }
  if (omniSuggestions.length > 9) omniSuggestions.length = 9;
  if (!omniSuggestions.length) {
    ungateReveal(omniDrop);
    if (!omniDrop.hidden) omniDrop.hidden = true;
    if (omniDrop.innerHTML) omniDrop.innerHTML = "";
    lastSugKey = "";
    omniSelected = -1;
    syncPopupExpanded();
    return;
  }
  if (omniSelected >= omniSuggestions.length) omniSelected = -1;
  const sugKey = JSON.stringify(omniSuggestions);
  if (sugKey === lastSugKey && omniDrop.children.length === omniSuggestions.length) {
    // Arrow-key navigation and repeated renders with the same list only
    // move the highlight. Rebuilding innerHTML here re-decoded every
    // favicon and dimmed/flickered the whole dropdown on each keypress.
    if (omniDrop.hidden) {
      omniDrop.hidden = false;
      gateUntilExpanded(omniDrop);
      syncPopupExpanded();
    }
    $$("[data-sug]", omniDrop).forEach((row) => {
      const selected = Number(row.dataset.sug) === omniSelected;
      if (row.classList.contains("selected") !== selected) row.classList.toggle("selected", selected);
    });
    return;
  }
  lastSugKey = sugKey;
  omniDrop.innerHTML = omniSuggestions
    .map((sug, i) => `<div class="omni-row ${i === omniSelected ? "selected" : ""}" data-sug="${i}">
      ${sug.kind === "search" || sug.kind === "live" ? icon("search", 16) : `<img src="${esc(faviconUrl(sug.url))}" alt="" onerror="this.classList.add('fav-broken')">`}
      <span class="omni-text">${esc(sug.label)}</span>
      <span class="omni-hint">${esc(sug.hint || "")}</span></div>`)
    .join("");
  omniDrop.hidden = false;
  gateUntilExpanded(omniDrop);
  syncPopupExpanded();
  $$("[data-sug]", omniDrop).forEach((row) => {
    row.addEventListener("mousedown", (e) => {
      e.preventDefault();
      const sug = omniSuggestions[Number(row.dataset.sug)];
      if (!sug || !sug.url) return;
      // Chrome: Ctrl/Cmd/middle-click a suggestion opens it in a
      // new tab instead of navigating the current one.
      if (e.ctrlKey || e.metaKey || e.button === 1) {
        hideSuggestions();
        omniInput.blur();
        send({ cmd: "open-tab", url: sug.url });
      } else {
        navigateTo(sug.url);
      }
    });
    row.addEventListener("mouseenter", () => setStatus(sugUrl(row)));
  });
}
omniDrop.addEventListener("mouseleave", () => setStatus(""));
function sugUrl(row) {
  const sug = omniSuggestions[Number(row.dataset.sug)];
  return sug ? sug.url : "";
}
function hideSuggestions() {
  clearTimeout(omniBlurTimer);
  omniBlurTimer = 0;
  ungateReveal(omniDrop);
  if (!omniDrop.hidden) omniDrop.hidden = true;
  omniSelected = -1;
  syncPopupExpanded();
  setStatus("");
}
function navigateTo(url) {
  hideSuggestions();
  omniInput.blur();
  send({ cmd: "navigate", url });
}

omniInput.addEventListener("focus", () => {
  clearTimeout(omniBlurTimer);
  omniBlurTimer = 0;
  send({ cmd: "omnibox-focus" });
  omniEditing = true;
  omniBox.classList.add("focused");
  if (omniRestoreSelection && omniSavedSelStart !== null) {
    try {
      omniInput.setSelectionRange(omniSavedSelStart, omniSavedSelEnd === null ? omniSavedSelStart : omniSavedSelEnd);
    } catch (e) {}
  } else {
    omniInput.select();
  }
  omniRestoreSelection = false;
  renderSuggestions();
});
omniInput.addEventListener("blur", () => {
  // Alt-Tab away fires a window blur (document loses focus);
  // Chrome does NOT cancel the omnibox edit for that — the text
  // survives and focus returns on the way back. A blur while the
  // window still has focus (clicking the page) does cancel it.
  const windowBlur = winBlurred || !document.hasFocus();
  winBlurred = false;
  omniEditing = false;
  if (windowBlur) {
    omniWasEditingAtWindowBlur = true;
    omniSavedSelStart = typeof omniInput.selectionStart === "number" ? omniInput.selectionStart : null;
    omniSavedSelEnd = typeof omniInput.selectionEnd === "number" ? omniInput.selectionEnd : omniSavedSelStart;
    // Keep the host's editing flag set across the Alt-Tab: on
    // return, the host focuses the UI surface (not the page)
    // while this is true. (Focus event on return re-sends
    // omnibox-focus via omniInput.focus() anyway.)
    send({ cmd: "omnibox-focus" });
  } else {
    omniDirty = false;
    omniSavedSelStart = null;
    omniSavedSelEnd = null;
    omniRestoreSelection = false;
    send({ cmd: "omnibox-blur" });
  }
  if (omniBox.classList.contains("focused")) omniBox.classList.remove("focused");
  clearTimeout(omniBlurTimer);
  omniBlurTimer = setTimeout(hideSuggestions, 120);
  renderToolbar();
});
window.addEventListener("blur", () => { winBlurred = true; });
window.addEventListener("focus", () => {
  winBlurred = false;
  if (omniWasEditingAtWindowBlur) {
    omniWasEditingAtWindowBlur = false;
    omniEditing = true;
    omniBox.classList.add("focused");
    // Preserve text + caret/selection across Alt-Tab (don't select-all).
    omniRestoreSelection = true;
    omniInput.focus();
  }
});
// Dismiss suggestions the moment a press lands outside the
// omnibox instead of waiting out the blur timer (the expanded
// UI layer covers the page until the collapse lands).
document.addEventListener("mousedown", (e) => {
  if (!omniDrop.hidden && !omniBox.contains(e.target) && !omniDrop.contains(e.target)) {
    hideSuggestions();
  }
}, true);
omniInput.addEventListener("input", () => {
  omniDirty = omniInput.value !== omniSyncedText;
  omniSelected = -1;
  renderSuggestions();
  clearTimeout(suggestTimer);
  const q = omniInput.value;
  if (q.trim().length < 2) return;
  suggestTimer = setTimeout(() => {
    if (omniInput.value !== q) return;
    const id = ++suggestSeq;
    pendingSuggestId = id;
    pendingSuggestQ = q;
    send({ cmd: "suggest", id, q });
  }, 180);
});
omniInput.addEventListener("keydown", (e) => {
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    const n = omniSuggestions.length;
    if (!n) return;
    omniSelected =
      e.key === "ArrowDown"
        ? (omniSelected + 1) % n
        : omniSelected <= 0
          ? n - 1
          : omniSelected - 1;
    renderSuggestions();
    const sug = omniSuggestions[omniSelected];
    if (sug) setStatus(sug.url);
  } else if (e.key === "Enter") {
    e.preventDefault();
    let url = null;
    if (omniSelected >= 0 && omniSuggestions[omniSelected]) {
      url = omniSuggestions[omniSelected].url;
    } else if (e.altKey) {
      const u2 = resolveInput(omniInput.value);
      if (u2) send({ cmd: "open-tab", url: u2 });
    } else if (e.ctrlKey) {
      url = suffixInput(omniInput.value, e.shiftKey ? ".org" : ".com") || resolveInput(omniInput.value);
    } else {
      url = resolveInput(omniInput.value);
    }
    if (url) navigateTo(url);
  } else if (e.key === "Escape") {
    hideSuggestions();
    omniInput.blur();
    renderToolbar();
  }
});
omniInput.addEventListener("paste", (e) => {
  // Chrome: Ctrl+Shift+V in the omnibox pastes and goes.
  if (!(e.ctrlKey && e.shiftKey)) return;
  const t = e.clipboardData ? e.clipboardData.getData("text") : "";
  const url = resolveInput(t || "");
  if (!url) return;
  e.preventDefault();
  omniInput.value = t;
  hideSuggestions();
  navigateTo(url);
});
document.addEventListener("mousedown", (e) => {
  // Chrome: mouse X1/X2 (side buttons) navigate back/forward,
  // including over the browser chrome itself. Bubble phase so a
  // page/UI handler that already claimed the press wins.
  if (e.defaultPrevented) return;
  if (e.button === 3) { e.preventDefault(); send({ cmd: "back" }); }
  else if (e.button === 4) { e.preventDefault(); send({ cmd: "forward" }); }
});
omniBox.addEventListener("mousedown", (e) => {
  if (e.target === omniBox) {
    // Clicking the pill padding focuses the input like Chrome.
    omniInput.focus();
  }
});

/* ------------------------------------------------------------- toolbar wiring */
/* Chrome: right-click or long-press Back/Forward opens a flyout
   of this tab's history entries; choosing one jumps straight
   there. The suppression window stops the same gesture's click
   from also navigating one step. */
let navClickSuppressUntil = 0;
function suppressNavClick() { navClickSuppressUntil = Date.now() + 700; }
function showNavFlyout(anchor, dir) {
  const tab = activeTab();
  const hist = (tab && tab.history) || [];
  const idx = tab ? tab.hist_index : null;
  if (idx == null || !hist.length) return;
  const rows = [];
  if (dir < 0) { for (let i = idx - 1; i >= 0; i--) rows.push(i); }
  else { for (let i = idx + 1; i < hist.length; i++) rows.push(i); }
  if (!rows.length) return;
  const html = rows.slice(0, 12).map((i) => {
    const clean = hist[i].replace(/^view-source:/i, "");
    return `<div class="menu-item nav-hist-item" data-hist-index="${i}"><img class="fav" alt="" src="${esc(faviconUrl(clean))}"><span class="menu-label">${esc(displayUrl(clean))}</span></div>`;
  }).join("");
  openPopup(html, anchor, false);
}
function wireNavFlyout(id, dir) {
  const el = $(id);
  el.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    e.stopPropagation();
    suppressNavClick();
    showNavFlyout(el, dir);
  });
  let holdTimer = null;
  el.addEventListener("pointerdown", (e) => {
    if (e.button !== 0) return;
    holdTimer = setTimeout(() => { holdTimer = null; suppressNavClick(); showNavFlyout(el, dir); }, 550);
  });
  const cancelHold = () => { if (holdTimer) { clearTimeout(holdTimer); holdTimer = null; } };
  el.addEventListener("pointerup", cancelHold);
  el.addEventListener("pointerleave", cancelHold);
}
wireNavFlyout("#nav-back", -1);
wireNavFlyout("#nav-fwd", 1);
document.addEventListener("click", (e) => {
  const item = e.target.closest(".nav-hist-item");
  if (!item) return;
  closePopup();
  send({ cmd: "history-go-to", index: Number(item.dataset.histIndex) });
});
$("#nav-back").addEventListener("click", () => { if (Date.now() < navClickSuppressUntil) return; closePopup(); send({ cmd: "back" }); });
$("#nav-fwd").addEventListener("click", () => { if (Date.now() < navClickSuppressUntil) return; closePopup(); send({ cmd: "forward" }); });
/* Chrome: middle-click Back/Forward opens the adjacent history
   entry in a new tab instead of navigating this one. */
function navMiddleOpen(dir) {
  const tab = activeTab();
  if (!tab || !Array.isArray(tab.history) || tab.hist_index == null) return;
  const url = tab.history[tab.hist_index + dir];
  if (url) send({ cmd: "open-tab", url });
}
$("#nav-back").addEventListener("auxclick", (e) => { if (e.button === 1) navMiddleOpen(-1); });
$("#nav-fwd").addEventListener("auxclick", (e) => { if (e.button === 1) navMiddleOpen(1); });

/* Chrome: clicking the lock/verse icon opens site information. */
function showSiteInfo(anchor) {
  const tab = activeTab();
  if (!tab || tab.internal || !tab.url) return;
  const secure = tab.url.startsWith("https://");
  let host = tab.url;
  try { host = new URL(tab.url).host; } catch (e) {}
  const html = `
    <div class="menu-item siteinfo-head">${icon("lock", 18)}<span class="menu-label">${secure ? "Connection is secure" : "Not secure"}</span></div>
    <div class="siteinfo-body">${esc(host)}<br>${secure
      ? "Your information is private when sent to this site."
      : "Sensitive information you enter on this site could be seen by others."}</div>
    <div class="menu-separator"></div>
    ${menuItem("trash", "Clear browsing data\u2026", "siteinfo-clear")}
    ${menuItem("info", "View page source", "siteinfo-source", null, "Ctrl+U")}`;
  openPopup(html, anchor, false);
}
$("#omni-icon").addEventListener("click", () => showSiteInfo($("#omni-icon")));
$("#nav-reload").addEventListener("click", (e) => {
  const tab = activeTab();
  if (tab && tab.loading) { send({ cmd: "stop" }); return; }
  // Chrome: Shift/Ctrl/middle-click Reload = hard reload.
  if (e.shiftKey || e.ctrlKey || e.metaKey || e.button === 1) send({ cmd: "hard-reload" });
  else send({ cmd: "reload" });
});
/* Tab-strip scrolling (see ensureTabVisible). */
$("#tabs").addEventListener("scroll", () => { updateTabScrollButtons(); hideTabTooltip(); }, { passive: true });
$("#tab-scroll-left").addEventListener("click", () => $("#tabs").scrollBy({ left: -240, behavior: "smooth" }));
$("#tab-scroll-right").addEventListener("click", () => $("#tabs").scrollBy({ left: 240, behavior: "smooth" }));
$("#tabstrip").addEventListener("wheel", (e) => {
  const wrap = $("#tabs");
  if (wrap.scrollWidth <= wrap.clientWidth) return;
  if (e.target.closest && e.target.closest("#tabsearch-popup")) return;
  e.preventDefault();
  wrap.scrollLeft += Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
}, { passive: false });
$("#nav-home").addEventListener("click", () => send({ cmd: "home" }));
$("#newtab-btn").addEventListener("click", () => send({ cmd: "new-tab" }));
$("#star-btn").addEventListener("click", () => {
  const tab = activeTab();
  if (tab && tab.url && !tab.internal) {
    send({ cmd: "bookmark-toggle", url: tab.url, title: tab.title || "" });
  }
});
$("#ext-btn").addEventListener("click", (e) => showPuzzleMenu(e.currentTarget));
$("#profile-btn").addEventListener("click", (e) => showProfileMenu(e.currentTarget));
$("#menu-btn").addEventListener("click", (e) => showMainMenu(e.currentTarget));
$("#download-btn").addEventListener("click", (e) => showDownloadsMenu(e.currentTarget));
$("#bb-overflow").addEventListener("click", (e) => {
  const wrap = document.createElement("div");
  // Reuse folder-menu machinery with a synthetic root node.
  showFolderMenu([{ type: "folder", name: "More bookmarks", children: bbOverflowNodes }], e.currentTarget);
});
$("#bb-all").addEventListener("click", () => send({ cmd: "open-internal", page: "bookmarks" }));

$("#win-min").addEventListener("click", () => send({ cmd: "minimize" }));
$("#win-max").addEventListener("click", () => send({ cmd: "toggle-maximize" }));
$("#win-close").addEventListener("click", () => send({ cmd: "close-window" }));

/* find bar */
function showFindBar(focus) {
  hideTabTooltip();
  hideSuggestions();
  const bar = $("#find-bar");
  bar.hidden = false;
  const focusInput = () => {
    if (bar.hidden) return;
    const input = $("#find-input");
    input.focus();
    input.select();
  };
  // Focus can only land once visibility gating is cleared; pass it as
  // the reveal callback (runs immediately if the bar already fits).
  gateUntilExpanded(bar, focus ? focusInput : null);
  syncPopupExpanded();
}
function hideFindBar() {
  const bar = $("#find-bar");
  bar.hidden = true;
  ungateReveal(bar);
  syncPopupExpanded();
  send({ cmd: "find-close" });
}
function doFind(dir) {
  send({ cmd: "find", query: $("#find-input").value, dir: dir || 0 });
}
$("#find-input").addEventListener("input", () => doFind(0));
$("#find-input").addEventListener("keydown", (e) => {
  if (e.key === "Enter") doFind(e.shiftKey ? -1 : 1);
  if (e.key === "Escape") hideFindBar();
});
$("#find-next").addEventListener("click", () => doFind(1));
$("#find-prev").addEventListener("click", () => doFind(-1));
$("#find-close").addEventListener("click", hideFindBar);

/* ------------------------------------------------------------- tab search */
let tsOpen = false;
let tsSelected = 0;
function tsHost(u) {
  try { return new URL(u).hostname; } catch (e) { return ""; }
}
function tsFiltered() {
  const q = ($("#tabsearch-input").value || "").toLowerCase();
  return (S.tabs || []).filter(
    (t) => !q || (t.title || "").toLowerCase().includes(q) || (t.url || "").toLowerCase().includes(q)
  );
}
function tsClosedFiltered() {
  const q = (($("#tabsearch-input") || {}).value || "").toLowerCase();
  const out = [];
  closedEntriesList().forEach((e, idx) => {
    if (!q || (e.tabs || []).some((t) => {
      const label = closedEntryTabLabel(t).toLowerCase();
      return label.includes(q) || (t.url || "").toLowerCase().includes(q);
    })) {
      out.push({ e, idx });
    }
  });
  return out;
}
function tsClosedShown() {
  return tsClosedFiltered().slice(0, 8);
}
let lastTabSearchSig = "";
function updateTabSearchSelection() {
  const list = $("#tabsearch-list");
  if (!list) return;
  const rows = list.querySelectorAll(".ts-item");
  rows.forEach((row, i) => {
    const selected = i === tsSelected;
    if (row.classList.contains("selected") !== selected) row.classList.toggle("selected", selected);
  });
  const sel = list.querySelector(".ts-item.selected");
  if (sel) sel.scrollIntoView({ block: "nearest" });
}
function renderTabSearch() {
  const list = $("#tabsearch-list");
  if (!list) return;
  const items = tsFiltered();
  const closedAll = tsClosedFiltered();
  const closedShown = closedAll.slice(0, 8);
  const total = items.length + closedShown.length;
  if (tsSelected >= total) tsSelected = Math.max(0, total - 1);
  // State pushes (loading/title/audio changes) call renderAll often;
  // rebuilding the list each time re-decoded favicons and could land
  // under the cursor / reset the hover highlight. Only rebuild when
  // the displayed rows actually change; selection moves patch classes.
  const closedSig = closedEntriesSig();
  const sig = JSON.stringify([
    $("#tabsearch-input").value || "",
    items.map((t) => [t.id, t.title, t.url, t.internal || "", t.pinned, t.id === S.activeTabId]),
    closedShown.map(({ e, idx }) => [idx, closedSig, e.count, e.tabs]),
  ]);
  if (sig === lastTabSearchSig && list.children.length) {
    updateTabSearchSelection();
    return;
  }
  lastTabSearchSig = sig;
  list.innerHTML = "";
  if (!total) {
    const d = document.createElement("div");
    d.className = "ts-empty";
    d.textContent = "No tabs match";
    list.appendChild(d);
    return;
  }
  items.forEach((t, i) => {
    const row = document.createElement("div");
    row.className = "ts-item" + (i === tsSelected ? " selected" : "") + (t.id === S.activeTabId ? " active" : "");
    row.setAttribute("role", "option");
    row.innerHTML =
      (t.pinned
        ? `<svg class="ts-pin" viewBox="0 0 24 24"><path d="${PATHS.pin}"/></svg>`
        : t.internal
          ? `<span class="ts-fav">${internalIcon(t.internal)}</span>`
          : `<img src="${esc(faviconUrl(t.url || ""))}" alt="" onerror="this.classList.add('fav-broken')">`) +
      `<span class="ts-title">${esc(t.title || t.url || "New tab")}</span>` +
      `<span class="ts-url">${esc(tsHost(t.url || ""))}</span>`;
    const x = document.createElement("button");
    x.className = "ts-x icon-btn small";
    x.title = "Close tab";
    x.setAttribute("aria-label", "Close tab");
    x.innerHTML = icon("close", 14);
    x.addEventListener("click", (e) => {
      e.stopPropagation();
      send({ cmd: "close-tab", id: t.id });
    });
    row.appendChild(x);
    row.addEventListener("click", () => {
      send({ cmd: "activate-tab", id: t.id });
      closeTabSearch();
    });
    row.addEventListener("mouseenter", () => {
      if (tsSelected !== i) { tsSelected = i; updateTabSearchSelection(); }
    });
    list.appendChild(row);
  });
  // Chrome parity: Recently closed entries below the open tabs.
  // Grouped entries restore together (a closed tab or whole session)
  // and keyboard selection includes them.
  if (closedShown.length) {
    const hd = document.createElement("div");
    hd.className = "ts-section";
    hd.textContent = "Recently closed";
    list.appendChild(hd);
    closedShown.forEach(({ e, idx }, j) => {
      const sel = items.length + j;
      const single = (e.count || (e.tabs || []).length || 0) <= 1;
      const t = (e.tabs || [])[0] || {};
      const row = document.createElement("div");
      row.className = "ts-item ts-closed" + (sel === tsSelected ? " selected" : "");
      row.setAttribute("role", "option");
      row.innerHTML =
        closedEntryFavHtml(e) +
        `<span class="ts-title">${esc(closedEntryLabel(e))}</span>` +
        `<span class="ts-url">${esc(single && !t.internal ? tsHost(t.url || "") : "")}</span>`;
      row.addEventListener("click", () => {
        send({ cmd: "reopen-closed-index", index: idx });
        closeTabSearch();
      });
      row.addEventListener("mouseenter", () => {
        if (tsSelected !== sel) { tsSelected = sel; updateTabSearchSelection(); }
      });
      list.appendChild(row);
    });
  }
  const sel = list.querySelector(".ts-item.selected");
  if (sel) sel.scrollIntoView({ block: "nearest" });
}
function tsOutside(e) {
  if (e.target.closest && e.target.closest("#tabsearch-btn")) return;
  if (!$("#tabsearch-popup").contains(e.target)) closeTabSearch();
}
function openTabSearch() {
  if (!S || !(S.tabs || []).length) return;
  hideTabTooltip();
  closePopup();
  hideSuggestions();
  const p = $("#tabsearch-popup");
  const chromeH = 92 + (S.bookmarkBarVisible ? 30 : 0);
  p.style.top = chromeH + 4 + "px";
  p.style.left = "8px";
  p.hidden = false;
  tsOpen = true;
  tsSelected = Math.max(0, (S.tabs || []).findIndex((t) => t.id === S.activeTabId));
  $("#tabsearch-input").value = "";
  renderTabSearch();
  // Focus after reveal: an input inside visibility:hidden cannot be focused.
  gateUntilExpanded(p, () => {
    if (!tsOpen || p.hidden) return;
    const input = $("#tabsearch-input");
    input.focus();
    input.select();
  });
  syncPopupExpanded();
  // Guard the deferred attach: closing the popup before this timer runs
  // must not leave tsOutside registered on document after it closed.
  setTimeout(() => {
    if (tsOpen) document.addEventListener("mousedown", tsOutside, true);
  }, 0);
}
function closeTabSearch() {
  if (!tsOpen) return;
  tsOpen = false;
  const p = $("#tabsearch-popup");
  p.hidden = true;
  ungateReveal(p);
  document.removeEventListener("mousedown", tsOutside, true);
  syncPopupExpanded();
}
$("#tabsearch-btn").addEventListener("click", () => {
  if (tsOpen) closeTabSearch();
  else openTabSearch();
});
$("#tabsearch-input").addEventListener("input", () => {
  tsSelected = 0;
  renderTabSearch();
  syncPopupExpanded();
});
$("#tabsearch-input").addEventListener("keydown", (e) => {
  const openItems = tsFiltered();
  const closedShown = tsClosedShown();
  const total = openItems.length + closedShown.length;
  if (e.key === "ArrowDown") {
    e.preventDefault();
    tsSelected = Math.min(Math.max(0, total - 1), tsSelected + 1);
    updateTabSearchSelection();
  } else if (e.key === "ArrowUp") {
    e.preventDefault();
    tsSelected = Math.max(0, tsSelected - 1);
    updateTabSearchSelection();
  } else if (e.key === "Enter") {
    if (tsSelected < openItems.length) {
      const t = openItems[tsSelected];
      if (t) {
        send({ cmd: "activate-tab", id: t.id });
        closeTabSearch();
      }
    } else {
      const c = closedShown[tsSelected - openItems.length];
      if (c) {
        send({ cmd: "reopen-closed-index", index: c.idx });
        closeTabSearch();
      }
    }
  } else if (e.key === "Escape") {
    closeTabSearch();
  }
});

/* ------------------------------------------------------------- window drag / resize */
$("#tabstrip").addEventListener("mousedown", (e) => {
  const isSpacer = e.target.id === "tabstrip-spacer" || e.target.id === "tabstrip";
  if (isSpacer && e.button === 0 && e.detail === 1) {
    e.preventDefault();
    e.stopPropagation();
    send({ cmd: "drag" });
  }
});
$("#tabstrip").addEventListener("dblclick", (e) => {
  // Chrome: double-clicking the empty tab strip opens a new tab.
  if (e.target.id === "tabstrip-spacer" || e.target.id === "tabstrip") {
    e.preventDefault();
    send({ cmd: "new-tab" });
  }
});
$("#bookmark-bar").addEventListener("mousedown", (e) => {
  if ((e.target.id === "bb-spacer" || e.target.id === "bookmark-bar") && e.button === 0) {
    e.preventDefault();
    e.stopPropagation();
    send({ cmd: "drag" });
  }
});

let lastMouseSend = 0;
let lastMouseWasEdge = false;
document.addEventListener("mousemove", (e) => {
  const nearEdge = e.clientX < 6 || e.clientY < 6 || e.clientX > window.innerWidth - 6;
  // Only the resize-border edges need host hit-testing. Sending an IPC
  // every 50ms for every interior mouse move was pure UI-thread churn.
  if (!nearEdge && !lastMouseWasEdge) return;
  const now = performance.now();
  if (nearEdge && now - lastMouseSend < 50) return;
  lastMouseSend = now;
  lastMouseWasEdge = nearEdge;
  send({ cmd: "hit-test", kind: "move", x: e.clientX, y: e.clientY });
});
document.addEventListener("mousedown", (e) => {
  if (e.button !== 0) return;
  if (e.target.closest("button, input, .tab, #menu-popup, #omnibox, select, .switch, a")) return;
  const x = e.clientX, y = e.clientY;
  const nearEdge = x < 6 || y < 6 || x > window.innerWidth - 6;
  if (nearEdge) {
    e.preventDefault();
    e.stopPropagation();
    send({ cmd: "hit-test", kind: "down", x, y });
  }
}, true);

document.addEventListener("contextmenu", (e) => {
  const tabEl = e.target.closest(".tab");
  const bmEl = e.target.closest(".bb-item");
  const active = activeTab();
  const onWebPage = active && !active.internal;
  if (tabEl) {
    e.preventDefault();
    const id = Number(tabEl.dataset.tabId);
    if (onWebPage) send({ cmd: "context-menu-request", kind: "tab", id, x: e.clientX, y: e.clientY });
    else showTabContextMenu(id, e.clientX, e.clientY);
    return;
  }
  if (bmEl && bmEl._bmNode) {
    e.preventDefault();
    const node = bmEl._bmNode;
    if (onWebPage) send({ cmd: "context-menu-request", kind: "bookmark", guid: node.guid || node.id || "", url: node.url || "", local: Boolean(node.local), x: e.clientX, y: e.clientY });
    else showBookmarkContextMenu(node, e.clientX, e.clientY);
    return;
  }
  // Chrome: right-clicking the empty tab strip (or the + button)
  // shows "New tab" and "Reopen closed tab" (plus a separator when
  // a closed entry is available).
  if (!e.target.closest("#window-controls") && e.target.closest("#tabstrip-spacer, #newtab-btn")) {
    e.preventDefault();
    if (onWebPage) send({ cmd: "context-menu-request", kind: "tabstrip", x: e.clientX, y: e.clientY });
    else {
      const hasClosed = closedEntriesList().length > 0;
      let html = menuItem("plus", "New tab", "new-tab", null, "Ctrl+T");
      html += `<div class="menu-separator"></div>`;
      html += hasClosed
        ? menuItem("restoreIcon", "Reopen closed tab", "reopen-closed", null, "Ctrl+Shift+T")
        : `<div class="menu-item disabled">${icon("restoreIcon", 18)}<span class="menu-label">Reopen closed tab</span><span class="menu-shortcut">Ctrl+Shift+T</span></div>`;
      openContextPopup(html, e.clientX, e.clientY);
    }
    return;
  }
  // Internal pages render in this surface: images/selection inside
  // the internal page content get the same menu web pages get. Chrome
  // UI chrome (extension icons, profile avatar, favicons) must not be
  // treated as page images.
  const inInternalContent = Boolean(e.target.closest && e.target.closest("#internal-content"));
  const imgEl = inInternalContent && e.target.closest ? e.target.closest("img") : null;
  const imgSrc = imgEl && imgEl.src ? imgEl.src : "";
  const selText = inInternalContent && window.getSelection ? String(window.getSelection()) : "";
  if (!e.target.closest("input, textarea, select") && (imgSrc || selText.trim())) {
    e.preventDefault();
    let html = "";
    if (imgSrc) {
      html += menuItem("plus", "Open image in new tab", "ctx-open-tab-bg", imgSrc);
      html += `<div class="menu-separator"></div>`;
      html += menuItem("external", "Copy image address", "ctx-copy", imgSrc);
      html += menuItem("download", "Save image as\u2026", "ctx-save-image", imgSrc);
    }
    if (selText.trim()) {
      if (imgSrc) html += `<div class="menu-separator"></div>`;
      html += menuItem("external", "Copy selection", "ctx-copy", selText);
    }
    openContextPopup(html, e.clientX, e.clientY);
    return;
  }
  if (e.target.closest("input, textarea, select")) return; // keep native editing menu
  e.preventDefault(); // Chrome UI has no default menu; don't let WebView2's show
}, true);

function openContextPopup(html, x, y) {
  hideTabTooltip();
  if (tsOpen) closeTabSearch();
  hideSuggestions();
  const p = $("#menu-popup");
  // Silently clear any previous popup WITHOUT notifying the host
  // (a popup-closed -> collapse -> popup-open cycle flickered).
  if (popupAnchorCleanup) { popupAnchorCleanup(); popupAnchorCleanup = null; }
  // Invalidate any pending deferred listener attach from an earlier
  // context popup (same leak class closePopup guards against).
  const gen = ++popupGen;
  p.hidden = true;
  p.innerHTML = "";
  p.innerHTML = html;
  p.hidden = false;
  const applyPos = () => {
    const pw = p.offsetWidth || 260;
    const ph = p.offsetHeight || 200;
    p.style.left = Math.max(4, Math.min(x, window.innerWidth - pw - 4)) + "px";
    p.style.top = Math.max(4, Math.min(y, window.innerHeight - ph - 4)) + "px";
  };
  applyPos();
  // Stay hidden until the host confirms the full-window expand
  // (onPopupExpanded re-applies position at final coordinates).
  armPopupReveal(p, applyPos);
  syncPopupExpanded();
  const onDown = (ev) => {
    if (!p.contains(ev.target)) closePopup();
  };
  const onKey = (ev) => { if (ev.key === "Escape") closePopup(); };
  setTimeout(() => {
    if (gen !== popupGen) return;
    document.addEventListener("mousedown", onDown, true);
    document.addEventListener("keydown", onKey, true);
  }, 0);
  popupAnchorCleanup = () => {
    document.removeEventListener("mousedown", onDown, true);
    document.removeEventListener("keydown", onKey, true);
  };
  return p;
}

function ctxDisabledItem(iconName, label) {
  return `<div class="menu-item disabled">${iconName ? icon(iconName, 18) : ""}<span class="menu-label">${esc(label)}</span></div>`;
}

function showTabContextMenu(id, x, y) {
  if (!id) return;
  const many = (S.tabs || []).length > 1;
  const tab = (S.tabs || []).find((t) => t.id === id);
  const rightIdx = (S.tabs || []).findIndex((t) => t.id === id);
  const hasRight = rightIdx >= 0 && (S.tabs || []).slice(rightIdx + 1).some((t) => !t.pinned);
  // Chrome's tab menu order (no "New tab" item there — that's on
  // the empty strip / + button).
  const html = `
    ${menuItem("close", "Close tab", "ctx-close-tab", id, "Ctrl+W")}
    ${many ? menuItem("close", "Close other tabs", "ctx-close-others", id) : ctxDisabledItem("close", "Close other tabs")}
    ${hasRight ? menuItem("close", "Close tabs to the right", "ctx-close-right", id) : ctxDisabledItem("close", "Close tabs to the right")}
    <div class="menu-separator"></div>
    ${menuItem("restoreIcon", "Duplicate tab", "ctx-duplicate-tab", id)}
    ${menuItem("pin", tab && tab.pinned ? "Unpin tab" : "Pin tab", "ctx-pin-tab", id)}
    <div class="menu-separator"></div>
    ${menuItem("reload", "Reload tab", "ctx-reload-tab", id)}`;
  openContextPopup(html, x, y);
}

function showBookmarkContextMenu(node, x, y) {
  const guid = node.guid || node.id || "";
  let html = "";
  if (node.type === "folder") {
    html += menuItem("folder", "Open all bookmarks", "ctx-bm-open-all", node);
    html += `<div class="menu-separator"></div>`;
  } else {
    html += menuItem("plus", "Open in new tab", "ctx-open-tab-bg", node.url);
    html += `<div class="menu-separator"></div>`;
    html += menuItem("external", "Copy link address", "ctx-copy", node.url);
    html += `<div class="menu-separator"></div>`;
  }
  html += menuItem("trash", "Delete bookmark", "ctx-bm-delete", { guid, url: node.url || "" });
  openContextPopup(html, x, y);
}

window.__rustChromeContextMenu = (x, y, href) => {
  const tab = activeTab();
  if (!tab) return;
  let html = "";
  if (href) {
    html += menuItem("plus", "Open link in new tab", "ctx-open-tab-bg", href);
    html += menuItem("incognito", "Open link in Incognito tab", "ctx-open-incognito", href);
    html += `<div class="menu-separator"></div>`;
    html += menuItem("external", "Copy link address", "ctx-copy", href);
    html += `<div class="menu-separator"></div>`;
  }
  html += tab.can_back ? menuItem("back", "Back", "ctx-back", null, "Alt+Left") : ctxDisabledItem("back", "Back");
  html += tab.can_forward ? menuItem("fwd", "Forward", "ctx-forward", null, "Alt+Right") : ctxDisabledItem("fwd", "Forward");
  html += menuItem("reload", "Reload", "ctx-reload", null, "Ctrl+R");
  if (!href && tab.url) {
    html += `<div class="menu-separator"></div>`;
    html += menuItem("globe", "Copy page URL", "ctx-copy", tab.url);
  }
  openContextPopup(html, x, y);
};
/* File drops anywhere on the chrome UI must never navigate the
   UI document to a file:// URL (Chrome's tab strip opens dropped
   files in a new tab instead; here we at least keep the UI intact).
   Text drops (e.g. into the omnibox) are unaffected. */
window.addEventListener("dragover", (e) => {
  if (e.dataTransfer && e.dataTransfer.types.includes("Files")) e.preventDefault();
}, true);
window.addEventListener("drop", (e) => {
  if (e.dataTransfer && e.dataTransfer.types.includes("Files")) e.preventDefault();
}, true);
/* Chrome: dropping a link/URL on the tab strip opens it in a
   background tab (dropping onto an existing tab navigates that
   tab); on the bookmarks bar it bookmarks the URL; on the
   omnibox it fills the omnibox with the dropped text. */
function dropText(e) {
  if (!e.dataTransfer) return "";
  let raw = "";
  try { raw = e.dataTransfer.getData("text/uri-list") || e.dataTransfer.getData("text/plain"); } catch (err) {}
  const lines = (raw || "").split(/\r?\n/).map((s) => s.trim()).filter((s) => s && !s.startsWith("#"));
  return lines[0] || "";
}
function urlBookmarked(url) {
  const walk = (nodes) => (nodes || []).some((n) => n.url === url || walk(n.children));
  return walk(S && S.bookmarks);
}
window.addEventListener("dragover", (e) => {
  // A tab drag inside this window is handled by the tab-strip listeners;
  // a tab dragged in from ANOTHER RustChrome window has no tabDrag here
  // and must still act as a normal URL drop (open in tab / omnibox).
  if (tabDrag && isTabDragEvent(e)) return;
  const t = e.dataTransfer && e.dataTransfer.types;
  if (t && (t.includes("text/uri-list") || t.includes("text/plain"))) e.preventDefault();
}, true);
window.addEventListener("drop", (e) => {
  if (tabDrag && isTabDragEvent(e)) return; // tab reorder, not a URL drop
  const raw = dropText(e);
  const el = e.target && e.target.closest ? e.target : null;
  if (!el) return;
  const editable = el.closest("input, textarea, [contenteditable='true'], [contenteditable='']");
  // Never let an unhandled URL/text drop navigate the UI WebView
  // document away from the chrome (internal pages, popups, NTP).
  // Editable fields keep native text-drop insertion.
  if (!editable && !el.closest("#omnibox-wrap")) e.preventDefault();
  if (!raw) return;
  if (el.closest("#omnibox-wrap")) {
    // Dragging the omnibox's own selection within itself: let the
    // native text-move happen instead of replacing the value.
    if (e.target === omniInput && omniInput.selectionStart < omniInput.selectionEnd &&
        omniInput.value.slice(omniInput.selectionStart, omniInput.selectionEnd) === raw) return;
    e.preventDefault();
    omniInput.value = raw;
    omniInput.focus();
    omniInput.select();
    // Update omniDirty / suggestions / live-suggest timer as if typed
    // (a focused omnibox gets no focus event from this drop).
    omniInput.dispatchEvent(new Event("input", { bubbles: true }));
    return;
  }
  if (editable) return;
  const url = resolveInput(raw);
  if (!url) return;
  const tabEl = el.closest(".tab");
  if (tabEl && tabEl.dataset.tabId) {
    e.preventDefault();
    send({ cmd: "activate-tab", id: Number(tabEl.dataset.tabId) });
    send({ cmd: "navigate", url });
    return;
  }
  if (el.closest("#bookmark-bar")) {
    e.preventDefault();
    if (!urlBookmarked(url)) send({ cmd: "bookmark-toggle", url, title: url });
    return;
  }
  if (el.closest("#tabstrip")) {
    e.preventDefault();
    send({ cmd: "open-tab-bg", url });
  }
}, true);

/* ------------------------------------------------------------- keyboard */
function cycleTab(delta) {
  if (!S || !S.tabs.length) return;
  const idx = S.tabs.findIndex((t) => t.id === S.activeTabId);
  const next = S.tabs[(idx + delta + S.tabs.length) % S.tabs.length];
  if (next) send({ cmd: "activate-tab", id: next.id });
}
document.addEventListener("keydown", (e) => {
  const mod = e.ctrlKey || e.metaKey;
  const key = e.key.toLowerCase();
  if (mod && e.shiftKey && key === "t") { e.preventDefault(); send({ cmd: "reopen-closed" }); }
  else if (mod && e.shiftKey && key === "n") { e.preventDefault(); send({ cmd: "new-incognito" }); }
  else if (mod && e.shiftKey && key === "o") { e.preventDefault(); send({ cmd: "open-internal", page: "bookmarks" }); }
  else if (mod && key === "t") { e.preventDefault(); send({ cmd: "new-tab" }); }
  else if (mod && e.shiftKey && key === "w") { e.preventDefault(); send({ cmd: "close-window" }); }
  else if (mod && e.shiftKey && key === "q") { e.preventDefault(); send({ cmd: "close-window" }); }
  else if (mod && key === "w") { e.preventDefault(); const t = activeTab(); if (t) send({ cmd: "close-tab", id: t.id }); }
  else if (mod && e.key === "Tab") {
    e.preventDefault();
    if (!S) return;
    const idx = S.tabs.findIndex((t) => t.id === S.activeTabId);
    const next = e.shiftKey
      ? S.tabs[(idx - 1 + S.tabs.length) % S.tabs.length]
      : S.tabs[(idx + 1) % S.tabs.length];
    if (next) send({ cmd: "activate-tab", id: next.id });
  } else if (mod && e.key === "PageDown") { e.preventDefault(); cycleTab(1); }
  else if (mod && e.key === "PageUp") { e.preventDefault(); cycleTab(-1); }
  else if (mod && /^[1-9]$/.test(key)) {
    e.preventDefault();
    const t = (S && S.tabs[Number(key) - 1]) || (key === "9" && S && S.tabs[S.tabs.length - 1]);
    if (t) send({ cmd: "activate-tab", id: t.id });
  }
  else if (mod && e.shiftKey && key === "a") { e.preventDefault(); openTabSearch(); }
  else if (mod && e.shiftKey && key === "delete") { e.preventDefault(); send({ cmd: "open-internal", page: "settings" }); }
  else if (mod && key === "l") { e.preventDefault(); omniInput.focus(); omniInput.select(); }
  else if (mod && key === "k") { e.preventDefault(); omniInput.focus(); omniInput.select(); }
  else if (mod && key === "f") { e.preventDefault(); showFindBar(true); }
  else if (mod && key === "d") {
    e.preventDefault();
    const tab = activeTab();
    if (tab && tab.url && !tab.internal) send({ cmd: "bookmark-toggle", url: tab.url, title: tab.title || "" });
  }
  else if (mod && key === "h") { e.preventDefault(); send({ cmd: "open-internal", page: "history" }); }
  else if (mod && !e.shiftKey && key === "j") { e.preventDefault(); send({ cmd: "open-internal", page: "downloads" }); }
  else if (mod && e.shiftKey && key === "r") { e.preventDefault(); send({ cmd: "hard-reload" }); }
  else if (mod && !e.shiftKey && key === "r") { e.preventDefault(); send({ cmd: "reload" }); }
  else if (mod && e.shiftKey && (key === "i" || key === "j" || key === "c")) { e.preventDefault(); send({ cmd: "devtools" }); }
  else if (mod && e.shiftKey && key === "b") { e.preventDefault(); send({ cmd: "toggle-bookmark-bar" }); }
  else if (mod && e.shiftKey && key === "o") { e.preventDefault(); send({ cmd: "open-internal", page: "bookmarks" }); }
  else if (mod && key === "u") { e.preventDefault(); send({ cmd: "view-source" }); }
  else if (mod && key === "e") { e.preventDefault(); omniInput.focus(); omniInput.select(); }
  else if (mod && key === "s") { e.preventDefault(); send({ cmd: "save-page" }); }
  else if (mod && key === "p") { e.preventDefault(); send({ cmd: "print" }); }
  else if (mod && key === "g") { e.preventDefault(); showFindBar(true); doFind(e.shiftKey ? -1 : 1); }
  else if (mod && key === "m") { e.preventDefault(); const t = activeTab(); if (t) send({ cmd: "mute-tab", id: t.id }); }
  else if (mod && (key === "=" || key === "+")) { e.preventDefault(); send({ cmd: "zoom", delta: 0.1 }); }
  else if (mod && key === "-") { e.preventDefault(); send({ cmd: "zoom", delta: -0.1 }); }
  else if (mod && key === "0") { e.preventDefault(); send({ cmd: "zoom", reset: true }); }
  else if (e.altKey && e.key === "ArrowLeft") { e.preventDefault(); send({ cmd: "back" }); }
  else if (e.altKey && e.key === "ArrowRight") { e.preventDefault(); send({ cmd: "forward" }); }
  else if (e.key === "F6") { e.preventDefault(); omniInput.focus(); omniInput.select(); }
  else if (e.altKey && key === "d") { e.preventDefault(); omniInput.focus(); omniInput.select(); }
  else if (e.altKey && key === "f") { e.preventDefault(); showMainMenu($("#menu-btn")); }
  else if (e.altKey && e.key === "Home") { e.preventDefault(); send({ cmd: "home" }); }
  else if (e.key === "F12") { e.preventDefault(); send({ cmd: "devtools" }); }
  else if (e.key === "F11") { e.preventDefault(); send({ cmd: "toggle-fullscreen" }); }
  else if (e.key === "F5") { e.preventDefault(); send({ cmd: e.shiftKey ? "hard-reload" : "reload" }); }
});

let lastUiResizeW = window.innerWidth;
let resizeMeasureQueued = false;
let popupResizeRaf = 0;
window.addEventListener("resize", () => {
  // Do NOT close the popup here: opening one makes the host expand
  // this webview from strip to full-window, which fires a resize
  // in this document — closing on resize instantly killed every
  // menu (open -> expand -> resize -> close). Reposition the open
  // popup against its anchor instead (real window resizes keep it
  // attached; positions are clamped to the viewport).
  if ((popupPosFn && !$("#menu-popup").hidden) || revealPendingEls.size) {
    if (!popupResizeRaf) {
      popupResizeRaf = requestAnimationFrame(() => {
        popupResizeRaf = 0;
        const p = $("#menu-popup");
        if (!p.hidden && popupPosFn) popupPosFn();
        retryRevealPending();
      });
    }
  }
  // Keep a bounded popup's slice in sync when the window itself is
  // resized while it is open (tab search list does not use vh, but
  // this also re-clamps the host rect after DPI/height changes).
  syncPopupExpanded();
  // Popup expand/collapse changes only the UI surface HEIGHT. Width-
  // dependent layout (bookmark overflow, tab scroll arrows) does not
  // change, so don't re-measure the whole bookmark bar on every
  // menu open/close — only when the actual window width changes.
  const w = window.innerWidth;
  if (w !== lastUiResizeW) {
    lastUiResizeW = w;
    if (!resizeMeasureQueued) {
      resizeMeasureQueued = true;
      requestAnimationFrame(() => {
        resizeMeasureQueued = false;
        measureBookmarkBar();
        ensureTabVisible($("#tabs"), $("#tabs .tab.active"));
        updateTabScrollButtons();
      });
    }
  }
});

/* ------------------------------------------------------------- mock (standalone preview) */
function mockState() {
  return {
    sync_ok: true,
    maximized: false,
    bookmarkBarVisible: true,
    activeTabId: 2,
    tabs: [
      { id: 1, title: "YouTube", url: "https://www.youtube.com/", loading: false, can_back: true, can_forward: false, internal: null, zoom: 1 },
      { id: 2, title: "New Tab", url: "", loading: false, can_back: false, can_forward: false, internal: "newtab", zoom: 1 },
    ],
    profile: {
      name: "Your Chrome",
      account_email: "",
      avatar_url: "",
      theme_color: "#000000",
      dark_theme: true,
      bookmark_bar_shown: true,
      bookmark_bar_mode: "always",
      color_mode: "device",
      profile_dir: "C:\\Users\\you\\AppData\\Local\\Google\\Chrome\\User Data\\Default",
      profile_source: "Google Chrome profile (synced read-only)",
      search_url_template: "https://www.google.com/search?q={searchTerms}",
      hw_accel: true,
      background_mode: false,
      memory_saver: true,
      memory_saver_minutes: 30,
    },
    bookmarks: [
      {
        key: "bookmark_bar", label: "Bookmarks bar", children: [
          { type: "url", name: "YouTube", url: "https://www.youtube.com/" },
          { type: "url", name: "GitHub", url: "https://github.com/" },
          { type: "folder", name: "Development", children: [
            { type: "url", name: "Rust", url: "https://www.rust-lang.org/" },
            { type: "url", name: "MDN Web Docs", url: "https://developer.mozilla.org/" },
          ] },
          { type: "url", name: "Stack Overflow", url: "https://stackoverflow.com/" },
        ],
      },
      { key: "other", label: "Other bookmarks", children: [
        { type: "url", name: "Example", url: "https://example.com/" },
      ] },
      { key: "synced", label: "Mobile bookmarks", children: [] },
    ],
    bookmark_count: 6,
    extensions: [
      { id: "mock1", name: "AdGuard AdBlocker", description: "Blocks ads and pop-ups on every page.", version: "5.6.2.31", manifest_version: 3, enabled: true, pinned: true, icon_url: "", permissions: ["storage", "tabs"], location: 1 },
      { id: "mock2", name: "Dark Mode", description: "A global dark theme for the web.", version: "3.0", manifest_version: 3, enabled: true, pinned: false, icon_url: "", permissions: ["<all_urls>"], location: 1 },
    ],
    history: [
      { url: "https://www.youtube.com/", title: "YouTube", visit_count: 42, last_visit_unix: Math.floor(Date.now() / 1000) - 600 },
      { url: "https://github.com/", title: "GitHub", visit_count: 18, last_visit_unix: Math.floor(Date.now() / 1000) - 5400 },
    ],
    top_sites: [
      { url: "https://www.youtube.com/", title: "YouTube", host: "www.youtube.com" },
      { url: "https://github.com/", title: "GitHub", host: "github.com" },
      { url: "https://www.google.com/", title: "Google", host: "www.google.com" },
    ],
    downloads: [],
  };
}

let nextMockId = 3;
function mockApply(obj) {
  if (!S) S = mockState();
  const tab = activeTab();
  switch (obj.cmd) {
    case "new-tab": {
      const id = nextMockId++;
      S.tabs.push({ id, title: "New Tab", url: "", loading: false, can_back: false, can_forward: false, internal: "newtab", zoom: 1 });
      S.activeTabId = id;
      break;
    }
    case "activate-tab": S.activeTabId = obj.id; break;
    case "close-tab":
      S.tabs = S.tabs.filter((t) => t.id !== obj.id);
      if (!S.tabs.length) S.tabs.push({ id: nextMockId++, title: "New Tab", url: "", loading: false, can_back: false, can_forward: false, internal: "newtab", zoom: 1 });
      if (!S.tabs.some((t) => t.id === S.activeTabId)) S.activeTabId = S.tabs[S.tabs.length - 1].id;
      break;
    case "navigate":
      if (tab) { tab.url = obj.url; tab.internal = null; tab.title = obj.url; }
      break;
    case "open-internal":
      if (tab && tab.internal) { tab.internal = obj.page; tab.title = internalTitle(obj.page); }
      else {
        const id = nextMockId++;
        S.tabs.push({ id, title: internalTitle(obj.page), url: "", loading: false, can_back: false, can_forward: false, internal: obj.page, zoom: 1 });
        S.activeTabId = id;
      }
      break;
    case "toggle-maximize": S.maximized = !S.maximized; break;
    case "set-bookmark-bar": S.profile.bookmark_bar_shown = obj.shown; S.bookmarkBarVisible = obj.shown; break;
    case "set-bookmark-bar-mode": S.profile.bookmark_bar_mode = obj.mode; S.profile.bookmark_bar_shown = obj.mode === "always"; break;
    case "set-color-mode": S.profile.color_mode = obj.mode; break;
    default: break;
  }
  renderAll();
}

/* Native -> UI focus helpers (used when a shortcut fires in a page). */
window.__chromeUi = {
  // Host forwards page link-hover targets here (Chrome status bar).
  setStatusText(t) {
    setStatus(t || "");
  },
  // Host fetched live search suggestions for the omnibox.
  onLiveSuggestions(id, items) {
    if (id !== pendingSuggestId) return;
    if (omniInput.value !== pendingSuggestQ) return;
    liveSuggestions = Array.isArray(items) ? items : [];
    liveForQuery = omniInput.value;
    if (!omniDrop.hidden) renderSuggestions();
  },
  focusOmnibox() {
    omniInput.focus();
    omniInput.select();
  },
  showFind() {
    showFindBar(true);
  },
  openTabSearch() {
    openTabSearch();
  },
  openMainMenu() {
    showMainMenu($("#menu-btn"));
  },
  closeAllPopups() {
    // Only touch/close what is actually open. Unconditionally calling
    // hideFindBar() sent a find-close IPC and hideSuggestions() cleared
    // status on every tab click, adding needless churn to tab switches.
    hideTabTooltip();
    if (!$("#menu-popup").hidden) closePopup();
    if (!omniDrop.hidden) hideSuggestions();
    if (!$("#find-bar").hidden) hideFindBar();
    if (tsOpen) closeTabSearch();
  },
  // Host calls on window reactivation (Alt-Tab back): recompute the
  // expanded-UI state from the live DOM so any open/close issued
  // while deactivated is reconciled with the host surface state.
  resyncPopups() {
    syncPopupExpanded();
  },
  onPopupExpanded() {
    const p = $("#menu-popup");
    if (!p.hidden && popupPosFn) popupPosFn();
    retryRevealPending();
    // If this eval arrived before the webview processed the resize, the
    // resize event handler will retry; the rAF covers ordering where the
    // resize happened but its event was coalesced.
    requestAnimationFrame(() => {
      if (!p.hidden && popupPosFn) popupPosFn();
      retryRevealPending();
    });
  },
  // Host collapsed the surface without a UI popup-closed round-trip
  // (fullscreen toggle, tab-switch dismissal): reset the mirror and
  // close any popup so the next open always sends a fresh popup-open.
  onPopupCollapsed() {
    popupSentH = 0;
    popupExpandedDesired = false;
    hideTabTooltip();
    if (!$("#menu-popup").hidden) closePopup();
    if (!omniDrop.hidden) hideSuggestions();
    if (!$("#find-bar").hidden) hideFindBar();
    if (tsOpen) closeTabSearch();
  },
};

/* ------------------------------------------------------------- boot */
send({ cmd: "ready" });
// Mock fallback is only for standalone preview of the UI files. In
// the real app the first native push can legitimately take a few
// seconds on a cold WebView2 first run (page load + sync thread),
// so give it a generous window before showing demo data.
setTimeout(() => {
  if (!nativeReceived && !S) {
    S = mockState();
    renderAll();
  }
}, 5000);
