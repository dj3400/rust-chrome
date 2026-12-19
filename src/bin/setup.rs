//! RustChrome-Setup.exe — installer for Google Chrome Rust (a Rust rewrite of Google Chrome).
//!
//! Embeds the `google-chrome.exe` payload (the workspace-root copy,
//! baked in at build time with `include_bytes!` — build the main binary
//! and copy it to the workspace root before building this one), copies
//! it to `%LOCALAPPDATA%\RustChrome\google-chrome.exe`, and runs the
//! payload's `--install` so the all-users Start Menu "Google Chrome"
//! shortcut launches the installed copy (the original shortcut is backed
//! up by the payload). Rewriting the all-users shortcut needs elevation,
//! so the setup relaunches itself with `runas` when not already elevated.
//!
//! `--uninstall` runs the payload's `--restore` (original shortcut back)
//! and removes the installed payload; profile data under
//! `%LOCALAPPDATA%\RustChrome\` is kept. `--quiet` suppresses dialogs;
//! `--no-launch` skips starting the browser after install.

use std::path::PathBuf;
use std::process::Command;

const PAYLOAD: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/google-chrome.exe"));
const DEST_NAME: &str = "google-chrome.exe";

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let uninstall = args.iter().any(|a| a == "--uninstall");
    let quiet = args.iter().any(|a| a == "--quiet" || a == "-q");
    let no_launch = args.iter().any(|a| a == "--no-launch");

    if PAYLOAD.is_empty() {
        fail(quiet, "Setup payload is empty — this Setup.exe was built without an embedded google-chrome.exe.");
        return 1;
    }

    if !is_elevated() && std::env::var("RUSTCHROME_SETUP_NO_ELEVATE").is_err() {
        return match relaunch_elevated(&args) {
            Ok(()) => 0,
            Err(e) => {
                fail(quiet, &format!("Elevation was cancelled or failed ({e}).\n\nThe Start Menu shortcut lives in an all-users folder and needs administrator rights to change."));
                1
            }
        };
    }

    match do_work(uninstall, quiet, no_launch) {
        Ok(()) => 0,
        Err(e) => {
            fail(quiet, &e);
            1
        }
    }
}

fn install_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("RustChrome")
}

fn stop_running() {
    // Our browser is the only process image named google-chrome.exe
    // (real Chrome is chrome.exe), so this cannot kill real Chrome.
    let _ = Command::new("taskkill")
        .args(["/F", "/IM", DEST_NAME])
        .output();
    std::thread::sleep(std::time::Duration::from_millis(400));
}

/// Manual upgrade swaps leave `google-chrome*.old-<version>` backups
/// next to the payload; dozens of releases accumulated ~180MB of
/// stale executables. Keep only the three newest, delete the rest.
fn prune_old_backups(dir: &PathBuf) {
    let mut backups: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("google-chrome") && name.contains(".old-") {
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            backups.push((modified, entry.path()));
        }
    }
    backups.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in backups.into_iter().skip(3) {
        let _ = std::fs::remove_file(path);
    }
}

fn run_payload(exe: &PathBuf, arg: &str) -> Result<(), String> {
    let status = Command::new(exe)
        .arg(arg)
        .status()
        .map_err(|e| format!("failed to run {} {arg}: {e}", exe.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "{} {arg} failed with exit code {:?}.",
            exe.display(),
            status.code()
        ))
    }
}

fn do_work(uninstall: bool, quiet: bool, no_launch: bool) -> Result<(), String> {
    let dir = install_dir();
    let dest_exe = dir.join(DEST_NAME);

    stop_running();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    std::fs::write(&dest_exe, PAYLOAD)
        .map_err(|e| format!("cannot write {}: {e}", dest_exe.display()))?;

    if uninstall {
        run_payload(&dest_exe, "--restore")?;
        let _ = std::fs::remove_file(&dest_exe);
        success(
            quiet,
            &format!(
                "Google Chrome Rust uninstalled.\n\nThe original Google Chrome Start Menu shortcut has been restored.\n\nYour Google Chrome Rust data (profiles/cache/settings) was kept in:\n{}",
                dir.display()
            ),
        );
        return Ok(());
    }

    prune_old_backups(&dir);

    run_payload(&dest_exe, "--install")?;

    if !no_launch {
        let _ = Command::new(&dest_exe).spawn();
    }
    success(
        quiet,
        &format!(
            "Google Chrome Rust installed successfully.\n\nInstalled to:\n{}\n\nThe Start Menu \"Google Chrome\" shortcut now launches Google Chrome Rust (the original shortcut was backed up next to the shortcut as Google Chrome.lnk.original.bak).\n\nStart it anytime from the Start Menu as \"Google Chrome\".",
            dest_exe.display()
        ),
    );
    Ok(())
}

