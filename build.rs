//! Build script: embed a Windows VERSIONINFO resource into the main
//! binary so Explorer / the taskbar / Task Manager show the product as
//! "Google Chrome Rust" (instead of deriving the name from the
//! `google-chrome.exe` filename).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Only the browser binary gets the product branding resource.
    let bin = env::var("CARGO_BIN_NAME").unwrap_or_default();
    if bin == "setup" {
        return;
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let mut parts = [0u32; 4];
    for (i, p) in version.split('.').take(4).enumerate() {
        parts[i] = p.parse().unwrap_or(0);
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("google-chrome-rust.rc");
    let res_path = out_dir.join("google-chrome-rust.res");
    let rc = format!(
        r#"1 VERSIONINFO
FILEVERSION {a},{b},{c},{d}
PRODUCTVERSION {a},{b},{c},{d}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "FileDescription", "Google Chrome Rust"
      VALUE "ProductName", "Google Chrome Rust"
      VALUE "InternalName", "google-chrome"
      VALUE "OriginalFilename", "google-chrome.exe"
      VALUE "FileVersion", "{ver}"
      VALUE "ProductVersion", "{ver}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        a = parts[0],
        b = parts[1],
        c = parts[2],
        d = parts[3],
        ver = version,
    );
    if fs::write(&rc_path, rc).is_err() {
        return;
    }
    let Some(rc_exe) = find_rc() else {
        println!("cargo:warning=rc.exe not found; skipping Windows version resource");
        return;
    };
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg={}", res_path.display());
        }
        _ => println!("cargo:warning=failed to compile Windows version resource"),
    }
}

fn find_rc() -> Option<PathBuf> {
    let pf86 = env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    let kits = Path::new(&pf86).join("Windows Kits").join("10").join("bin");
    let mut versions: Vec<PathBuf> = fs::read_dir(&kits)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions.reverse();
    for v in versions {
        for sub in ["x64", "x86", "arm64"] {
            let exe = v.join(sub).join("rc.exe");
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}
