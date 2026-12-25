use std::collections::HashSet;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use fe_core::{EntryKind, FileEntry, QuickAccessItem, VirtualLocation, attrs, filetime_to_unix_ms};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, FOLDERID_Desktop,
    FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile,
    FOLDERID_Videos, IContextMenu, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT,
    SEE_MASK_FLAG_NO_UI, SHCreateItemFromParsingName, SHGetKnownFolderPath, SIGDN_FILESYSPATH,
    SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_HIDE};
use windows::core::{GUID, Interface, PCSTR, PCWSTR, PWSTR, w};

use crate::shell::ensure_com;
use crate::wide::shell_name;

/// `shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}` — Windows Explorer Home / Quick Access namespace.
const QUICK_ACCESS_NAMESPACE: PCWSTR = w!("shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}");

/// `System.Home.Grouping` (`{30C8EEF4-A832-41E2-AB32-E3C3CA28FD29}`, pid 2).
/// `1` = Folders (`IsPinned == true` → Quick Access, `false` → Frequent),
/// `3` = Files (`IsPinned == true` → Favorites, `false` → Recent).
const PKEY_HOME_GROUPING: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x30c8eef4_a832_41e2_ab32_e3c3ca28fd29),
    pid: 2,
};

/// `System.Home.IsPinned` (`{30C8EEF4-A832-41E2-AB32-E3C3CA28FD29}`, pid 4).
const PKEY_HOME_IS_PINNED: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x30c8eef4_a832_41e2_ab32_e3c3ca28fd29),
    pid: 4,
};

/// `System.DateAccessed` (`{B725F130-47EF-101A-A5F1-02608C9EEBAC}`, pid 16).
/// On Windows 11, Explorer's Home/Recent namespace exposes the actual tracked access time here
/// even when NTFS `last_access_time` on disk is throttled or not updated.
const PKEY_DATE_ACCESSED: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac),
    pid: 16,
};

fn take_pwstr(raw: PWSTR) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    let text = unsafe { raw.to_string().ok() };
    unsafe { CoTaskMemFree(Some(raw.0 as *const _)) };
    text
}

fn known_folder_path(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        take_pwstr(raw).map(PathBuf::from).filter(|p| p.exists())
    }
}

pub fn profile_dir() -> Option<PathBuf> {
    known_folder_path(&FOLDERID_Profile).or_else(dirs::home_dir)
}

/// Fallback known folders if Windows Quick Access COM enumeration is unavailable.
pub fn fallback_quick_access_items() -> Vec<QuickAccessItem> {
    let folders: [(&str, &GUID); 6] = [
        ("Desktop", &FOLDERID_Desktop),
        ("Downloads", &FOLDERID_Downloads),
        ("Documents", &FOLDERID_Documents),
        ("Pictures", &FOLDERID_Pictures),
        ("Music", &FOLDERID_Music),
        ("Videos", &FOLDERID_Videos),
    ];

    folders
        .into_iter()
        .filter_map(|(name, guid)| {
            known_folder_path(guid).map(|path| QuickAccessItem::new(name, path))
        })
        .collect()
}

fn enumerate_windows_quick_access() -> anyhow::Result<Vec<QuickAccessItem>> {
    ensure_com();
    unsafe {
        let home: IShellItem = SHCreateItemFromParsingName(QUICK_ACCESS_NAMESPACE, None)?;
        let enum_items: IEnumShellItems = home.BindToHandler(None, &BHID_EnumItems)?;
        let mut items = Vec::new();

        loop {
            let mut batch: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if enum_items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else {
                break;
            };
            let Ok(item2) = item.cast::<IShellItem2>() else {
                continue;
            };
            let grouping = item2.GetUInt32(&PKEY_HOME_GROUPING).unwrap_or(0);
            let is_pinned = item2
                .GetBool(&PKEY_HOME_IS_PINNED)
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if grouping != 1 || !is_pinned {
                continue;
            }
            let Ok(path_raw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                continue;
            };
            let Some(path_str) = take_pwstr(path_raw) else {
                continue;
            };
            if path_str.is_empty() {
                continue;
            }
            let path = PathBuf::from(&path_str);
            let name = item
                .GetDisplayName(SIGDN_NORMALDISPLAY)
                .ok()
                .and_then(take_pwstr)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    path.file_name()
                        .and_then(|n| n.to_str())
                        .map(ToOwned::to_owned)
                        .unwrap_or(path_str)
                });
            items.push(QuickAccessItem::new(name, path));
        }

        Ok(items)
    }
}

