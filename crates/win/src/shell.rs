//! Windows shell verbs, `IDataObject` construction, change notifications, and default app lookup.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, IDataObject,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ASSOCF_NONE, ASSOCSTR_EXECUTABLE, AssocQueryStringW, ILFindLastID, ILFree, IShellFolder,
    OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OAIF_REGISTER_EXT, OPENASINFO, SEE_MASK_INVOKEIDLIST,
    SHARD_PATHW, SHAddToRecentDocs, SHBindToParent, SHCNE_UPDATEDIR, SHCNF_PATHW, SHChangeNotify,
    SHOpenWithDialog, SHParseDisplayName, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, PWSTR};

use crate::icons::{BgraImage, ImageKind, fetch_shell_image};
use crate::sta;
use crate::wide::{from_wide, shell_name, wide};

/// Initialize COM STA on the current thread (idempotent).
pub fn ensure_com() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
}

/// Execute a shell verb (`"open"`, `"properties"`, `"runas"`, etc.) on `path`.
pub fn exec(path: &Path, verb: Option<&str>, params: Option<&str>) -> anyhow::Result<()> {
    ensure_com();
    let file_wide = shell_name(path);
    let verb_wide = verb.map(|v| wide(OsStr::new(v)));
    let params_wide = params.map(|p| wide(OsStr::new(p)));
    let dir_wide = path.parent().map(shell_name);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        lpVerb: verb_wide
            .as_ref()
            .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
        lpFile: PCWSTR(file_wide.as_ptr()),
        lpParameters: params_wide
            .as_ref()
            .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        lpDirectory: dir_wide
            .as_ref()
            .map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info)? };
    Ok(())
}

/// Record `path` in Windows' Recent items (`shell:Recent`, Explorer Home, Jump Lists, and
/// Open/Save dialogs). Skips virtual `shell:` paths and files inside the system temp folder.
pub fn add_to_recent(path: &Path) {
    if path.as_os_str().is_empty() || fe_core::VirtualLocation::from_path(path).is_some() {
        return;
    }
    let temp = std::env::temp_dir();
    if crate::fileops::name_inside(path, &temp) {
        return;
    }
    let w = shell_name(path);
    unsafe {
        SHAddToRecentDocs(SHARD_PATHW.0 as u32, Some(w.as_ptr() as *const _));
    }
}

/// Open a file or launch an executable via Windows `ShellExecuteExW` on the shell STA thread.
pub fn open_path(path: &Path) {
    let path_owned = path.to_path_buf();
    sta::run(move |_| {
        if exec(&path_owned, None, None).is_ok() {
            add_to_recent(&path_owned);
        }
    });
}

/// Open a file, passing its folder as a `NeighboringFilesQuery` (in the given sort order)
/// when the default handler is a Windows packaged media app (Photos, Media Player, Movies & TV),
/// falling back to `ShellExecuteExW` otherwise.
pub fn open_path_with_sort(path: &Path, sort_field: fe_core::SortField, ascending: bool) {
    let path_owned = path.to_path_buf();
    if crate::neighbours::opens_in_packaged_app(&path_owned) {
        let prop = crate::neighbours::sort_property(sort_field);
        std::thread::spawn(move || {
            match crate::neighbours::launch(&path_owned, prop, ascending) {
                Ok(()) => add_to_recent(&path_owned),
                Err(err) => {
                    log::warn!("neighbor launch failed ({err:#}); falling back to ShellExecuteExW");
                    sta::run(move |_| {
                        if exec(&path_owned, None, None).is_ok() {
                            add_to_recent(&path_owned);
                        }
                    });
                }
            }
        });
        return;
    }
    sta::run(move |_| {
        if exec(&path_owned, None, None).is_ok() {
            add_to_recent(&path_owned);
        }
    });
}

/// Launch an executable elevated via `"runas"` on the shell STA thread.
pub fn run_as_admin(path: &Path) {
    let path_owned = path.to_path_buf();
    sta::run(move |_| {
        let _ = exec(&path_owned, Some("runas"), None);
    });
}

/// Open the native Windows Properties sheet for `path` on the shell STA thread.
pub fn properties(path: &Path) {
    let path_owned = path.to_path_buf();
    sta::run(move |_| {
        let _ = exec(&path_owned, Some("properties"), None);
    });
}

