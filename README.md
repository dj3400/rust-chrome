# Google Chrome Rust

**Google Chrome Rust** is a Rust rewrite of **Google Chrome** — from its Start Menu entry
(`Google Chrome.lnk`) outward: the launcher, a Chrome-identical browser
UI, and live sync of your real Chrome profile. It started with the
Start Menu entry:

```
C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Google Chrome.lnk
```

That file is a Windows Shell Link (`.lnk`). Its shell-visible fields are:

| Field            | Original value                                             |
|------------------|------------------------------------------------------------|
| TargetPath       | `C:\Program Files\Google\Chrome\Application\chrome.exe`    |
| Arguments        | `--source-shortcut-location=start-menu`                    |
| WorkingDirectory | `C:\Program Files\Google\Chrome\Application`               |
| IconLocation     | `C:\Program Files\Google\Chrome\Application\chrome.exe,0`  |
| Description      | `Access the Internet`                                      |
| WindowStyle      | `1` (normal)                                               |

## What the Rust version does

This project replaces that entry point with a small native Rust binary
(no external crates):

```
Start Menu "Google Chrome"
        │  .lnk target is now this binary (after --install)
        ▼
google-chrome.exe  (Rust launcher, this project)
        │  resolves the real chrome.exe, forwards all arguments verbatim
        ▼
C:\Program Files\Google\Chrome\Application\chrome.exe  (real Chrome)
```

- **Launch (default):** find the real `chrome.exe` and forward every
  argument to it — URLs, `--new-window`, and the shortcut's own
  `--source-shortcut-location=start-menu`. Because the binary is a GUI
  subsystem executable, clicking the Start Menu entry shows no console
  window; CLI modes still get a console when run from a terminal.
- **`--install`:** rewrite the `.lnk` so its target is this Rust binary,
  preserving the original description, arguments, working directory and
  Chrome icon. The shortcut is written through the shell's own
  `IShellLinkW`/`IPersistFile` COM interfaces (declared by hand over FFI,
  no `windows` crate), so the result carries a real `LinkTargetIDList`
  and behaves exactly like an Explorer-created shortcut. Writing a
  LinkInfo-only `.lnk` by hand is *not* sufficient — the shell cannot
  resolve/launch such a file (`WScript.Shell` reports an empty
  `TargetPath`, `ShellExecute` fails); `src/lnk.rs` keeps a pure-Rust
  writer as a documented fallback/reference plus the reader used by
  `--verify`.
- **`--restore`:** rewrite the `.lnk` back to pointing directly at
  `chrome.exe`, equivalent in every field the shell surfaces to the
  original shortcut.
- **`--verify`:** print a `.lnk`'s fields as the shell sees them and say
  whether it points at the real Chrome or at this launcher.

### Scope

This rewrites Google Chrome in Rust — the Start Menu entry point, the
launcher, and the entire browser UI (tabs, omnibox, bookmark bar,
menus, internal pages, downloads, find/print/zoom, profile sync,
extension runtime). Page rendering uses WebView2 (the Chromium engine)
via wry rather than a from-scratch engine, and the real `chrome.exe`
remains available one flag away (`--real-chrome`) — but everything else
about using the browser is this Rust binary, launched from the same
Start Menu entry as before.

## Phase 2: Chrome-identical Rust browser UI with profile sync

Launching the binary (no CLI mode flags) now opens a frameless Rust
browser window (`src/browser.rs`, tao + wry/WebView2) whose UI is a
Chrome-identical recreation in `ui/` (tab strip, omnibox with
suggestions, bookmark bar with overflow menu, profile/puzzle/downloads
popups, find bar, and internal pages: New Tab, History, Bookmarks,
Extensions, Downloads, Settings). Page rendering is WebView2 (Chromium),
one webview per tab below the UI surface. The Phase 1 launcher behaviour
is still available with `--real-chrome` (or `CHROME_RUST_UI=0`); if the
Rust UI fails to start, launch falls back to real Chrome automatically.

### Profile sync (`src/profile_sync.rs`)

The window syncs the user's real Chrome profile
(`%LOCALAPPDATA%\Google\Chrome\User Data\Default`) **read-only**,
re-reading it on a background thread whenever its files change:

- **Bookmarks** — from `AccountBookmarks` (falling back to `Bookmarks`);
  bookmark bar, folders/overflow, New Tab shortcuts.
- **Profile** — avatar image, name/theme colour from `Preferences`
  (the UI is themed from your Chrome theme colour).
- **History** — queried from a copied snapshot of the profile `History`
  database (WAL included), so Chrome can keep running.
- **Extensions (“plugins”)** — all 11 installed extensions with resolved
  names (manifest + i18n), icons, enabled state, and the pinned-in-toolbar
  list from `Preferences`.

