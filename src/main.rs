//! google-chrome — a Rust rewrite of the "Google Chrome" Start Menu shortcut
//! (`C:\ProgramData\Microsoft\Windows\Start Menu\Programs\Google Chrome.lnk`).
//!
//! The original shortcut is a Shell Link that simply runs
//!   C:\Program Files\Google\Chrome\Application\chrome.exe
//!       --source-shortcut-location=start-menu
//! with WorkingDirectory `...\Application`, the description
//! "Access the Internet" and icon index 0 of chrome.exe.
//!
//! This program replaces that entry point with a small native Rust binary:
//!
//! * [`Mode::Launch`] (default) — locate the real chrome.exe and forward all
//!   arguments to it, exactly like the shortcut did. Clicking the Start Menu
//!   entry therefore opens real Chrome, via this launcher.
//! * [`Mode::Install`] — rewrite the .lnk so its target is *this* binary
//!   (preserving description, working directory, arguments and the Chrome
//!   icon), so the Start Menu entry is now backed by Rust code.
//! * [`Mode::Restore`] — rewrite the .lnk back to pointing at chrome.exe,
//!   byte-for-byte equivalent (in every field the shell surfaces) to the
//!   original shortcut.
//! * [`Mode::Verify`] — dump a .lnk's fields as the shell sees them.
//!
//! Scope note: this rewrites the shortcut/launcher in Rust. It does not
//! reimplement the Chromium rendering engine — that stays the real
//! chrome.exe, found and launched by this binary.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod browser;
mod com_link;
// The pure-Rust MS-SHLINK writer in lnk.rs is the non-Windows fallback and
// is exercised by unit tests; on Windows, com_link.rs (shell-generated
// IDList) is the writer used for real shortcuts.
#[allow(dead_code)]
mod lnk;
mod profile_sync;

use std::env;
use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use lnk::{ParsedLink, ShellLink};

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Arguments the original Start Menu shortcut passes to chrome.exe.
const ORIGINAL_ARGUMENTS: &str = "--source-shortcut-location=start-menu";
/// Description ("Name" StringData) of the original shortcut.
const DESCRIPTION: &str = "Access the Internet";

const HELP: &str = "\
Google Chrome Rust — a Rust rewrite of Google Chrome

USAGE
  google-chrome [URL...]             Open the Google Chrome Rust browser UI
                                     (Chrome-identical tab strip/omnibox/
                                     bookmark bar, synced with your real
                                     Chrome profile's bookmarks, history
                                     and extensions). URL arguments open
                                     as initial tabs.
  google-chrome --real-chrome [args] Launch the real chrome.exe directly,
                                     forwarding all arguments verbatim
                                     (the original shortcut behaviour).
                                     Set CHROME_RUST_UI=0 for the same.
  google-chrome --install [options]  Rewrite the Start Menu .lnk so it
                                     points at this Rust binary.
  google-chrome --restore [options]  Rewrite the Start Menu .lnk back to
                                     pointing directly at chrome.exe.
  google-chrome --verify [options]   Print a .lnk's target, arguments,
                                     working directory, icon and description.
  google-chrome --print-chrome-path  Print the resolved real chrome.exe path.
  google-chrome --sync-report        Print the snapshot synced from your
                                     Chrome profile (bookmarks, extensions,
                                     history, theme) as JSON.
  google-chrome --dry-run [args...]  Resolve and print what a launch would
                                     run, without launching anything.
  google-chrome --help               This text.
  google-chrome --version            Launcher version.

OPTIONS (for --install / --restore / --verify)
  --lnk-path <path>    Shortcut file to write/read.
                       Default: %ProgramData%\\Microsoft\\Windows\\
                       Start Menu\\Programs\\Google Chrome Rust.lnk
  --chrome-path <path> Real chrome.exe to use (icon/working dir/restore).
                       Default: $CHROME_PATH, registry App Paths, then
                       %ProgramFiles%\\Google\\Chrome\\Application\\chrome.exe
  --exe-path <path>    (--install) Target the shortcut at this binary
                       instead of the currently running one.
  --backup             Copy any existing .lnk to <path>.bak first.

ENVIRONMENT
  CHROME_PATH              Override the real chrome.exe location.
  CHROME_RUST_UI=0         Launch real Chrome instead of the Rust UI.
  CHROME_LAUNCHER_DRY_RUN=1  Behave like --dry-run.
  CHROME_LAUNCHER_WAIT=1     Wait for Chrome and propagate its exit code
                             (default: spawn Chrome and exit immediately,
                             like a shortcut launch).