/// Open the native Windows "Open with" chooser dialog (`SHOpenWithDialog`) on the shell STA thread.
pub fn open_with_dialog(owner: HWND, path: &Path) -> anyhow::Result<()> {
    ensure_com();
    let file = shell_name(path);
    let info = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC,
    };
    let hwnd = if owner.0.is_null() { None } else { Some(owner) };
    match unsafe { SHOpenWithDialog(hwnd, &info) } {
        Ok(()) => {
            add_to_recent(path);
            Ok(())
        }
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(()),
        Err(e) => {
            log::warn!("SHOpenWithDialog failed ({e}); falling back to openas verb");
            let res = exec(path, Some("openas"), None);
            if res.is_ok() {
                add_to_recent(path);
            }
            res
        }
    }
}

/// Open Windows Terminal (`wt.exe`) in `dir`, falling back to `pwsh.exe` or `powershell.exe`.
pub fn open_in_terminal(dir: &Path) -> anyhow::Result<()> {
    let dir_str = dir.to_string_lossy();
    let clean = dir_str
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| dir_str.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| dir_str.into_owned());

    if Command::new("wt.exe")
        .current_dir(&clean)
        .args(["-d", "."])
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    if Command::new("pwsh.exe")
        .current_dir(&clean)
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    Command::new("powershell.exe")
        .current_dir(&clean)
        .spawn()?;
    Ok(())
}

/// Notify Explorer and shell views that `dir` changed.
pub fn notify_updated(dir: &Path) {
    let w = shell_name(dir);
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEDIR,
            SHCNF_PATHW,
            Some(w.as_ptr() as *const _),
            None,
        );
    }
}

/// Build an `IDataObject` for `items` (all residing in the same parent folder) via
/// `IShellFolder::GetUIObjectOf`. Required by `IAssocHandler::Invoke` and OLE drag-and-drop.
pub fn data_object_for(items: &[PathBuf]) -> anyhow::Result<IDataObject> {
    ensure_com();
    anyhow::ensure!(!items.is_empty(), "data_object_for requires at least one item");

    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(items.len());
    for p in items {
        let w = shell_name(p);
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        if let Err(e) = unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) } {
            for prev in pidls {
                unsafe { ILFree(Some(prev)) };
            }
            return Err(e.into());
        }
        pidls.push(pidl);
    }

    let result = unsafe {
        let mut child0: *mut ITEMIDLIST = std::ptr::null_mut();
        let parent: IShellFolder = SHBindToParent(pidls[0], Some(&mut child0))?;
        let children: Vec<*const ITEMIDLIST> = pidls
            .iter()
            .map(|&p| ILFindLastID(p) as *const ITEMIDLIST)
            .collect();
        parent.GetUIObjectOf::<IDataObject>(HWND::default(), &children, None)
    };

    for p in pidls {
        unsafe { ILFree(Some(p)) };
    }
    Ok(result?)
}

/// Resolve the default associated executable path for a file extension (e.g. `".txt"`).
/// Returns `None` if no default program is associated.
pub fn default_app_executable(ext: &str) -> Option<PathBuf> {
    if !ext.starts_with('.') || ext.len() < 2 {
        return None;
    }
    let ext_w = wide(OsStr::new(ext));
    let mut len = 0u32;
    let hr = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            PCWSTR(ext_w.as_ptr()),
            PCWSTR::null(),
            None,
            &mut len,
        )
    };
    if hr.is_err() || len <= 1 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let hr = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            PCWSTR(ext_w.as_ptr()),
            PCWSTR::null(),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    if hr.is_err() {
        return None;
    }
    let exe = PathBuf::from(from_wide(&buf));
    exe.is_file().then_some(exe)
}

/// Fetch the icon of the default program associated with `path` at `size` px.
/// For `.exe` files, returns the executable's own icon; for other files, looks up the
/// default associated app and returns `None` if unassociated (so the UI draws a generic icon).
pub fn default_open_icon(path: &Path, size: u32) -> Option<BgraImage> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    if ext == "exe" {
        return fetch_shell_image(path, size, ImageKind::Icon);
    }
    let dot_ext = format!(".{ext}");
    let exe = default_app_executable(&dot_ext)?;
    fetch_shell_image(&exe, size, ImageKind::Icon)
}
