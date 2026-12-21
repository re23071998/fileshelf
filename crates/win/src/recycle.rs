//! Windows Recycle Bin support via the Shell namespace (`FOLDERID_RecycleBinFolder`).
//! Blocking + COM: call off the UI thread.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Local, TimeZone};
use fe_core::{EntryKind, FileEntry, filetime_to_unix_ms};
use windows::Win32::Foundation::{HWND, PROPERTYKEY, S_OK};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::System::Variant::{
    PSTF_UTC, VARIANT, VariantToFileTime, VariantToStringAlloc, VariantToUInt64,
};
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    CMF_NORMAL, CMINVOKECOMMANDINFO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOLDERID_RecycleBinFolder, IContextMenu, IEnumIDList, IShellFolder, IShellFolder2,
    KF_FLAG_DEFAULT, SHBindToObject, SHCNE_UPDATEITEM, SHCNF_IDLIST, SHCONTF_FOLDERS,
    SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS, SHChangeNotify, SHCreateShellItemArray,
    SHEmptyRecycleBinW, SHGDN_FORPARSING, SHGDN_NORMAL, SHGDNF, SHGetKnownFolderIDList,
    SHQUERYRBINFO, SHQueryRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND,
    StrRetToBufW,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};
use windows::core::{GUID, Interface, PCSTR, PCWSTR, s};

use crate::fileops::new_op;
use crate::shell::ensure_com;
use crate::wide::from_wide;

/// One item in the Recycle Bin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleItem {
    /// Original file name as shown by Explorer.
    pub name: String,
    /// Folder the item was deleted from.
    pub original_location: String,
    /// Deletion time, Unix milliseconds (UTC); 0 when unknown.
    pub deleted_ms: i64,
    pub size: u64,
    /// Real location inside `$Recycle.Bin\<SID>\$R...`; also the key used by restore/delete.
    pub parsing_path: String,
    pub is_dir: bool,
}

// {9B174B33-40FF-11D2-A27E-00C04FC30871}: pid 2 = original location, pid 3 = date deleted.
const FMTID_DISPLACED: GUID = GUID::from_u128(0x9B174B33_40FF_11D2_A27E_00C04FC30871);
const PKEY_DELETED_FROM: PROPERTYKEY = PROPERTYKEY {
    fmtid: FMTID_DISPLACED,
    pid: 2,
};
const PKEY_DATE_DELETED: PROPERTYKEY = PROPERTYKEY {
    fmtid: FMTID_DISPLACED,
    pid: 3,
};
const PKEY_SIZE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xB725F130_47EF_101A_A5F1_02608C9EEBAC),
    pid: 12,
};

struct Pidl(*mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
        }
    }
}

fn key_of(path: &str) -> String {
    path.trim().to_ascii_lowercase()
}

fn bin_folder() -> anyhow::Result<IShellFolder2> {
    ensure_com();
    unsafe {
        let pidl = Pidl(SHGetKnownFolderIDList(
            &FOLDERID_RecycleBinFolder,
            KF_FLAG_DEFAULT.0 as u32,
            None,
        )?);
        Ok(SHBindToObject::<_, _, IShellFolder2>(None, pidl.0, None)?)
    }
}

fn for_each_item(
    folder: &IShellFolder2,
    mut f: impl FnMut(&IShellFolder2, *mut ITEMIDLIST),
) -> anyhow::Result<()> {
    unsafe {
        let mut en: Option<IEnumIDList> = None;
        let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0) as u32;
        let hr = folder.EnumObjects(HWND::default(), flags, &mut en);
        if hr != S_OK {
            hr.ok()?;
            return Ok(());
        }
        let Some(en) = en else {
            return Ok(());
        };
        loop {
            let mut item = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut fetched = 0u32;
            if en.Next(&mut item, Some(&mut fetched)) != S_OK || fetched == 0 {
                break;
            }
            let p = Pidl(item[0]);
            f(folder, p.0);
        }
    }
    Ok(())
}