Control flags (--install, --dry-run, ...) are only recognised as the first
argument (after them, options for that mode follow); use `--` as the first
argument to force launch mode, e.g. `google-chrome -- --help` passes --help
to Chrome itself.
";

// ---------------------------------------------------------------------------
// CLI parsing (pure, unit-tested)
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
enum Mode {
    Launch {
        chrome_path: Option<PathBuf>,
        dry_run: bool,
        real_chrome: bool,
    },
    SyncReport,
    AssetReport,
    Install {
        lnk_path: Option<PathBuf>,
        exe_path: Option<PathBuf>,
        chrome_path: Option<PathBuf>,
        backup: bool,
    },
    Restore {
        lnk_path: Option<PathBuf>,
        chrome_path: Option<PathBuf>,
        backup: bool,
    },
    Verify {
        lnk_path: Option<PathBuf>,
    },
    PrintChromePath {
        chrome_path: Option<PathBuf>,
    },
    Help,
    Version,
}

#[derive(Debug, PartialEq)]
struct Cli {
    mode: Mode,
    /// Arguments forwarded to chrome.exe (Launch mode only).
    forwarded: Vec<String>,
}

struct PathMods {
    lnk_path: Option<PathBuf>,
    exe_path: Option<PathBuf>,
    chrome_path: Option<PathBuf>,
    backup: bool,
}

fn parse_path_mods(rest: &[String], mode_name: &str, allow_exe: bool, allow_backup: bool) -> Result<PathMods, String> {
    let mut mods = PathMods {
        lnk_path: None,
        exe_path: None,
        chrome_path: None,
        backup: false,
    };
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        let mut take_value = |name: &str| -> Result<PathBuf, String> {
            let v = rest
                .get(i + 1)
                .ok_or_else(|| format!("{name} requires a value"))?;
            i += 1;
            Ok(PathBuf::from(v))
        };
        match arg {
            "--lnk-path" => mods.lnk_path = Some(take_value("--lnk-path")?),
            "--chrome-path" => mods.chrome_path = Some(take_value("--chrome-path")?),
            "--exe-path" if allow_exe => mods.exe_path = Some(take_value("--exe-path")?),
            "--backup" if allow_backup => mods.backup = true,
            other => {
                return Err(format!(
                    "unknown argument for {mode_name}: {other} (run with --help)"
                ))
            }
        }
        i += 1;
    }
    Ok(mods)
}

fn parse_args(args: &[String]) -> Result<Cli, String> {
    let launch = |chrome_path, dry_run, real_chrome, forwarded| Cli {
        mode: Mode::Launch { chrome_path, dry_run, real_chrome },
        forwarded,
    };

    let Some(first) = args.first().map(|s| s.as_str()) else {
        return Ok(launch(None, false, false, Vec::new()));
    };

    match first {
        "--help" | "-h" | "help" => {
            return Ok(Cli { mode: Mode::Help, forwarded: Vec::new() });
        }
        "--version" | "-V" | "version" => {
            return Ok(Cli { mode: Mode::Version, forwarded: Vec::new() });
        }
        "--install" => {
            let m = parse_path_mods(&args[1..], "--install", true, true)?;
            return Ok(Cli {
                mode: Mode::Install {
                    lnk_path: m.lnk_path,
                    exe_path: m.exe_path,
                    chrome_path: m.chrome_path,
                    backup: m.backup,
                },
                forwarded: Vec::new(),
            });
        }
        "--restore" | "--uninstall" => {
            let m = parse_path_mods(&args[1..], "--restore", false, true)?;
            return Ok(Cli {
                mode: Mode::Restore {
                    lnk_path: m.lnk_path,
                    chrome_path: m.chrome_path,
                    backup: m.backup,
                },
                forwarded: Vec::new(),
            });
        }
        "--verify" => {
            let m = parse_path_mods(&args[1..], "--verify", false, false)?;
            return Ok(Cli {
                mode: Mode::Verify { lnk_path: m.lnk_path },
                forwarded: Vec::new(),
            });
        }
        "--asset-report" => {
            return Ok(Cli { mode: Mode::AssetReport, forwarded: Vec::new() });
        }
        "--sync-report" => {
            let _ = parse_path_mods(&args[1..], "--sync-report", false, false)?;
            return Ok(Cli { mode: Mode::SyncReport, forwarded: Vec::new() });
        }
        "--print-chrome-path" | "--where" => {
            let m = parse_path_mods(&args[1..], "--print-chrome-path", false, false)?;
            return Ok(Cli {
                mode: Mode::PrintChromePath { chrome_path: m.chrome_path },
                forwarded: Vec::new(),
            });
        }
        _ => {}
    }

    // Launch mode. Consume leading launcher-only modifiers, then forward the
    // rest verbatim. `--` forces the remainder to be treated as Chrome args.
    let mut chrome_path: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut real_chrome = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--real-chrome" => {
                real_chrome = true;
                i += 1;
            }
            "--chrome-path" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| "--chrome-path requires a value".to_string())?;
                chrome_path = Some(PathBuf::from(v));
                i += 2;
            }
            "--" => {
                i += 1;
                break;
            }
            _ => break,
        }
    }
    Ok(launch(chrome_path, dry_run, real_chrome, args[i..].to_vec()))
}