Chrome owns those files and guards them (locks, bookmark checksum), so
changes made in the Rust UI (bookmark this page, delete/hide bookmark,
extension enable/pin/remove, theme/search/bookmark-bar overrides,
clear-history) are stored in an overlay at
`%LOCALAPPDATA%\RustChrome\state.json` and merged over the imported
snapshot — nothing is ever written back into Chrome's profile. The Rust
browser's own WebView2 profile (cookies/cache for visited pages) lives
at `%LOCALAPPDATA%\RustChrome\webview2`.

Chrome-identical tab/link behaviour includes middle-click tab close,
drag-to-reorder tabs, Ctrl+Shift+T reopen-closed-tab, and Ctrl/Cmd+click
or middle-click on links/bookmarks opening background tabs. WebView2
cannot host extension *action popups* (`chrome-extension://` navigation
is rewritten to an error page), so a pinned extension's toolbar button
opens its popup-style menu here (enable/pin/homepage/options) instead.

Two behaviours are Chrome-identical on the Rust side: **session restore**
(open tabs are persisted to the overlay and reopened, with the previously
active tab active, on the next launch; explicit launch URLs open on top),
and **history recording** (pages visited in the Rust browser are recorded
in the overlay and merged into the History page/omnibox suggestions over
the imported Chrome history). Toggling an extension's enabled state in
the UI re-stages extensions immediately, so newly opened tabs pick up the
change without a restart. Inherently not mergeable with real Chrome:
cookies, saved passwords/autofill, and Google-account sync — Chrome keeps
those in its own encrypted profile store (DPAPI/AppLocker-bound), which
WebView2 cannot read; the Rust browser keeps its own WebView2 profile
instead, and changes made here are not written back into Chrome's files.

**Extension runtime execution** (loading the extensions inside WebView2
via `AddBrowserExtension`) works by default: enabled MV3 extensions are
staged under `%LOCALAPPDATA%\RustChrome\extensions` and loaded into
every page webview (verified: the Dark Mode extension's content script
darkens pages). Two details were required on this machine's WebView2
runtime (158): page webviews use a separate WebView2 data folder
(`webview2-pages`) from the UI surface — a second environment created
with extensions enabled against the UI's folder never finishes
creation — and staged extensions are real **copies**, not junctions
into Chrome's locked profile (loads through junctions silently fail).
Copies are reused while their manifest is unchanged, so only the first
launch (or an extension update) pays the copy cost (~270 MB here).

**Site access.** Chrome remembers the *optional* host permissions the
user granted an extension (e.g. Teleparty was granted `*://*/*` so it can
script video pages) in the profile's `Secure Preferences`. WebView2
installs each staged extension from scratch and knows nothing about
those grants, so an extension like Teleparty loaded without site access
and silently did nothing — no chat, no playback sync. The staging step
therefore mirrors Chrome's granted host permissions into the staged
manifest as required `host_permissions` (and drops them from
`optional_host_permissions`, since a pattern may not be both), so
WebView2 grants them at install time. With that in place Teleparty
detects the browser, injects its content script into Netflix/YouTube
pages and completes the "Join the Party" flow.

`CHROME_RUST_CDP_PORT=<port>` exposes the page webviews through the
DevTools protocol (Chrome DevTools/`.json/list` on that port) — used to
verify extension behaviour (content scripts running, service-worker
errors). `CHROME_RUST_NO_EXTENSIONS=1` (or `CHROME_RUST_EXT_RUNTIME=0`) disables
runtime loading while keeping the synced UI management;
`CHROME_RUST_EXT_TEST_ID=<id>` loads only one extension,
`CHROME_RUST_EXT_PATH=<dir>` loads a specific folder.
`CHROME_RUST_LOG=<path>` enables a debug log.

CLI diagnostics: `--sync-report` (JSON: bookmarks/profile/extension
counts and details) and `--asset-report` (avatar/icon byte checks)
print what would be synced, without opening the window.

## Build

Requires a Rust toolchain (`rustc`/`cargo`) on Windows:

```powershell
cargo build --release
# copy the binary somewhere stable if you will --install from it:
copy target\release\google-chrome.exe .\google-chrome.exe
```

## Use

```powershell
# What would a launch run? (nothing is launched)
.\google-chrome.exe --dry-run --source-shortcut-location=start-menu https://example.org

# Resolve the real Chrome
.\google-chrome.exe --print-chrome-path

# Inspect the current Start Menu shortcut
.\google-chrome.exe --verify

# Easiest: RustChrome-Setup.exe (on the release page) — one self-elevating
# installer that puts google-chrome.exe in %LOCALAPPDATA%\RustChrome\,
# points the Start Menu shortcut at it, and launches the browser.
# RustChrome-Setup.exe --uninstall removes it again (original shortcut
# restored, your Rust profile data kept).

# Or by hand — install the Rust rewrite into the Start Menu (backs up the
# old .lnk next to it first):
.\google-chrome.exe --install --backup

# Back out, restoring the original shortcut:
.\google-chrome.exe --restore
```