fn display_name(folder: &IShellFolder2, pidl: *mut ITEMIDLIST, flags: SHGDNF) -> String {
    unsafe {
        let mut sr = STRRET::default();
        if folder
            .GetDisplayNameOf(pidl as *const _, flags, &mut sr)
            .is_err()
        {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        if StrRetToBufW(&mut sr, Some(pidl as *const _), &mut buf).is_ok() {
            from_wide(&buf)
        } else {
            String::new()
        }
    }
}

fn detail(folder: &IShellFolder2, pidl: *mut ITEMIDLIST, key: &PROPERTYKEY) -> Option<VARIANT> {
    unsafe { folder.GetDetailsEx(pidl as *const _, key).ok() }
}

fn read_item(folder: &IShellFolder2, pidl: *mut ITEMIDLIST) -> RecycleItem {
    let full = display_name(folder, pidl, SHGDN_NORMAL);
    let name = full.rsplit('\\').next().unwrap_or(&full).to_string();
    let parsing_path = display_name(folder, pidl, SHGDN_FORPARSING);
    let original_location = detail(folder, pidl, &PKEY_DELETED_FROM)
        .and_then(|v| unsafe { VariantToStringAlloc(&v).ok() })
        .map(|p| unsafe {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        })
        .unwrap_or_default();
    let deleted_ms = detail(folder, pidl, &PKEY_DATE_DELETED)
        .and_then(|v| unsafe { VariantToFileTime(&v, PSTF_UTC).ok() })
        .map(|ft| filetime_to_unix_ms(ft.dwLowDateTime, ft.dwHighDateTime))
        .unwrap_or(0);
    let size = detail(folder, pidl, &PKEY_SIZE)
        .and_then(|v| unsafe { VariantToUInt64(&v).ok() })
        .unwrap_or(0);

    let mut attrs: u32 = SFGAO_FOLDER.0 | SFGAO_STREAM.0;
    let shell_ok = unsafe { folder.GetAttributesOf(&[pidl as *const _], &mut attrs) }.is_ok();
    let shell_folder = shell_ok && (attrs & SFGAO_FOLDER.0) != 0;
    let shell_stream = shell_ok && (attrs & SFGAO_STREAM.0) != 0;
    let fs_is_dir = if shell_folder {
        std::fs::symlink_metadata(&parsing_path)
            .ok()
            .filter(|m| !m.file_type().is_symlink())
            .map(|m| m.is_dir())
    } else {
        None
    };
    let is_dir = shell_folder && !shell_stream && fs_is_dir.unwrap_or(true);
    RecycleItem {
        name,
        original_location,
        deleted_ms,
        size,
        parsing_path,
        is_dir,
    }
}

/// List all items currently in the Recycle Bin across all drives.
pub fn list() -> anyhow::Result<Vec<RecycleItem>> {
    let folder = bin_folder()?;
    let mut out = Vec::new();
    for_each_item(&folder, |f, p| out.push(read_item(f, p)))?;
    Ok(out)
}

/// List Recycle Bin items as `FileEntry` rows plus a lookup map from `parsing_path` to metadata
/// (original location, date deleted, etc.).
pub fn list_entries() -> anyhow::Result<(Vec<FileEntry>, HashMap<PathBuf, RecycleItem>)> {
    let items = list()?;
    let mut entries = Vec::with_capacity(items.len());
    let mut meta = HashMap::with_capacity(items.len());
    for item in items {
        let path = PathBuf::from(&item.parsing_path);
        let kind = if item.is_dir {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        let deleted_label = if item.deleted_ms > 0 {
            Local
                .timestamp_millis_opt(item.deleted_ms)
                .single()
                .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let entry = FileEntry::new(item.name.clone(), path.clone(), kind)
            .size_bytes((!item.is_dir).then_some(item.size))
            .modified_ms_set(item.deleted_ms)
            .modified_label(deleted_label)
            .label_set(Some(Arc::from(item.name.clone())));
        entries.push(entry);
        meta.insert(path, item);
    }
    Ok((entries, meta))
}

fn find_by_keys(folder: &IShellFolder2, wanted: &[String]) -> anyhow::Result<Vec<Pidl>> {
    let bin: IShellFolder = folder.cast()?;
    let mut asked = HashSet::new();
    let mut found = Vec::new();
    for path in wanted {
        let key = key_of(path);
        if path.is_empty() || !asked.insert(key.clone()) {
            continue;
        }
        let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut child = std::ptr::null_mut();
        let result = unsafe {
            bin.ParseDisplayName(
                HWND::default(),
                None,
                PCWSTR(w.as_ptr()),
                None,
                &mut child,
                std::ptr::null_mut(),
            )
        };
        if let Err(e) = result {
            if std::fs::symlink_metadata(path)
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
            {
                continue;
            }
            return Err(e.into());
        }
        if !child.is_null() {
            found.push(Pidl(child));
        }
    }
    Ok(found)
}

fn invoke_on_keys(keys: &[String], verb: PCSTR) -> anyhow::Result<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let folder = bin_folder()?;
    let found = find_by_keys(&folder, keys)?;
    anyhow::ensure!(!found.is_empty(), "Items were not found in the Recycle Bin");
    unsafe {
        let raw: Vec<*const ITEMIDLIST> = found.iter().map(|p| p.0 as *const _).collect();
        let cm: IContextMenu = folder.GetUIObjectOf(HWND::default(), &raw, None)?;
        let menu = CreatePopupMenu()?;
        let res = (|| -> anyhow::Result<()> {
            cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL).ok()?;
            let info = CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                lpVerb: verb,
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            cm.InvokeCommand(&info)?;
            Ok(())
        })();
        let _ = DestroyMenu(menu);
        res
    }
}

fn notify_bin() {
    ensure_com();
    unsafe {
        if let Ok(pidl) =
            SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT.0 as u32, None)
        {
            let p = Pidl(pidl);
            SHChangeNotify(
                SHCNE_UPDATEITEM,
                SHCNF_IDLIST,
                Some(p.0 as *const _),
                None,
            );
        }
    }
}

