use std::path::PathBuf;

use fe_core::QuickAccessItem;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Profile, FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows_core::GUID;

fn known_folder_path(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        text.map(PathBuf::from).filter(|p| p.exists())
    }
}

pub fn profile_dir() -> Option<PathBuf> {
    known_folder_path(&FOLDERID_Profile).or_else(dirs::home_dir)
}

/// Windows 11 Known Folders resolved via `SHGetKnownFolderPath` (respects redirected folders).
pub fn quick_access_items() -> Vec<QuickAccessItem> {
    let folders: [(&str, &GUID); 7] = [
        ("Home", &FOLDERID_Profile),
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