/// Read the folders currently pinned to Windows Explorer's Quick Access,
/// falling back to the standard known folders if enumeration fails.
pub fn quick_access_items() -> Vec<QuickAccessItem> {
    match enumerate_windows_quick_access() {
        Ok(items) if !items.is_empty() => items,
        Ok(_) => fallback_quick_access_items(),
        Err(err) => {
            log::warn!("Windows Quick Access enumeration failed ({err}); using known folders");
            fallback_quick_access_items()
        }
    }
}

fn invoke_shell_item_verb(item: &IShellItem, verb: &std::ffi::CStr) -> anyhow::Result<()> {
    unsafe {
        let ctx_menu: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject)?;
        let hmenu = CreatePopupMenu()?;
        let query_res = ctx_menu.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL);
        let invoke_res = if query_res.is_ok() {
            let info = CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                fMask: SEE_MASK_FLAG_NO_UI,
                lpVerb: PCSTR(verb.as_ptr() as *const u8),
                nShow: SW_HIDE.0,
                ..Default::default()
            };
            ctx_menu.InvokeCommand(&info)
        } else {
            Err(query_res.into())
        };
        let _ = DestroyMenu(hmenu);
        invoke_res?;
        Ok(())
    }
}

/// Pin `path` to Windows Explorer's Quick Access via the `"pintohome"` shell verb.
pub fn pin_to_quick_access(path: &Path) -> anyhow::Result<()> {
    ensure_com();
    let wide_path = shell_name(path);
    let item: IShellItem =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)? };
    invoke_shell_item_verb(&item, c"pintohome")
}

/// Add a file to Windows 11 Explorer's Favorites via the `"pintohomefile"` shell verb.
pub fn add_to_favorites(path: &Path) -> anyhow::Result<()> {
    ensure_com();
    let wide_path = shell_name(path);
    let item: IShellItem =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)? };
    invoke_shell_item_verb(&item, c"pintohomefile")
}

/// Remove a file from Windows 11 Explorer's Favorites via the `"unpinfromhomefile"` verb
/// on the matching item (`System.Home.Grouping == 3 && System.Home.IsPinned == true`).
pub fn remove_from_favorites(path: &Path) -> anyhow::Result<()> {
    ensure_com();
    let target = path.to_string_lossy();
    unsafe {
        let home: IShellItem = SHCreateItemFromParsingName(QUICK_ACCESS_NAMESPACE, None)?;
        let enum_items: IEnumShellItems = home.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut batch: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if enum_items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else {
                break;
            };
            let Ok(item2) = item.cast::<IShellItem2>() else {
                continue;
            };
            let grouping = item2.GetUInt32(&PKEY_HOME_GROUPING).unwrap_or(0);
            let is_pinned = item2
                .GetBool(&PKEY_HOME_IS_PINNED)
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if grouping != 3 || !is_pinned {
                continue;
            }
            let Ok(path_raw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                continue;
            };
            let Some(path_str) = take_pwstr(path_raw) else {
                continue;
            };
            if path_str.eq_ignore_ascii_case(&target) {
                return invoke_shell_item_verb(&item, c"unpinfromhomefile");
            }
        }
    }
    Ok(())
}

