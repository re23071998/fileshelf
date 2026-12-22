//! Windows taskbar Jump List integration showing Quick Access folders under a
//! `Quick Access` category. Uses `ICustomDestinationList` with `IShellLinkW` entries
//! that launch `file-explorer-re.exe "<folder>"`.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW,
    SHFILEINFOW, SHGFI_ICONLOCATION, SHGetFileInfoW, ShellLink,
};
use windows::core::{Interface, PCWSTR, w};

use crate::shell::ensure_com;
use crate::wide::{from_wide, wide};

fn folder_icon_location(path: &Path) -> Option<(String, i32)> {
    let path_w = wide(path.as_os_str());
    let mut info = SHFILEINFOW::default();
    let res = unsafe {
        SHGetFileInfoW(
            PCWSTR(path_w.as_ptr()),
            FILE_ATTRIBUTE_DIRECTORY,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICONLOCATION,
        )
    };
    if res == 0 {
        return None;
    }
    let icon_path = from_wide(&info.szDisplayName);
    if icon_path.is_empty() {
        return None;
    }
    Some((icon_path, info.iIcon))
}

/// Rebuilds the taskbar Jump List's `Quick Access` category from `items` (`(label, path)`).
///
/// Must be called off the UI thread (e.g. via `fe_win::sta::run`).
pub fn update(items: &[(String, PathBuf)]) -> anyhow::Result<()> {
    ensure_com();
    let Ok(exe) = std::env::current_exe() else {
        return Ok(());
    };
    let exe_w = wide(exe.as_os_str());
    let fallback_icon_w = wide(std::ffi::OsStr::new(r"%SystemRoot%\System32\shell32.dll"));

    unsafe {
        let list: ICustomDestinationList =
            CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)?;
        let mut min_slots = 0u32;
        let _removed: IObjectArray = list.BeginList(&mut min_slots)?;

        if !items.is_empty() {
            let collection: IObjectCollection =
                CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)?;

            let limit = items.len().min(20);
            for (label, path) in &items[..limit] {
                if label.trim().is_empty() || path.as_os_str().is_empty() {
                    continue;
                }
                let link: IShellLinkW =
                    CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                link.SetPath(PCWSTR(exe_w.as_ptr()))?;

                let arg_str = format!("\"{}\"", path.to_string_lossy());
                let arg_w = wide(std::ffi::OsStr::new(&arg_str));
                link.SetArguments(PCWSTR(arg_w.as_ptr()))?;

                let label_w = wide(std::ffi::OsStr::new(label));
                let _ = link.SetDescription(PCWSTR(label_w.as_ptr()));
                if let Some((icon_path, icon_index)) = folder_icon_location(path) {
                    let custom_icon_w = wide(std::ffi::OsStr::new(&icon_path));
                    let _ = link.SetIconLocation(PCWSTR(custom_icon_w.as_ptr()), icon_index);
                } else {
                    let _ = link.SetIconLocation(PCWSTR(fallback_icon_w.as_ptr()), 3);
                }

                if let Ok(props) = link.cast::<IPropertyStore>() {
                    let pv = PROPVARIANT::from(label.as_str());
                    let _ = props.SetValue(&PKEY_Title, &pv);
                    let _ = props.Commit();
                }

                let _ = collection.AddObject(&link);
            }

            let arr: IObjectArray = collection.cast()?;
            list.AppendCategory(w!("Quick Access"), &arr)?;
        }

        list.CommitList()?;
    }
    Ok(())
}