// ---------------------------------------------------------------------------
// Windows console handling for the GUI-subsystem binary
// ---------------------------------------------------------------------------
//
// The binary is built with the `windows` subsystem so clicking the Start
// Menu entry does not flash a console window. CLI modes (--install, --help,
// ...) still owe the user human-readable output: if our standard handles are
// invalid (the common GUI-subsystem case) we attach to the parent console
// or allocate one and re-point the standard handles at it. When handles are
// already valid — a terminal, or stdout piped to a file/capture — we leave
// everything alone, so scripted use keeps working.

mod console {
    #[cfg(windows)]
    pub fn ensure_console() {
        use std::ffi::c_void;
        type Handle = *mut c_void;
        const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6; // -10
        const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5; // -11
        const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4; // -12
        const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF; // -1
        const GENERIC_READ: u32 = 0x8000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_WRITE: u32 = 2;
        const OPEN_EXISTING: u32 = 3;

        extern "system" {
            fn GetStdHandle(n_std_handle: u32) -> Handle;
            fn SetStdHandle(n_std_handle: u32, handle: Handle) -> i32;
            fn AllocConsole() -> i32;
            fn AttachConsole(dw_process_id: u32) -> i32;
            fn CreateFileA(
                lp_file_name: *const u8,
                dw_desired_access: u32,
                dw_share_mode: u32,
                lp_security_attributes: *mut c_void,
                dw_creation_disposition: u32,
                dw_flags_and_attributes: u32,
                h_template_file: *mut c_void,
            ) -> Handle;
        }

        fn invalid(h: Handle) -> bool {
            h.is_null() || h as isize == -1
        }
        unsafe fn open_console(name: &[u8], access: u32) -> Option<Handle> {
            let h = CreateFileA(
                name.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if invalid(h) { None } else { Some(h) }
        }

        unsafe {
            let out = GetStdHandle(STD_OUTPUT_HANDLE);
            let err = GetStdHandle(STD_ERROR_HANDLE);
            let inp = GetStdHandle(STD_INPUT_HANDLE);
            if !invalid(out) && !invalid(err) && !invalid(inp) {
                return; // Inherited console or piped handles: fine as-is.
            }
            if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
                AllocConsole();
            }
            if invalid(GetStdHandle(STD_OUTPUT_HANDLE)) {
                if let Some(h) = open_console(b"CONOUT$\0", GENERIC_WRITE) {
                    SetStdHandle(STD_OUTPUT_HANDLE, h);
                }
            }
            if invalid(GetStdHandle(STD_ERROR_HANDLE)) {
                if let Some(h) = open_console(b"CONOUT$\0", GENERIC_WRITE) {
                    SetStdHandle(STD_ERROR_HANDLE, h);
                }
            }
            if invalid(GetStdHandle(STD_INPUT_HANDLE)) {
                if let Some(h) = open_console(b"CONIN$\0", GENERIC_READ) {
                    SetStdHandle(STD_INPUT_HANDLE, h);
                }
            }
        }
    }

    #[cfg(not(windows))]
    pub fn ensure_console() {}
}

// ---------------------------------------------------------------------------
// Path helpers
// ---------------------------------------------------------------------------

/// Display form for a .lnk string field: backslashes, no `\\?\` prefix.
fn path_string(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    }
}

fn same_windows_str(a: &str, b: &str) -> bool {
    a.replace('/', "\\").eq_ignore_ascii_case(&b.replace('/', "\\"))
}

/// Path equality that works even when one side is canonicalised (`\\?\C:\…`)
/// and the other is not, and is case-insensitive like the Windows filesystem.
fn same_path(a: &Path, b: &Path) -> bool {
    if same_windows_str(&path_string(a), &path_string(b)) {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => path_string(&x) == path_string(&y),
        _ => false,
    }
}