/// Unpin `path` from Windows Explorer's Quick Access via the `"unpinfromhome"` verb
/// on the matching pinned item inside the Quick Access shell namespace.
pub fn unpin_from_quick_access(path: &Path) -> anyhow::Result<()> {
    ensure_com();
    let target = path.to_string_lossy();
    unsafe {
        let home: IShellItem = SHCreateItemFromParsingName(QUICK_ACCESS_NAMESPACE, None)?;
        let enum_items: IEnumShellItems = home.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut batch: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if enum_items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else {
                break;
            };
            let Ok(item2) = item.cast::<IShellItem2>() else {
                continue;
            };
            let grouping = item2.GetUInt32(&PKEY_HOME_GROUPING).unwrap_or(0);
            let is_pinned = item2
                .GetBool(&PKEY_HOME_IS_PINNED)
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if grouping != 1 || !is_pinned {
                continue;
            }
            let Ok(path_raw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                continue;
            };
            let Some(path_str) = take_pwstr(path_raw) else {
                continue;
            };
            if path_str.eq_ignore_ascii_case(&target) {
                return invoke_shell_item_verb(&item, c"unpinfromhomefile");
            }
        }
    }
    Ok(())
}

/// Remove a file from Windows Explorer's Recent list (`Grouping == 3 && !IsPinned`)
/// via the native `"remove"` shell verb on the matching Home namespace item.
pub fn remove_from_recent(path: &Path) -> anyhow::Result<()> {
    invoke_home_item_verb(path, 3, false, c"remove")
}

/// Remove an unpinned folder from Windows Explorer's Frequent list (`Grouping == 1 && !IsPinned`)
/// via the `"removefromhome"` shell verb on the matching Home namespace item.
pub fn remove_from_frequent(path: &Path) -> anyhow::Result<()> {
    invoke_home_item_verb(path, 1, false, c"removefromhome")
}

fn invoke_home_item_verb(
    path: &Path,
    want_grouping: u32,
    want_pinned: bool,
    verb: &std::ffi::CStr,
) -> anyhow::Result<()> {
    ensure_com();
    let target = path.to_string_lossy();
    unsafe {
        let home: IShellItem = SHCreateItemFromParsingName(QUICK_ACCESS_NAMESPACE, None)?;
        let enum_items: IEnumShellItems = home.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut batch: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if enum_items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else {
                break;
            };
            let Ok(item2) = item.cast::<IShellItem2>() else {
                continue;
            };
            let grouping = item2.GetUInt32(&PKEY_HOME_GROUPING).unwrap_or(0);
            let is_pinned = item2
                .GetBool(&PKEY_HOME_IS_PINNED)
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if grouping != want_grouping || is_pinned != want_pinned {
                continue;
            }
            let Ok(path_raw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                continue;
            };
            let Some(path_str) = take_pwstr(path_raw) else {
                continue;
            };
            if path_str.eq_ignore_ascii_case(&target) {
                return invoke_shell_item_verb(&item, verb);
            }
        }
    }
    Ok(())
}

pub fn file_entry_from_path(path: PathBuf, shell_accessed_ms: Option<i64>) -> Option<FileEntry> {
    let meta = std::fs::metadata(&path).ok()?;
    let attr_bits = meta.file_attributes();
    let is_dir = meta.is_dir() || (attr_bits & attrs::DIRECTORY) != 0;
    let is_link = (attr_bits & attrs::REPARSE_POINT) != 0;
    let kind = if is_dir {
        EntryKind::Directory
    } else if is_link {
        EntryKind::Symlink
    } else {
        EntryKind::File
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| path.to_string_lossy().to_string());
    let size_bytes = if is_dir { None } else { Some(meta.file_size()) };
    let w = meta.last_write_time();
    let c = meta.creation_time();
    let a = meta.last_access_time();
    let modified_ms = filetime_to_unix_ms(w as u32, (w >> 32) as u32);
    let created_ms = filetime_to_unix_ms(c as u32, (c >> 32) as u32);
    let fs_accessed_ms = filetime_to_unix_ms(a as u32, (a >> 32) as u32);
    let accessed_ms = shell_accessed_ms
        .filter(|&ms| ms > 0)
        .unwrap_or(fs_accessed_ms);
    let modified_label = crate::listing::format_unix_ms(modified_ms);
    let label = if is_dir && (attr_bits & (attrs::READONLY | attrs::SYSTEM)) != 0 {
        crate::localized::folder_label(&path, Some(attr_bits))
    } else {
        None
    };

    Some(
        FileEntry::new(name, path, kind)
            .size_bytes(size_bytes)
            .modified_ms_set(modified_ms)
            .created_ms_set(created_ms)
            .accessed_ms_set(accessed_ms)
            .modified_label(modified_label)
            .attrs_set(attr_bits)
            .is_link_set(is_link)
            .label_set(label),
    )
}

