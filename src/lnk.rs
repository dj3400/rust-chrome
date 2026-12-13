//! Minimal reader — and a pure-Rust fallback writer — for Windows Shell
//! Link (.lnk) files, MS-SHLINK.
//!
//! The reader is what `--verify` uses, on files Explorer, Chrome's
//! installer, or this program wrote. The writer is implemented from the
//! published layout so the format itself is documented and unit-tested in
//! code without external crates; note, however, that a LinkInfo-only file
//! with no `LinkTargetIDList` is not resolvable by the shell (verified:
//! `ShellExecute` fails and `WScript.Shell` reports an empty TargetPath),
//! which is why real installs on Windows go through `com_link.rs` and let
//! the shell generate a complete link:
//!
//! * 76-byte header (`LinkSize`, the Shell Link CLSID, `LinkFlags`, FILETIMEs,
//!   file size, icon index, show command, ...)
//! * optional `LinkTargetIDList` (we never write one; the reader skips it)
//! * `LinkInfo` with a local `VolumeID` + ANSI `LocalBasePath` and an empty
//!   `CommonPathSuffix` — the same shape `Google Chrome.lnk` itself uses
//!   (`LinkInfoHeaderSize` = 28, `VolumeIDSize` = 17, label offset 16).
//! * counted (not NUL-terminated) `StringData` in the fixed order
//!   Name, RelativePath, WorkingDir, Arguments, IconLocation. Strings are
//!   UTF-16LE when `IsUnicode` is set, ANSI otherwise.
//! * `ExtraData`, terminated here with a zero `BlockSize`.

use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const FLAG_HAS_LINK_INFO: u32 = 0x0000_0002;
pub const FLAG_HAS_NAME: u32 = 0x0000_0004;
pub const FLAG_HAS_RELATIVE_PATH: u32 = 0x0000_0008;
pub const FLAG_HAS_WORKING_DIR: u32 = 0x0000_0010;
pub const FLAG_HAS_ARGUMENTS: u32 = 0x0000_0020;
pub const FLAG_HAS_ICON_LOCATION: u32 = 0x0000_0040;
pub const FLAG_IS_UNICODE: u32 = 0x0000_0080;
pub const FLAG_HAS_LINK_TARGET_ID_LIST: u32 = 0x0000_0001;

const HEADER_SIZE: u32 = 76;
const LINK_INFO_HEADER_SIZE: u32 = 28;
const VOLUME_ID_SIZE: u32 = 17;
const VOLUME_LABEL_OFFSET: u32 = 16;
const DRIVE_TYPE_FIXED: u32 = 3;
const FILE_ATTRIBUTE_ARCHIVE: u32 = 0x20;
const SHOW_COMMAND_NORMAL: u32 = 1;

/// CLSID {00021401-0000-0000-C00A-0000-000000000046} as stored in the file.
const LINK_CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellLink {
    pub target_path: String,
    pub description: Option<String>,
    pub relative_path: Option<String>,
    pub working_directory: Option<String>,
    pub arguments: Option<String>,
    pub icon_location: Option<String>,
    pub icon_index: i32,
    pub show_command: u32,
}