/// Restore the specified Recycle Bin items (by `parsing_path`) back to their original locations.
pub fn restore_by_keys(keys: &[String]) -> anyhow::Result<()> {
    invoke_on_keys(keys, s!("undelete"))?;
    notify_bin();
    Ok(())
}

/// Restore all items currently in the Recycle Bin.
pub fn restore_all() -> anyhow::Result<()> {
    let keys: Vec<String> = list()?.into_iter().map(|i| i.parsing_path).collect();
    if keys.is_empty() {
        return Ok(());
    }
    restore_by_keys(&keys)
}

/// Permanently delete the specified Recycle Bin items (by `parsing_path`).
pub fn delete_by_keys(keys: &[String]) -> anyhow::Result<()> {
    anyhow::ensure!(!keys.is_empty(), "no items to delete");
    let folder = bin_folder()?;
    let found = find_by_keys(&folder, keys)?;
    anyhow::ensure!(!found.is_empty(), "Items were not found in the Recycle Bin");
    let aborted = unsafe {
        let root = Pidl(SHGetKnownFolderIDList(
            &FOLDERID_RecycleBinFolder,
            KF_FLAG_DEFAULT.0 as u32,
            None,
        )?);
        let children: Vec<*const ITEMIDLIST> = found.iter().map(|p| p.0 as *const _).collect();
        let items = SHCreateShellItemArray(Some(root.0), None, Some(&children))?;
        let op = new_op(FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0)?;
        op.DeleteItems(&items)?;
        op.PerformOperations()?;
        op.GetAnyOperationsAborted()?.as_bool()
    };
    notify_bin();
    anyhow::ensure!(!aborted, "the deletion was cancelled");
    Ok(())
}

/// Empty the Recycle Bin across all drives.
pub fn empty(confirm: bool) -> anyhow::Result<()> {
    ensure_com();
    let flags = if confirm {
        0
    } else {
        SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND
    };
    unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), flags)? };
    notify_bin();
    Ok(())
}

/// `(item_count, total_bytes)` across all drives.
pub fn info() -> anyhow::Result<(u64, u64)> {
    let mut i = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut i)? };
    Ok((i.i64NumItems.max(0) as u64, i.i64Size.max(0) as u64))
}
