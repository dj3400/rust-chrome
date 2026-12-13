//! Windows Shell Link creation through COM (`IShellLinkW` + `IPersistFile`),
//! declared by hand over FFI so the project needs no `windows` crate.
//!
//! Why not just write the .lnk bytes ourselves (see `lnk.rs`)? A shortcut
//! the shell can *resolve and launch* needs a `LinkTargetIDList`, and
//! `WScript.Shell` likewise reports `TargetPath` from it. Letting the shell
//! build the link — `SHParseDisplayName` for the target PIDL, `SetIDList`,
//! then the remaining setters, then `IPersistFile::Save` — produces exactly
//! the kind of file Explorer itself writes (IDList, LinkInfo and a computed
//! relative path included), which is what the original Chrome shortcut is.

use crate::lnk::ShellLink;
use std::path::Path;

#[cfg(not(windows))]
pub fn write(_path: &Path, _link: &ShellLink) -> Result<(), String> {
    Err("COM Shell Link creation is only available on Windows".to_string())
}

#[cfg(windows)]
pub fn write(path: &Path, link: &ShellLink) -> Result<(), String> {
    imp::write(path, link)
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::path::PathBuf;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_SHELL_LINK: Guid = Guid {
        data1: 0x0002_1401,
        data2: 0,
        data3: 0,
        data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
    };
    const IID_I_SHELL_LINK_W: Guid = Guid {
        data1: 0x0002_14F9,
        data2: 0,
        data3: 0,
        data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
    };
    const IID_I_PERSIST_FILE: Guid = Guid {
        data1: 0x0000_010B,
        data2: 0,
        data3: 0,
        data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
    };
    const CLSCTX_INPROC_SERVER: u32 = 1;
    const COINIT_APARTMENTTHREADED: u32 = 2;

    type QueryInterfaceFn =
        unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
    type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
    type SetIdListFn = unsafe extern "system" fn(*mut c_void, *const c_void) -> i32;
    type SetStringFn = unsafe extern "system" fn(*mut c_void, *const u16) -> i32;
    type SetShowCmdFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;
    type SetIconLocationFn = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32;
    type SetRelativePathFn = unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32;
    type SaveFn = unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32;

    /// Vtable layout of IShellLinkW as defined by MIDL in ShObjIdl_core.h:
    /// it inherits IUnknown only (IPersistFile is a separate interface on
    /// the same object, reached via QueryInterface — see PersistVtbl).
    /// Only the slots we call are typed; the rest are pointer-sized
    /// placeholders. Verified against the Windows SDK header.
    #[repr(C)]
    struct Vtbl {
        query_interface: QueryInterfaceFn, // 0 (IUnknown)
        add_ref: usize,                    // 1
        release: ReleaseFn,                // 2
        get_path: usize,                   // 3 (IShellLinkW)
        get_id_list: usize,                // 4
        set_id_list: SetIdListFn,          // 5
        get_description: usize,            // 6
        set_description: SetStringFn,      // 7
        get_working_directory: usize,      // 8
        set_working_directory: SetStringFn, // 9
        get_arguments: usize,              // 10
        set_arguments: SetStringFn,        // 11
        get_hotkey: usize,                 // 12
        set_hotkey: usize,                 // 13
        get_show_cmd: usize,               // 14
        set_show_cmd: SetShowCmdFn,        // 15
        get_icon_location: usize,          // 16
        set_icon_location: SetIconLocationFn, // 17
        set_relative_path: SetRelativePathFn, // 18
        resolve: usize,                    // 19
        set_path: SetStringFn,             // 20
    }

    /// IPersistFile vtable: IUnknown, then IPersist::GetClassID, then
    /// IsDirty / Load / Save / SaveCompleted / GetCurFile.
    #[repr(C)]
    struct PersistVtbl {
        query_interface: QueryInterfaceFn, // 0
        add_ref: usize,                    // 1
        release: ReleaseFn,                // 2
        get_class_id: usize,               // 3 (IPersist)
        is_dirty: usize,                   // 4 (IPersistFile)
        load: usize,                       // 5
        save: SaveFn,                      // 6
        save_completed: usize,             // 7
        get_cur_file: usize,               // 8
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unouter: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
        fn CoTaskMemFree(pv: *mut c_void);
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHParseDisplayName(
            psz_name: *const u16,
            pbc: *mut c_void,
            ppidl: *mut *mut c_void,
            sfgao_in: u32,
            psfgao_out: *mut u32,
        ) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn check(hr: i32, what: &str) -> Result<(), String> {
        if hr < 0 {
            Err(format!("{what} failed: HRESULT 0x{:08X}", hr as u32))
        } else {
            Ok(())
        }
    }

    // The vtable is owned by the COM server module and outlives any
    // instance, hence 'static.
    fn vtbl_of(obj: *mut c_void) -> &'static Vtbl {
        unsafe { &*(*(obj as *const *const Vtbl)) }
    }
    fn persist_vtbl_of(obj: *mut c_void) -> &'static PersistVtbl {
        unsafe { &*(*(obj as *const *const PersistVtbl)) }
    }

    struct ComObj(*mut c_void);
    impl Drop for ComObj {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = (vtbl_of(self.0).release)(self.0);
                }
            }
        }
    }

    struct PersistObj(*mut c_void);
    impl Drop for PersistObj {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = (persist_vtbl_of(self.0).release)(self.0);
                }
            }
        }
    }

    fn absolute(path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join(path)
        }
    }

    pub fn write(path: &Path, link: &ShellLink) -> Result<(), String> {
        unsafe {
            // S_OK (0) / S_FALSE (1): we stacked an init and must uninit.
            // A negative return such as RPC_E_CHANGED_MODE means COM is
            // already initialised another way; proceed without uninit.
            let init_hr = CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED);
            let did_init = init_hr >= 0;
            let result = write_inner(path, link);
            if did_init {
                CoUninitialize();
            }
            result
        }
    }

    fn write_inner(path: &Path, link: &ShellLink) -> Result<(), String> {
        unsafe {
            // PIDL for the target path.
            let target_w = wide(&link.target_path);
            let mut pidl: *mut c_void = std::ptr::null_mut();
            check(
                SHParseDisplayName(target_w.as_ptr(), std::ptr::null_mut(), &mut pidl, 0, std::ptr::null_mut()),
                "SHParseDisplayName",
            )?;

            // IShellLinkW instance.
            let mut raw: *mut c_void = std::ptr::null_mut();
            let create_hr = CoCreateInstance(
                &CLSID_SHELL_LINK,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_I_SHELL_LINK_W,
                &mut raw,
            );
            if let Err(e) = check(create_hr, "CoCreateInstance(ShellLink)").and_then(|_| {
                if raw.is_null() {
                    Err("CoCreateInstance(ShellLink) returned a null pointer".to_string())
                } else {
                    Ok(())
                }
            }) {
                CoTaskMemFree(pidl);
                return Err(e);
            }
            let obj = ComObj(raw);
            let vt = vtbl_of(obj.0);
            let this = obj.0;

            // SetPath (slot 20) records the target file path; SetIDList
            // (slot 5) records the PIDL. Doing both matches what the
            // shell itself does and guarantees a resolvable IDList.
            let _ = (vt.set_path)(this, target_w.as_ptr());
            let set_idlist_hr = (vt.set_id_list)(this, pidl);
            CoTaskMemFree(pidl); // SetIDList copies the PIDL.
            check(set_idlist_hr, "IShellLinkW::SetIDList")?;

            // Hold every wide string in a named binding for the whole
            // sequence: a raw pointer taken from a temporary Vec must not
            // outlive the Vec, and the innermost call is exactly where
            // that lifetime is easiest to get subtly wrong.
            let description_w = link.description.as_deref().map(wide);
            let working_dir_w = link.working_directory.as_deref().map(wide);
            let arguments_w = link.arguments.as_deref().map(wide);
            let icon_w = link.icon_location.as_deref().map(wide);
            let relative_w = link.relative_path.as_deref().map(wide);

            if let Some(d) = &description_w {
                check((vt.set_description)(this, d.as_ptr()), "SetDescription")?;
            }
            if let Some(w) = &working_dir_w {
                check((vt.set_working_directory)(this, w.as_ptr()), "SetWorkingDirectory")?;
            }
            if let Some(a) = &arguments_w {
                check((vt.set_arguments)(this, a.as_ptr()), "SetArguments")?;
            }
            check(
                (vt.set_show_cmd)(this, link.show_command as i32),
                "SetShowCmd",
            )?;
            if let Some(icon) = &icon_w {
                check(
                    (vt.set_icon_location)(this, icon.as_ptr(), link.icon_index),
                    "SetIconLocation",
                )?;
            }
            if let Some(rel) = &relative_w {
                check((vt.set_relative_path)(this, rel.as_ptr(), 0), "SetRelativePath")?;
            }

            // IPersistFile is a separate interface on the same object:
            // reach it by QueryInterface, then Save through its vtable
            // (slot 6 there). Save overwrites in place when it can. In
            // %ProgramData%\...\Programs an unprivileged user has
            // Create/Delete rights on the folder but not necessarily
            // write access to the existing (admin-owned) file, so remove
            // first and let Save create the new one. Best effort only.
            let mut pf_raw: *mut c_void = std::ptr::null_mut();
            check(
                (vt.query_interface)(this, &IID_I_PERSIST_FILE, &mut pf_raw),
                "QueryInterface(IPersistFile)",
            )?;
            let persist = PersistObj(pf_raw);
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
            let save_path = absolute(path);
            let save_w = wide(&save_path.to_string_lossy());
            check(
                (persist_vtbl_of(persist.0).save)(persist.0, save_w.as_ptr(), 1),
                "IPersistFile::Save",
            )?;
            Ok(())
        }
    }
}