> **Elevation:** the all-users Start Menu folder
> (`%ProgramData%\Microsoft\Windows\Start Menu\Programs`) is
> admin-owned, so `--install`/`--restore` against the real shortcut need
> an elevated shell — an unprivileged attempt fails with
> `HRESULT 0x80070005` (Access Denied) from `IPersistFile::Save`.
> `RustChrome-Setup.exe` (releases) does the elevation for you (one UAC
> prompt) and installs the payload to a stable per-user location;
> `install-elevated.ps1` in this directory does the same for a checkout:
> it restores the original from
> `Google Chrome.lnk.original.bak` if the shortcut is missing, installs,
> verifies the result through `WScript.Shell`, and moves the backup out
> of the Start Menu folder:
>
> ```powershell
> powershell -NoProfile -Command "Start-Process powershell -Verb RunAs -Wait -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','.\install-elevated.ps1'"
> ```

Options: `--lnk-path <path>` (shortcut to write/read; default is the
`%ProgramData%` path above), `--chrome-path <path>`, `--exe-path <path>`
(`--install` only), `--backup`. Environment: `CHROME_PATH` overrides the
`chrome.exe` lookup; `CHROME_LAUNCHER_DRY_RUN=1` forces dry-run;
`CHROME_LAUNCHER_WAIT=1` makes the launcher wait for Chrome and propagate
its exit code (default is shortcut-like spawn-and-exit).

How the real `chrome.exe` is found, in order: `--chrome-path`,
`$CHROME_PATH`, `$GOOGLE_CHROME_EXE`,
`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe`,
`%ProgramFiles%\Google\Chrome\Application\chrome.exe`,
`%ProgramFiles(x86)%\…`, `%LocalAppData%\Google\Chrome\Application\chrome.exe`.
A candidate that is this launcher itself is skipped, so an installed
shortcut can never recurse.

To double-check a written shortcut the way Windows does:

```powershell
$s = (New-Object -ComObject WScript.Shell).CreateShortcut(
        "C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Google Chrome.lnk")
$s.TargetPath; $s.Arguments; $s.WorkingDirectory; $s.IconLocation; $s.Description
```

## Layout

- `src/bin/setup.rs` — `RustChrome-Setup.exe` installer: embeds the
  workspace-root `google-chrome.exe`, installs it to
  `%LOCALAPPDATA%\RustChrome\`, self-elevates to rewrite the Start Menu
  shortcut. Build order: build the main binary, copy it to the
  workspace root, then build `setup`.
- `src/main.rs` — CLI modes, Chrome discovery, launch/install/restore/verify;
  default launch opens the Rust UI (Phase 2) with launcher fallback.
- `src/browser.rs` — frameless tao window: `app://` UI surface + one
  WebView2 page per tab, downloads, zoom/print/find, keyboard shortcuts,
  background profile-sync thread.
- `src/profile_sync.rs` — read-only Chrome profile import (bookmarks,
  theme/avatar, history via copied SQLite DB, extensions + i18n),
  local overlay state, and extension staging for WebView2.
- `ui/index.html`, `ui/styles.css`, `ui/app.js` — the Chrome-identical
  browser UI (tabs, omnibox, bookmark bar, menus, internal pages),
  driven by Rust state pushed over IPC.
- `src/com_link.rs` — hand-declared `IShellLinkW`/`IPersistFile` FFI used to
  write shell-grade shortcuts (vtable layouts verified against the Windows
  SDK `ShObjIdl_core.h`).
- `src/lnk.rs` — MS-SHLINK reader (used by `--verify` and the install
  read-back check) and a pure-Rust fallback writer, with round-trip tests.
- `install-elevated.ps1` — elevated installer for the all-users Start Menu
  (see the elevation note above).
- A copy of the built launcher for installation is kept at
  `.\google-chrome.exe` in this directory; the original shortcut is backed
  up at `Google Chrome.lnk.original.bak`.

## Tests

```powershell
cargo test
```

23 unit tests cover argument forwarding (including the shortcut's own
arguments and `--` passthrough), install-option parsing, `.lnk`
build/parse round-trips, and the profile-sync parsers. End-to-end
behaviour was verified on this machine: install/restore read back
through `WScript.Shell`, the `.lnk → launcher → stub chrome.exe` chain,
and the Phase 2 UI rendering natively with the real profile synced
(239 bookmarks, avatar/theme, all 11 extension icons; `https://example.org`
loading in a page tab with the Dark Mode extension's content script
visibly executing).