const APP_SHORTCUT_NAME: &str = "Google Chrome Rust.lnk";
const LEGACY_SHORTCUT_NAME: &str = "Google Chrome.lnk";

fn start_menu_programs_dir() -> PathBuf {
    let base: OsString = env::var_os("ProgramData")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| OsString::from(r"C:\ProgramData"));
    PathBuf::from(base).join(r"Microsoft\Windows\Start Menu\Programs")
}

fn default_lnk_path() -> PathBuf {
    start_menu_programs_dir().join(APP_SHORTCUT_NAME)
}

fn legacy_lnk_path() -> PathBuf {
    start_menu_programs_dir().join(LEGACY_SHORTCUT_NAME)
}

fn shortcut_target(path: &Path) -> Option<String> {
    lnk::read_and_parse(path).ok().map(|p| p.target_path)
}

/// True when a shortcut points at our launcher (either the currently
/// running copy or the installed copy under %LOCALAPPDATA%\RustChrome).
fn is_rustchrome_target(target: &str, exe: &Path) -> bool {
    if same_path(Path::new(target), exe) {
        return true;
    }
    let norm = target.replace('/', "\\");
    norm.to_ascii_lowercase().ends_with(r"\rustchrome\google-chrome.exe")
}

/// Rename pinned taskbar shortcuts that point at our launcher so the
/// taskbar label reads "Google Chrome Rust" instead of the shortcut
/// filename ("google-chrome" / "Google Chrome").
fn migrate_pinned_shortcuts(exe: &Path) {
    let Some(appdata) = env::var_os("APPDATA") else { return };
    let dir = PathBuf::from(appdata)
        .join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        let is_lnk = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("lnk"))
            .unwrap_or(false);
        if !is_lnk {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        if stem.eq_ignore_ascii_case("Google Chrome Rust") {
            continue;
        }
        let Some(target) = shortcut_target(&path) else { continue };
        if !is_rustchrome_target(&target, exe) {
            continue;
        }
        let dest = dir.join(APP_SHORTCUT_NAME);
        if dest.exists() {
            let _ = std::fs::remove_file(&path);
            println!("Removed duplicate pinned shortcut: {}", path.display());
        } else if std::fs::rename(&path, &dest).is_ok() {
            println!("Renamed pinned shortcut: {} -> {}", path.display(), dest.display());
        }
    }
}

/// Make an existing file's path absolute (resolving `.`/`..` and symlinks
/// via canonicalize), for embedding in a .lnk where relative paths break.
fn absolutize_existing(p: &Path) -> PathBuf {
    if p.is_absolute() {
        return p.to_path_buf();
    }
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    match std::env::current_dir() {
        Ok(cwd) => cwd.join(p),
        Err(_) => p.to_path_buf(),
    }
}

fn current_exe() -> Result<PathBuf, String> {
    env::current_exe().map_err(|e| format!("cannot locate this executable: {e}"))
}