/// Enumerate Windows Explorer's Home namespace (`shell:::{679f85cb-...}`) for
/// `Favorites` (`Grouping == 2`), `Recent` (`Grouping == 3`), or `Frequent`
/// (`Grouping == 1 && !IsPinned`).
pub fn list_virtual_location(location: VirtualLocation) -> anyhow::Result<Vec<FileEntry>> {
    ensure_com();
    unsafe {
        let home: IShellItem = SHCreateItemFromParsingName(QUICK_ACCESS_NAMESPACE, None)?;
        let enum_items: IEnumShellItems = home.BindToHandler(None, &BHID_EnumItems)?;
        let mut entries = Vec::new();
        let mut seen = HashSet::new();

        loop {
            let mut batch: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if enum_items.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = batch[0].take() else {
                break;
            };
            let Ok(item2) = item.cast::<IShellItem2>() else {
                continue;
            };
            let grouping = item2.GetUInt32(&PKEY_HOME_GROUPING).unwrap_or(0);
            let is_pinned = item2
                .GetBool(&PKEY_HOME_IS_PINNED)
                .map(|b| b.as_bool())
                .unwrap_or(false);

            let matches = match location {
                VirtualLocation::Home => false,
                VirtualLocation::QuickAccess => grouping == 1 && is_pinned,
                VirtualLocation::Favorites => grouping == 3 && is_pinned,
                VirtualLocation::Recent => grouping == 3 && !is_pinned,
                VirtualLocation::Frequent => grouping == 1 && !is_pinned,
                VirtualLocation::RecycleBin | VirtualLocation::SearchResults => false,
            };
            if !matches {
                continue;
            }

            let Ok(path_raw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                continue;
            };
            let Some(path_str) = take_pwstr(path_raw) else {
                continue;
            };
            if path_str.is_empty() || !seen.insert(path_str.to_ascii_lowercase()) {
                continue;
            }
            let shell_accessed_ms = item2
                .GetFileTime(&PKEY_DATE_ACCESSED)
                .ok()
                .map(|ft| filetime_to_unix_ms(ft.dwLowDateTime, ft.dwHighDateTime))
                .filter(|&ms| ms > 0);
            if let Some(entry) = file_entry_from_path(PathBuf::from(path_str), shell_accessed_ms) {
                entries.push(entry);
            }
        }

        if location.is_accessed_sorted() {
            entries.sort_by(|a, b| b.accessed_ms().cmp(&a.accessed_ms()));
        }

        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_access_returns_windows_pinned_items() {
        let items = enumerate_windows_quick_access().expect("COM enumeration should succeed");
        assert!(!items.is_empty(), "expected pinned Windows Quick Access items");
        for item in &items {
            assert!(!item.name().is_empty());
            assert!(!item.path().as_os_str().is_empty());
        }
    }

    #[test]
    fn virtual_locations_enumerate_without_error() {
        let _favorites =
            list_virtual_location(VirtualLocation::Favorites).expect("Favorites should enumerate");
        let _recent =
            list_virtual_location(VirtualLocation::Recent).expect("Recent should enumerate");
        let _frequent =
            list_virtual_location(VirtualLocation::Frequent).expect("Frequent should enumerate");
    }
}