impl ShellLink {
    pub fn new(target_path: impl Into<String>) -> Self {
        Self {
            target_path: target_path.into(),
            description: None,
            relative_path: None,
            working_directory: None,
            arguments: None,
            icon_location: None,
            icon_index: 0,
            show_command: SHOW_COMMAND_NORMAL,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedLink {
    pub target_path: String,
    pub description: Option<String>,
    pub relative_path: Option<String>,
    pub working_directory: Option<String>,
    pub arguments: Option<String>,
    pub icon_location: Option<String>,
    pub icon_index: i32,
    pub show_command: u32,
}

fn put_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// Windows FILETIME (100-ns intervals since 1601-01-01) for "now".
fn filetime_now() -> u64 {
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600; // 1601 -> 1970
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() + EPOCH_DIFF_SECS) * 10_000_000 + u64::from(d.subsec_nanos() / 100),
        Err(_) => 0,
    }
}

fn check_counted_string(what: &str, s: &str) -> Result<(), String> {
    if s.contains('\0') {
        return Err(format!("{what} must not contain a NUL character"));
    }
    if s.encode_utf16().count() > u16::MAX as usize {
        return Err(format!("{what} is too long for a Shell Link string"));
    }
    Ok(())
}

fn put_counted_unicode(out: &mut Vec<u8>, s: &str) {
    let units: Vec<u16> = s.encode_utf16().collect();
    put_u16(out, units.len() as u16);
    for u in units {
        put_u16(out, u);
    }
}

/// Normalise `/` to `\` and validate that `target` is an absolute, local,
/// ASCII Windows path — the only kind the 28-byte LinkInfo header we write
/// (ANSI `LocalBasePath`) can represent. All paths involved here
/// (`C:\Program Files\...`, this project, `%ProgramData%\...`) qualify.
fn normalize_local_target(target: &str) -> Result<String, String> {
    let target = target.replace('/', "\\");
    let b = target.as_bytes();
    let absolute = b.len() >= 3 && b[1] == b':' && b[2] == b'\\';
    if !absolute {
        return Err(format!(
            "target path must be an absolute local Windows path (e.g. C:\\...), got: {target:?}"
        ));
    }
    if !target.is_ascii() || target.contains('\0') {
        return Err(format!(
            "target path must be ASCII without NUL characters: {target:?}"
        ));
    }
    Ok(target)
}

/// Build the complete `.lnk` byte image. `filetime` and `target_file_size`
/// are parameters (instead of being probed here) so the output is fully
/// deterministic and unit-testable.
pub fn build(
    link: &ShellLink,
    filetime: u64,
    target_file_size: u32,
) -> Result<Vec<u8>, String> {
    let target = normalize_local_target(&link.target_path)?;
    for (what, value) in [
        ("description", &link.description),
        ("relative_path", &link.relative_path),
        ("working_directory", &link.working_directory),
        ("arguments", &link.arguments),
        ("icon_location", &link.icon_location),
    ] {
        if let Some(s) = value {
            check_counted_string(what, s)?;
        }
    }

    let mut flags = FLAG_HAS_LINK_INFO | FLAG_IS_UNICODE;
    if link.description.is_some() {
        flags |= FLAG_HAS_NAME;
    }
    if link.relative_path.is_some() {
        flags |= FLAG_HAS_RELATIVE_PATH;
    }
    if link.working_directory.is_some() {
        flags |= FLAG_HAS_WORKING_DIR;
    }
    if link.arguments.is_some() {
        flags |= FLAG_HAS_ARGUMENTS;
    }
    if link.icon_location.is_some() {
        flags |= FLAG_HAS_ICON_LOCATION;
    }

    let mut out: Vec<u8> = Vec::with_capacity(76 + 128 + target.len());

    // ---- Header (76 bytes) -------------------------------------------------
    put_u32(&mut out, HEADER_SIZE);
    out.extend_from_slice(&LINK_CLSID);
    put_u32(&mut out, flags);
    put_u32(&mut out, FILE_ATTRIBUTE_ARCHIVE);
    put_u64(&mut out, filetime); // CreationTime
    put_u64(&mut out, filetime); // AccessTime
    put_u64(&mut out, filetime); // WriteTime
    put_u32(&mut out, target_file_size);
    put_u32(&mut out, link.icon_index as u32);
    put_u32(&mut out, link.show_command);
    put_u16(&mut out, 0); // HotKey
    put_u16(&mut out, 0); // Reserved1
    put_u32(&mut out, 0); // Reserved2
    put_u32(&mut out, 0); // Reserved3
    debug_assert_eq!(out.len(), HEADER_SIZE as usize);

    // ---- LinkInfo ----------------------------------------------------------
    // VolumeID: 4 header DWORDs + an empty ANSI label (one NUL byte) = 17.
    let volume_id_offset = LINK_INFO_HEADER_SIZE;
    let local_base_path_offset = volume_id_offset + VOLUME_ID_SIZE;
    let common_path_suffix_offset = local_base_path_offset + target.len() as u32 + 1;
    let link_info_size = common_path_suffix_offset + 1; // empty suffix: one NUL

    let mut info: Vec<u8> = Vec::with_capacity(link_info_size as usize);
    put_u32(&mut info, link_info_size);
    put_u32(&mut info, LINK_INFO_HEADER_SIZE);
    put_u32(&mut info, 1); // LinkInfoFlags: VolumeIDAndLocalBasePath
    put_u32(&mut info, volume_id_offset);
    put_u32(&mut info, local_base_path_offset);
    put_u32(&mut info, 0); // CommonNetworkRelativeLinkOffset
    put_u32(&mut info, common_path_suffix_offset);
    debug_assert_eq!(info.len(), LINK_INFO_HEADER_SIZE as usize);
    // VolumeID
    put_u32(&mut info, VOLUME_ID_SIZE);
    put_u32(&mut info, DRIVE_TYPE_FIXED);
    put_u32(&mut info, 0); // DriveSerialNumber (shell does not require it)
    put_u32(&mut info, VOLUME_LABEL_OFFSET);
    info.push(0); // empty VolumeLabel
    debug_assert_eq!(info.len(), local_base_path_offset as usize);
    // LocalBasePath (ANSI, NUL-terminated) + empty CommonPathSuffix
    info.extend_from_slice(target.as_bytes());
    info.push(0);
    info.push(0);
    debug_assert_eq!(info.len(), link_info_size as usize);
    out.extend_from_slice(&info);

    // ---- StringData (counted UTF-16LE, fixed order) ------------------------
    if let Some(s) = &link.description {
        put_counted_unicode(&mut out, s);
    }
    if let Some(s) = &link.relative_path {
        put_counted_unicode(&mut out, s);
    }
    if let Some(s) = &link.working_directory {
        put_counted_unicode(&mut out, s);
    }
    if let Some(s) = &link.arguments {
        put_counted_unicode(&mut out, s);
    }
    if let Some(s) = &link.icon_location {
        put_counted_unicode(&mut out, s);
    }

    // ---- ExtraData terminator ----------------------------------------------
    put_u32(&mut out, 0);
    Ok(out)
}

/// Build with "now" as the timestamp and the target file's real size.
fn build_for_target(link: &ShellLink) -> io::Result<Vec<u8>> {
    let target = link.target_path.replace('/', "\\");
    let size = fs::metadata(&target).map(|m| m.len() as u32).unwrap_or(0);
    build(link, filetime_now(), size)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

/// Write via a sibling temp file + rename, so replacing
/// `%ProgramData%\...\Google Chrome.lnk` only needs Create/Delete rights in
/// the folder (which unprivileged users have there) rather than write access
/// to the existing file.
pub fn write_atomic(path: &Path, link: &ShellLink) -> io::Result<()> {
    let bytes = build_for_target(link)?;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("link.lnk");
    let tmp = dir.join(format!(".{file_name}.tmp{}", std::process::id()));

    fs::write(&tmp, &bytes)?;
    // Windows' rename refuses to replace an existing destination through the
    // plain MoveFile API Rust std uses first; remove-then-rename is the
    // reliable replace there (callers may have taken a backup beforehand).
    #[cfg(windows)]
    if path.exists() {
        if let Err(e) = fs::remove_file(path) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    }
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

pub fn read_and_parse(path: &Path) -> io::Result<ParsedLink> {
    let bytes = fs::read(path)?;
    parse(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn u16_at(b: &[u8], off: usize) -> Result<u16, String> {
    b.get(off..off + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| format!("unexpected end of file at offset {off}"))
}
fn u32_at(b: &[u8], off: usize) -> Result<u32, String> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| format!("unexpected end of file at offset {off}"))
}

/// Read a NUL-terminated ANSI string starting at `off`.
fn ansi_at(b: &[u8], off: usize) -> Result<String, String> {
    let end = b[off..]
        .iter()
        .position(|&c| c == 0)
        .map(|p| off + p)
        .ok_or_else(|| format!("unterminated ANSI string at offset {off}"))?;
    Ok(String::from_utf8_lossy(&b[off..end]).into_owned())
}

/// Read a NUL-terminated UTF-16LE string starting at `off` (byte offset).
fn unicode_at(b: &[u8], off: usize) -> Result<String, String> {
    let mut units = Vec::new();
    let mut i = off;
    loop {
        let u = u16_at(b, i)?;
        if u == 0 {
            break;
        }
        units.push(u);
        i += 2;
    }
    Ok(String::from_utf16_lossy(&units))
}

/// Read a counted StringData value starting at `off`; returns (text, next).
fn counted_at(b: &[u8], off: usize, unicode: bool) -> Result<(String, usize), String> {
    let count = u16_at(b, off)? as usize;
    let start = off + 2;
    if unicode {
        let end = start + count * 2;
        let raw = b
            .get(start..end)
            .ok_or_else(|| format!("unexpected end of file at offset {start}"))?;
        let units: Vec<u16> = raw
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Ok((String::from_utf16_lossy(&units), end))
    } else {
        let end = start + count;
        let raw = b
            .get(start..end)
            .ok_or_else(|| format!("unexpected end of file at offset {start}"))?;
        Ok((String::from_utf8_lossy(raw).into_owned(), end))
    }
}

/// Parse a Shell Link image. Handles both files we write (no IDList,
/// 28-byte LinkInfo) and files Explorer/Chrome installers write (IDList
/// present, relative path, ExtraData blocks, ...).
pub fn parse(b: &[u8]) -> Result<ParsedLink, String> {
    if b.len() < HEADER_SIZE as usize {
        return Err(format!("file too short ({} bytes)", b.len()));
    }
    if u32_at(b, 0)? != HEADER_SIZE {
        return Err("missing Shell Link header (LinkSize != 0x4C)".to_string());
    }
    if &b[4..20] != LINK_CLSID {
        return Err("missing Shell Link CLSID".to_string());
    }
    let flags = u32_at(b, 20)?;
    let unicode = flags & FLAG_IS_UNICODE != 0;
    let mut parsed = ParsedLink {
        icon_index: u32_at(b, 56)? as i32,
        show_command: u32_at(b, 60)?,
        ..Default::default()
    };

    let mut off = HEADER_SIZE as usize;

    if flags & FLAG_HAS_LINK_TARGET_ID_LIST != 0 {
        let size = u16_at(b, off)? as usize;
        off += 2 + size;
    }

    if flags & FLAG_HAS_LINK_INFO != 0 {
        let info_start = off;
        let info_size = u32_at(b, off)? as usize;
        let header_size = u32_at(b, off + 4)?;
        if header_size < LINK_INFO_HEADER_SIZE {
            return Err(format!("LinkInfoHeaderSize {header_size} < 28"));
        }
        let info_flags = u32_at(b, off + 8)?;
        let local_base_off = u32_at(b, off + 16)? as usize;
        if info_flags & 1 != 0 && local_base_off != 0 {
            parsed.target_path = ansi_at(b, info_start + local_base_off)?;
            // Vista+ header (>= 36 bytes) may carry a Unicode LocalBasePath.
            if header_size >= 36 {
                let uni_off = u32_at(b, info_start + 28)? as usize;
                if uni_off != 0 {
                    parsed.target_path = unicode_at(b, info_start + uni_off)?;
                }
            }
        }
        off = info_start + info_size;
    }

    // StringData, fixed order.
    let fields: [(u32, &mut Option<String>); 5] = [
        (FLAG_HAS_NAME, &mut parsed.description),
        (FLAG_HAS_RELATIVE_PATH, &mut parsed.relative_path),
        (FLAG_HAS_WORKING_DIR, &mut parsed.working_directory),
        (FLAG_HAS_ARGUMENTS, &mut parsed.arguments),
        (FLAG_HAS_ICON_LOCATION, &mut parsed.icon_location),
    ];
    for (bit, slot) in fields {
        if flags & bit != 0 {
            let (text, next) = counted_at(b, off, unicode)?;
            *slot = Some(text);
            off = next;
        }
    }
    let _ = off; // ExtraData is not needed to resolve the shortcut.
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ShellLink {
        let mut link = ShellLink::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe");
        link.description = Some("Access the Internet".to_string());
        link.working_directory = Some(r"C:\Program Files\Google\Chrome\Application".to_string());
        link.arguments = Some("--source-shortcut-location=start-menu".to_string());
        link.icon_location = Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_string());
        link
    }

    #[test]
    fn roundtrip_matches_original_chrome_shortcut_fields() {
        let link = sample();
        let bytes = build(&link, 132_000_000_000_000_000, 4_264_600).unwrap();

        assert_eq!(u32_at(&bytes, 0).unwrap(), 76);
        assert_eq!(&bytes[4..20], LINK_CLSID);
        assert_eq!(
            u32_at(&bytes, 20).unwrap(),
            FLAG_HAS_LINK_INFO
                | FLAG_HAS_NAME
                | FLAG_HAS_WORKING_DIR
                | FLAG_HAS_ARGUMENTS
                | FLAG_HAS_ICON_LOCATION
                | FLAG_IS_UNICODE
        );

        let parsed = parse(&bytes).unwrap();
        assert_eq!(parsed.target_path, link.target_path);
        assert_eq!(parsed.description.as_deref(), Some("Access the Internet"));
        assert_eq!(parsed.working_directory, link.working_directory);
        assert_eq!(parsed.arguments, link.arguments);
        assert_eq!(parsed.icon_location, link.icon_location);
        assert_eq!(parsed.relative_path, None);
        assert_eq!(parsed.icon_index, 0);
        assert_eq!(parsed.show_command, 1);
    }

    #[test]
    fn unicode_description_roundtrips() {
        let mut link = sample();
        link.description = Some("Access the Internet — google-chrome".to_string());
        let bytes = build(&link, 0, 0).unwrap();
        let parsed = parse(&bytes).unwrap();
        assert_eq!(parsed.description, link.description);
    }

    #[test]
    fn rejects_relative_and_non_ascii_targets() {
        let mut link = sample();
        link.target_path = "chrome.exe".to_string();
        assert!(build(&link, 0, 0).is_err());
        link.target_path = "C:\\Users\\jörg\\chrome.exe".to_string();
        assert!(build(&link, 0, 0).is_err());
    }

    #[test]
    fn parses_shortcut_with_id_list_skipped() {
        // Hand-build: header (IDList flag) + fake IDList + a link written by
        // build(), spliced in, to prove parse() skips the IDList correctly.
        let body = build(&sample(), 0, 0).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&body[..76]);
        let flags = u32_at(&body, 20).unwrap() | FLAG_HAS_LINK_TARGET_ID_LIST;
        bytes[20..24].copy_from_slice(&flags.to_le_bytes());
        let fake_id_list = [0xDE_u8, 0xAD, 0xBE, 0xEF];
        bytes.extend_from_slice(&(fake_id_list.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&fake_id_list);
        bytes.extend_from_slice(&body[76..]);

        let parsed = parse(&bytes).unwrap();
        assert_eq!(parsed.target_path, sample().target_path);
        assert_eq!(parsed.arguments, sample().arguments);
    }
}