// ---------------------------------------------------------------------------
// Locating the real chrome.exe
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn registry_chrome_path() -> Option<PathBuf> {
    let output = Command::new("reg")
        .args([
            "query",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe",
            "/ve",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        // Format:  `    (Default)    REG_SZ    C:\Program Files\...\chrome.exe`
        if let Some(pos) = line.find("REG_SZ") {
            let path = line[pos + "REG_SZ".len()..].trim();
            if !path.is_empty() {
                return Some(PathBuf::from(path));
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn registry_chrome_path() -> Option<PathBuf> {
    None
}

/// Find the real Chrome executable, in priority order:
/// explicit `--chrome-path`, `$CHROME_PATH`, `$GOOGLE_CHROME_EXE`, the
/// `App Paths\chrome.exe` registry entry, then the per-machine and
/// per-user install locations. A candidate that *is* this launcher is
/// skipped, so an installed shortcut can never recurse into itself.
fn find_real_chrome(override_path: Option<&Path>) -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    };

    if let Some(p) = override_path {
        push(p.to_path_buf());
    }
    for var in ["CHROME_PATH", "GOOGLE_CHROME_EXE"] {
        if let Some(v) = env::var_os(var).filter(|v| !v.is_empty()) {
            push(PathBuf::from(v));
        }
    }
    if let Some(p) = registry_chrome_path() {
        push(p);
    }
    if let Some(pf) = env::var_os("ProgramFiles").filter(|v| !v.is_empty()) {
        push(PathBuf::from(pf).join(r"Google\Chrome\Application\chrome.exe"));
    }
    if let Some(pf) = env::var_os("ProgramFiles(x86)").filter(|v| !v.is_empty()) {
        push(PathBuf::from(pf).join(r"Google\Chrome\Application\chrome.exe"));
    }
    if let Some(la) = env::var_os("LocalAppData").filter(|v| !v.is_empty()) {
        push(PathBuf::from(la).join(r"Google\Chrome\Application\chrome.exe"));
    }

    let me = current_exe().ok();
    for cand in &candidates {
        if cand.is_file() {
            if let Some(me) = &me {
                if same_path(cand, me) {
                    continue;
                }
            }
            return Ok(cand.clone());
        }
    }

    let searched = candidates
        .iter()
        .map(|c| format!("  - {}", c.display()))
        .collect::<Vec<_>>()
        .join("\n");
    Err(format!(
        "could not find the real chrome.exe.\nSearched:\n{searched}\n\
         Set CHROME_PATH to its location if Chrome is installed elsewhere."
    ))
}

// ---------------------------------------------------------------------------
// Modes
// ---------------------------------------------------------------------------

fn quote_for_display(arg: &str) -> String {
    if arg.is_empty() || arg.contains([' ', '\t', '"']) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

fn env_flag(name: &str) -> bool {
    matches!(env::var(name).as_deref(), Ok("1") | Ok("true") | Ok("True") | Ok("TRUE"))
}

fn do_launch(forwarded: &[String], chrome_override: Option<&Path>, dry_run: bool) -> Result<i32, String> {
    let chrome = find_real_chrome(chrome_override)?;
    let workdir = chrome.parent().map(|p| p.to_path_buf());

    if dry_run {
        println!("Chrome: {}", chrome.display());
        match &workdir {
            Some(w) => println!("WorkingDirectory: {}", w.display()),
            None => println!("WorkingDirectory: (none)"),
        }
        if forwarded.is_empty() {
            println!("Arguments: (none)");
        } else {
            let args: Vec<String> = forwarded.iter().map(|a| quote_for_display(a)).collect();
            println!("Arguments: {}", args.join(" "));
        }
        return Ok(0);
    }

    let mut cmd = Command::new(&chrome);
    cmd.args(forwarded);
    if let Some(w) = &workdir {
        cmd.current_dir(w);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            if env_flag("CHROME_LAUNCHER_WAIT") {
                let status = child
                    .wait()
                    .map_err(|e| format!("failed waiting for {}: {e}", chrome.display()))?;
                Ok(status.code().unwrap_or(1))
            } else {
                // Shortcut-like launch: Chrome keeps running on its own;
                // this launcher exits immediately (dropping the Child
                // handle does not kill the detached process).
                Ok(0)
            }
        }
        Err(e) => Err(format!("failed to launch {}: {e}", chrome.display())),
    }
}

fn backup_existing(lnk_path: &Path) -> Result<Option<PathBuf>, String> {
    if !lnk_path.exists() {
        return Ok(None);
    }
    let mut bak = lnk_path.as_os_str().to_os_string();
    bak.push(".bak");
    let bak = PathBuf::from(bak);
    std::fs::copy(lnk_path, &bak)
        .map_err(|e| format!("failed to back up {} to {}: {e}", lnk_path.display(), bak.display()))?;
    Ok(Some(bak))
}

/// Write the shortcut and read it back to prove the shell-visible fields are
/// what we intended before reporting success.
fn write_shortcut(
    lnk_path: &Path,
    target: &Path,
    chrome_for_icon_and_workdir: Option<&Path>,
    backup: bool,
) -> Result<Option<PathBuf>, String> {
    if let Some(parent) = lnk_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let backup_path = if backup { backup_existing(lnk_path)? } else { None };

    let target = absolutize_existing(target);
    let chrome_abs = chrome_for_icon_and_workdir.map(absolutize_existing);
    let icon_source = chrome_abs.as_deref().unwrap_or(&target);
    let mut link = ShellLink::new(path_string(&target));
    link.description = Some(DESCRIPTION.to_string());
    link.arguments = Some(ORIGINAL_ARGUMENTS.to_string());
    link.icon_location = Some(path_string(icon_source));
    link.working_directory = chrome_abs
        .as_deref()
        .and_then(|c| c.parent())
        .map(path_string)
        .or_else(|| target.parent().map(path_string));

    // The shell builds the .lnk (see com_link.rs) so the result carries a
    // real LinkTargetIDList and can actually be resolved/launched — a
    // hand-written LinkInfo-only file cannot. The pure-Rust writer in
    // lnk.rs remains as the format reference/fallback on non-Windows.
    #[cfg(windows)]
    com_link::write(lnk_path, &link)
        .map_err(|e| format!("failed to write {}: {e}", lnk_path.display()))?;
    #[cfg(not(windows))]
    lnk::write_atomic(lnk_path, &link)
        .map_err(|e| format!("failed to write {}: {e}", lnk_path.display()))?;

    let parsed = lnk::read_and_parse(lnk_path)
        .map_err(|e| format!("wrote {}, but reading it back failed: {e}", lnk_path.display()))?;
    if !same_windows_str(&parsed.target_path, &path_string(&target)) {
        return Err(format!(
            "wrote {}, but its target reads back as {:?}, expected {:?}",
            lnk_path.display(),
            parsed.target_path,
            path_string(&target)
        ));
    }
    Ok(backup_path)
}

fn do_install(
    lnk_path: Option<PathBuf>,
    exe_path: Option<PathBuf>,
    chrome_override: Option<&Path>,
    backup: bool,
) -> Result<i32, String> {
    let lnk_path = lnk_path.unwrap_or_else(default_lnk_path);
    let exe = absolutize_existing(&match exe_path {
        Some(p) => p,
        None => current_exe()?,
    });
    if !exe.is_file() {
        return Err(format!("launcher executable not found: {}", exe.display()));
    }

    let chrome = find_real_chrome(chrome_override).ok();
    if let Some(c) = &chrome {
        if same_path(&exe, c) {
            return Err(format!(
                "{} is the real chrome.exe; refusing to `--install` it onto itself (use --restore)",
                exe.display()
            ));
        }
    }

    let using_default = lnk_path == default_lnk_path();
    let backup_path = write_shortcut(&lnk_path, &exe, chrome.as_deref(), backup)?;
    if using_default {
        // Migration from the old "Google Chrome.lnk" install: if that
        // shortcut launched our launcher, remove it so the Start Menu
        // doesn't keep a second entry whose taskbar label is
        // "Google Chrome". If it still belongs to real Chrome, leave it.
        let legacy = legacy_lnk_path();
        if legacy.exists() {
            if let Some(target) = shortcut_target(&legacy) {
                if is_rustchrome_target(&target, &exe) {
                    let _ = std::fs::remove_file(&legacy);
                }
            }
        }
        migrate_pinned_shortcuts(&exe);
    }
    println!("Installed the Google Chrome Rust Start Menu shortcut.");
    println!("Shortcut: {}", lnk_path.display());
    println!("Target:   {}", exe.display());
    match &chrome {
        Some(c) => {
            println!("Real Chrome: {}", c.display());
            println!("Icon:        {},0", c.display());
        }
        None => {
            eprintln!("warning: real chrome.exe was not found; the shortcut icon falls back to this launcher");
        }
    }
    println!("Arguments: {}", ORIGINAL_ARGUMENTS);
    if let Some(b) = backup_path {
        println!("Backup:    {}", b.display());
    }
    println!("Restore the original with: google-chrome --restore");
    Ok(0)
}

fn do_restore(
    lnk_path: Option<PathBuf>,
    chrome_override: Option<&Path>,
    backup: bool,
) -> Result<i32, String> {
    let lnk_path = lnk_path.unwrap_or_else(default_lnk_path);
    let chrome = find_real_chrome(chrome_override)?;
    if lnk_path == default_lnk_path() {
        // Uninstall: restore the original Start Menu "Google Chrome"
        // shortcut and remove our "Google Chrome Rust" shortcut.
        let legacy = legacy_lnk_path();
        if !legacy.exists() {
            let mut bak = legacy.as_os_str().to_os_string();
            bak.push(".bak");
            let bak = PathBuf::from(bak);
            if !(bak.exists() && std::fs::copy(&bak, &legacy).is_ok()) {
                write_shortcut(&legacy, &chrome, Some(&chrome), false)?;
            }
        }
        if lnk_path.exists() {
            let _ = std::fs::remove_file(&lnk_path);
        }
        println!("Restored the original Google Chrome Start Menu shortcut.");
        println!("Removed:     {}", lnk_path.display());
        println!("Shortcut:    {}", legacy.display());
        println!("Target:      {}", chrome.display());
        return Ok(0);
    }
    let backup_path = write_shortcut(&lnk_path, &chrome, Some(&chrome), backup)?;
    println!("Restored the original Google Chrome Start Menu shortcut.");
    println!("Shortcut:    {}", lnk_path.display());
    println!("Target:      {}", chrome.display());
    println!("Arguments:   {}", ORIGINAL_ARGUMENTS);
    println!("Icon:        {},0", chrome.display());
    if let Some(b) = backup_path {
        println!("Backup:      {}", b.display());
    }
    Ok(0)
}

fn classify_target(target: &str) -> &'static str {
    let target_path = Path::new(target);
    if let Ok(chrome) = find_real_chrome(None) {
        if same_windows_str(target, &path_string(&chrome)) {
            return "real chrome.exe (original shortcut)";
        }
    }
    if let Ok(me) = current_exe() {
        if same_path(target_path, &me) {
            return "this Rust launcher (rewritten shortcut)";
        }
    }
    let name = target_path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if name == "google-chrome.exe" || name == "google-chrome" {
        "a google-chrome Rust launcher binary"
    } else {
        "some other executable"
    }
}

fn show_or_empty(v: &Option<String>) -> String {
    match v {
        Some(s) => s.clone(),
        None => "(none)".to_string(),
    }
}

fn do_verify(lnk_path: Option<PathBuf>) -> Result<i32, String> {
    let lnk_path = lnk_path.unwrap_or_else(default_lnk_path);
    if !lnk_path.exists() {
        return Err(format!("shortcut not found: {}", lnk_path.display()));
    }
    let parsed: ParsedLink = lnk::read_and_parse(&lnk_path)
        .map_err(|e| format!("failed to parse {}: {e}", lnk_path.display()))?;
    println!("Shortcut:          {}", lnk_path.display());
    println!("TargetPath:        {}", parsed.target_path);
    println!("WorkingDirectory:  {}", show_or_empty(&parsed.working_directory));
    println!("Arguments:         {}", show_or_empty(&parsed.arguments));
    match &parsed.icon_location {
        Some(icon) => println!("IconLocation:      {icon},{}", parsed.icon_index),
        None => println!("IconLocation:      (none)"),
    }
    println!("Description:       {}", show_or_empty(&parsed.description));
    if let Some(rel) = &parsed.relative_path {
        println!("RelativePath:      {rel}");
    }
    println!("ShowCommand:       {}", parsed.show_command);
    println!("PointsTo:          {}", classify_target(&parsed.target_path));
    Ok(0)
}

fn run(cli: Cli) -> Result<i32, String> {
    match cli.mode {
        Mode::Help => {
            print!("{HELP}");
            Ok(0)
        }
        Mode::Version => {
            println!("google-chrome (Rust launcher) {VERSION}");
            Ok(0)
        }
        Mode::PrintChromePath { chrome_path } => {
            println!("{}", find_real_chrome(chrome_path.as_deref())?.display());
            Ok(0)
        }
        Mode::Verify { lnk_path } => do_verify(lnk_path),
        Mode::Install { lnk_path, exe_path, chrome_path, backup } => {
            do_install(lnk_path, exe_path, chrome_path.as_deref(), backup)
        }
        Mode::Restore { lnk_path, chrome_path, backup } => {
            do_restore(lnk_path, chrome_path.as_deref(), backup)
        }
        Mode::AssetReport => {
            let (snapshot, _sig) = profile_sync::collect_snapshot();
            let profile_dir = PathBuf::from(&snapshot.profile.profile_dir);
            match profile_sync::avatar_bytes(&profile_dir) {
                Some(b) => println!("avatar: {} bytes", b.len()),
                None => println!("avatar: NONE"),
            }
            for ext in &snapshot.extensions {
                match profile_sync::extension_icon_bytes(&profile_dir, &ext.id) {
                    Some((b, mime)) => println!("ext {}: {} bytes {mime}", &ext.id[..8], b.len()),
                    None => println!("ext {}: NONE", &ext.id[..8]),
                }
            }
            Ok(0)
        }
        Mode::SyncReport => {
            let (snapshot, _sig) = profile_sync::collect_snapshot();
            println!(
                "{}",
                serde_json::to_string_pretty(&snapshot)
                    .unwrap_or_else(|_| "{}".to_string())
            );
            Ok(0)
        }
        Mode::Launch { chrome_path, dry_run, real_chrome } => {
            let dry = dry_run || env_flag("CHROME_LAUNCHER_DRY_RUN");
            let ui_disabled = matches!(env::var("CHROME_RUST_UI").as_deref(), Ok("0"));
            if dry || real_chrome || ui_disabled {
                return do_launch(&cli.forwarded, chrome_path.as_deref(), dry);
            }
            // Default: open the Google Chrome Rust UI. Non-flag arguments are
            // initial tabs; Chrome switches baked into the shortcut
            // (e.g. --source-shortcut-location=start-menu) are not URLs.
            let initial_urls: Vec<String> = cli
                .forwarded
                .iter()
                .filter(|a| !a.starts_with('-'))
                .cloned()
                .collect();
            match browser::run(initial_urls) {
                Ok(()) => Ok(0),
                Err(e) => {
                    eprintln!("warning: Google Chrome Rust UI failed ({e}); launching real Chrome instead");
                    do_launch(&cli.forwarded, chrome_path.as_deref(), false)
                }
            }
        }
    }
}

fn real_main() -> i32 {
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let parsed = parse_args(&args);

    // GUI-subsystem process: get a console for every mode except a real
    // launch, so Start Menu clicks never flash a window.
    let is_launch = matches!(parsed, Ok(Cli { mode: Mode::Launch { .. }, .. }));
    if !is_launch {
        console::ensure_console();
    }

    match parsed {
        Err(e) => {
            eprintln!("error: {e}\n\nRun with --help for usage.");
            2
        }
        Ok(cli) => match run(cli) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
    }
}

fn main() {
    let code = real_main();
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn no_args_launches_with_no_forwarded_args() {
        let cli = parse_args(&[]).unwrap();
        assert_eq!(
            cli,
            Cli {
                mode: Mode::Launch { chrome_path: None, dry_run: false, real_chrome: false },
                forwarded: vec![]
            }
        );
    }

    #[test]
    fn shortcut_arguments_are_forwarded_not_intercepted() {
        // Exactly what the rewritten .lnk passes to this binary.
        let cli = parse_args(&v(&["--source-shortcut-location=start-menu"])).unwrap();
        assert_eq!(cli.forwarded, v(&["--source-shortcut-location=start-menu"]));
        assert!(matches!(cli.mode, Mode::Launch { dry_run: false, .. }));
    }

    #[test]
    fn urls_and_chrome_flags_pass_through() {
        let cli = parse_args(&v(&["https://example.org", "--new-window"])).unwrap();
        assert_eq!(cli.forwarded, v(&["https://example.org", "--new-window"]));
    }

    #[test]
    fn double_dash_forces_launch_passthrough() {
        let cli = parse_args(&v(&["--", "--help"])).unwrap();
        assert_eq!(cli.forwarded, v(&["--help"]));
    }

    #[test]
    fn dry_run_consumes_only_the_modifier() {
        let cli = parse_args(&v(&["--dry-run", "https://example.org"])).unwrap();
        assert!(matches!(cli.mode, Mode::Launch { dry_run: true, .. }));
        assert_eq!(cli.forwarded, v(&["https://example.org"]));
    }

    #[test]
    fn install_mods_parse() {
        let cli = parse_args(&v(&[
            "--install",
            "--lnk-path",
            r"C:\tmp\Google Chrome.lnk",
            "--backup",
        ]))
        .unwrap();
        match cli.mode {
            Mode::Install { lnk_path, backup, .. } => {
                assert_eq!(lnk_path, Some(PathBuf::from(r"C:\tmp\Google Chrome.lnk")));
                assert!(backup);
            }
            other => panic!("expected Install, got {other:?}"),
        }
    }

    #[test]
    fn real_chrome_modifier_parses() {
        let cli = parse_args(&v(&["--real-chrome", "https://example.org"])).unwrap();
        assert!(matches!(cli.mode, Mode::Launch { real_chrome: true, .. }));
        assert_eq!(cli.forwarded, v(&["https://example.org"]));
    }

    #[test]
    fn sync_report_parses() {
        let cli = parse_args(&v(&["--sync-report"])).unwrap();
        assert_eq!(cli.mode, Mode::SyncReport);
    }

    #[test]
    fn unknown_install_option_is_an_error() {
        assert!(parse_args(&v(&["--install", "--frobnicate"])).is_err());
        assert!(parse_args(&v(&["--install", "--lnk-path"])).is_err());
    }

    #[test]
    fn same_path_is_case_and_separator_insensitive() {
        assert!(same_windows_str(r"C:\Program Files\chrome.exe", "c:/program files/chrome.exe"));
        assert!(!same_windows_str(r"C:\a\chrome.exe", r"C:\b\chrome.exe"));
    }

    #[test]
    fn display_quoting() {
        assert_eq!(quote_for_display("https://example.org"), "https://example.org");
        assert_eq!(quote_for_display("a b"), "\"a b\"");
        assert_eq!(quote_for_display(""), "\"\"");
    }
}