fn success(quiet: bool, msg: &str) {
    println!("{msg}");
    if !quiet {
        message_box(msg, "Google Chrome Rust Setup", false);
    }
}

fn fail(quiet: bool, msg: &str) {
    eprintln!("{msg}");
    if !quiet {
        message_box(msg, "Google Chrome Rust Setup — error", true);
    }
}

// ---------------------------------------------------------------------------
// Minimal Win32 FFI (no windows crate): elevation check, UAC relaunch,
// message dialogs.
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod ffi {
    use std::ffi::c_void;

    #[link(name = "advapi32")]
    extern "system" {
        pub fn OpenProcessToken(process: *mut c_void, desired_access: u32, token: *mut *mut c_void) -> i32;
        pub fn GetTokenInformation(token: *mut c_void, class: u32, out: *mut c_void, len: u32, retlen: *mut u32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetCurrentProcess() -> *mut c_void;
        pub fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        pub fn ShellExecuteW(hwnd: *mut c_void, verb: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> usize;
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn MessageBoxW(hwnd: *mut c_void, text: *const u16, caption: *const u16, typ: u32) -> i32;
    }

    pub fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[repr(C)]
    struct TokenElevation {
        token_is_elevated: u32,
    }

    pub fn is_elevated() -> bool {
        unsafe {
            let mut token: *mut c_void = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), 0x0008 /* TOKEN_QUERY */, &mut token) == 0 {
                return false;
            }
            let mut elevation = TokenElevation { token_is_elevated: 0 };
            let mut retlen: u32 = 0;
            let ok = GetTokenInformation(
                token,
                20, /* TokenElevation */
                &mut elevation as *mut _ as *mut c_void,
                std::mem::size_of::<TokenElevation>() as u32,
                &mut retlen,
            );
            CloseHandle(token);
            ok != 0 && elevation.token_is_elevated != 0
        }
    }

    pub fn relaunch_elevated(args: &[String]) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let params: Vec<String> = args
            .iter()
            .map(|a| {
                if a.contains(' ') || a.contains('"') {
                    format!("\"{}\"", a.replace('"', "\\\""))
                } else {
                    a.clone()
                }
            })
            .collect();
        let params = params.join(" ");
        let verb = wide("runas");
        let file = wide(&exe.to_string_lossy());
        let params_w = wide(&params);
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                params_w.as_ptr(),
                std::ptr::null(),
                1, /* SW_SHOWNORMAL */
            )
        };
        if result <= 32 {
            Err(format!("ShellExecute runas returned {result}"))
        } else {
            Ok(())
        }
    }

    pub fn message_box(text: &str, caption: &str, error: bool) {
        let text_w = wide(text);
        let caption_w = wide(caption);
        unsafe {
            // MB_OK | MB_ICONERROR (0x10) / MB_ICONINFORMATION (0x40)
            let typ = if error { 0x10 } else { 0x40 };
            MessageBoxW(
                std::ptr::null_mut(),
                text_w.as_ptr(),
                caption_w.as_ptr(),
                typ,
            );
        };
    }
}

#[cfg(windows)]
fn is_elevated() -> bool {
    ffi::is_elevated()
}

#[cfg(not(windows))]
fn is_elevated() -> bool {
    false
}

#[cfg(windows)]
fn relaunch_elevated(args: &[String]) -> Result<(), String> {
    ffi::relaunch_elevated(args)
}

#[cfg(not(windows))]
fn relaunch_elevated(_args: &[String]) -> Result<(), String> {
    Err("elevation is only available on Windows".to_string())
}

#[cfg(windows)]
fn message_box(text: &str, caption: &str, error: bool) {
    ffi::message_box(text, caption, error)
}

#[cfg(not(windows))]
fn message_box(_text: &str, _caption: &str, _error: bool) {}
