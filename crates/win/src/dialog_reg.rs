//! Per-user (HKCU, no admin) COM registration for `file_explorer_re_dialog.dll` as the server
//! of Windows' `FileOpenDialog` and `FileSaveDialog` classes.
//!
//! Apps running elevated (UAC) do not read HKCU COM registrations, and 32-bit apps read
//! `WOW6432Node` (which we do not touch), so both safely keep Windows' native dialog.

use windows_registry::CURRENT_USER;

pub const CLASSES: &str = r"Software\Classes";
pub const DLL_NAME: &str = "file_explorer_re_dialog.dll";
const CLSIDS: [&str; 2] = [
    "{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}",
    "{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}",
];

fn server_key(classes_root: &str, clsid: &str) -> String {
    format!(r"{classes_root}\CLSID\{clsid}\InprocServer32")
}

fn registered(classes_root: &str, clsid: &str) -> Option<String> {
    CURRENT_USER
        .open(server_key(classes_root, clsid))
        .and_then(|k| k.get_string(""))
        .ok()
}

fn ours(path: &str) -> bool {
    path.to_lowercase().ends_with(DLL_NAME)
}

/// Points both `FileOpenDialog` and `FileSaveDialog` CLSIDs at `dll`.
pub fn enable(dll: &str, classes_root: &str) -> anyhow::Result<()> {
    anyhow::ensure!(std::path::Path::new(dll).exists(), "{dll} not found");
    for c in CLSIDS {
        let k = CURRENT_USER.create(server_key(classes_root, c))?;
        k.set_string("", dll)?;
        k.set_string("ThreadingModel", "Apartment")?;
    }
    Ok(())
}

/// Removes our registrations (preserving any third-party app's server).
pub fn disable(classes_root: &str) -> anyhow::Result<()> {
    for c in CLSIDS {
        if registered(classes_root, c).is_some_and(|p| ours(&p)) {
            let _ = CURRENT_USER.remove_tree(format!(r"{classes_root}\CLSID\{c}"));
        }
    }
    Ok(())
}

/// Currently registered DLL paths for the two dialog CLSIDs.
pub fn registered_paths(classes_root: &str) -> Vec<String> {
    CLSIDS
        .iter()
        .filter_map(|c| registered(classes_root, c))
        .collect()
}

/// Whether either class is registered with our DLL.
pub fn any_ours(classes_root: &str) -> bool {
    CLSIDS
        .iter()
        .any(|c| registered(classes_root, c).is_some_and(|p| ours(&p)))
}

/// Removes a registration of ours whose DLL no longer exists on disk so other apps' dialogs
/// never break. Returns `true` if a dangling registration was removed.
pub fn drop_dangling(classes_root: &str) -> bool {
    let dangling = CLSIDS
        .iter()
        .any(|c| registered(classes_root, c).is_some_and(|p| ours(&p) && !std::path::Path::new(&p).exists()));
    dangling && disable(classes_root).is_ok()
}

pub fn is_enabled(classes_root: &str) -> bool {
    CLSIDS
        .iter()
        .all(|c| registered(classes_root, c).is_some_and(|p| ours(&p)))
}

/// While enabled, updates the registration to point at `dll` if it differs.
pub fn point_to(dll: &str, classes_root: &str) -> bool {
    let differs = CLSIDS
        .iter()
        .any(|c| registered(classes_root, c).is_none_or(|p| !p.eq_ignore_ascii_case(dll)));
    is_enabled(classes_root) && differs && enable(dll, classes_root).is_ok()
}

/// While enabled, if the registered DLL path no longer exists on disk, repoints it to `dll`.
pub fn heal(dll: &str, classes_root: &str) -> bool {
    let stale = CLSIDS.iter().any(|c| {
        registered(classes_root, c)
            .is_some_and(|p| ours(&p) && !p.eq_ignore_ascii_case(dll) && !std::path::Path::new(&p).exists())
    });
    stale && std::path::Path::new(dll).exists() && enable(dll, classes_root).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_disable_heal_in_scratch_key() {
        let root = format!(r"Software\fe-dlg-test-{}\Classes", std::process::id());
        let dir = std::env::temp_dir().join(format!("fe-dlg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        let dll = dll.to_string_lossy().into_owned();
        assert!(!is_enabled(&root));
        enable(&dll, &root).unwrap();
        assert!(is_enabled(&root));
        assert_eq!(
            CURRENT_USER
                .open(server_key(&root, CLSIDS[1]))
                .unwrap()
                .get_string("ThreadingModel")
                .unwrap(),
            "Apartment"
        );
        let moved = dir.join("moved").join(DLL_NAME);
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&dll, &moved).unwrap();
        let moved = moved.to_string_lossy().into_owned();
        assert!(heal(&moved, &root));
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(moved.as_str()));
        assert!(!heal(&moved, &root));
        assert!(!drop_dangling(&root));
        std::fs::remove_file(&moved).unwrap();
        assert!(drop_dangling(&root));
        assert!(!any_ours(&root) && registered_paths(&root).is_empty());
        std::fs::write(&moved, b"x").unwrap();
        enable(&moved, &root).unwrap();
        disable(&root).unwrap();
        assert!(!is_enabled(&root));
        // Someone else's server stays untouched
        let k = CURRENT_USER.create(server_key(&root, CLSIDS[0])).unwrap();
        k.set_string("", r"C:\Other\dialog.dll").unwrap();
        disable(&root).unwrap();
        assert!(registered(&root, CLSIDS[0]).is_some());
        let _ = CURRENT_USER.remove_tree(format!(r"Software\fe-dlg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
