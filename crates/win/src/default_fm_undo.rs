//! Undo / cleanup half of Default File Explorer registration (`default_fm`), using only
//! `windows-registry`. Keeps our keys isolated from any other file manager via `ours()`.

use windows_registry::CURRENT_USER;

pub const CLASSES: &str = r"Software\Classes";
pub const WIN_E_CLSID: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";
/// Desktop Recycle Bin and This PC shell classes.
pub const RECYCLE_BIN_CLSID: &str = r"CLSID\{645FF040-5081-101B-9F08-00AA002F954E}";
pub const THIS_PC_CLSID: &str = r"CLSID\{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

pub const SHELL_CLASS_VERBS: [(&str, &str); 2] = [
    (RECYCLE_BIN_CLSID, "shell:RecycleBinFolder"),
    (THIS_PC_CLSID, "shell:MyComputerFolder"),
];

pub const ARCHIVE_VERBS: [&str; 2] = [
    r"CompressedFolder\shell\open",
    r"ArchiveFolder\shell\open",
];

pub const ARCHIVE_EXTS: [&str; 21] = [
    ".zip", ".7z", ".rar", ".tar", ".tgz", ".txz", ".tzst", ".tbz2", ".tbz", ".gz", ".bz2", ".xz",
    ".zst", ".iso", ".img", ".apk", ".nupkg", ".cbz", ".cbr", ".cb7", ".cbt",
];

pub const PROGID: &str = "Fileshelf.Archive";
pub const URL_PROGID: &str = "Fileshelf.FileUrl";
pub const APP_NAME: &str = "Fileshelf";
pub const APP_SUBSTR: &str = "fileshelf";

/// `Software` for `Software\Classes` (tests pass a scratch root).
pub fn software_root(classes_root: &str) -> &str {
    classes_root.strip_suffix(r"\Classes").unwrap_or(classes_root)
}

pub fn unregister_app(classes_root: &str) {
    let Ok(base) = CURRENT_USER.create(classes_root) else {
        return;
    };
    let _ = base.remove_tree(PROGID);
    let _ = base.remove_tree(URL_PROGID);
    for e in ARCHIVE_EXTS {
        if let Ok(k) = base
            .options()
            .read()
            .write()
            .open(format!(r"{e}\OpenWithProgids"))
        {
            let _ = k.remove_value(PROGID);
        }
    }
    let root = software_root(classes_root);
    let _ = CURRENT_USER.remove_tree(format!(r"{root}\{APP_NAME}"));
    if let Ok(k) = CURRENT_USER
        .options()
        .read()
        .write()
        .open(format!(r"{root}\RegisteredApplications"))
    {
        let _ = k.remove_value(APP_NAME);
    }
}

pub fn verb_command(classes_root: &str, verb: &str) -> Option<String> {
    CURRENT_USER
        .open(format!(r"{classes_root}\{verb}\command"))
        .and_then(|k| k.get_string(""))
        .ok()
}

pub fn ours(classes_root: &str, verb: &str) -> bool {
    verb_command(classes_root, verb).is_some_and(|v| v.to_lowercase().contains(APP_SUBSTR))
}

/// Removes our old archive verb overrides (leaving another app's untouched).
pub fn remove_archive_verbs(classes_root: &str) -> bool {
    let Ok(base) = CURRENT_USER.create(classes_root) else {
        return false;
    };
    let mut removed = false;
    for v in ARCHIVE_VERBS {
        if ours(classes_root, v) {
            removed |= base.remove_tree(v).is_ok();
        }
    }
    removed
}

pub fn backup_key(classes_root: &str) -> String {
    format!(
        r"{}\{APP_NAME}\FolderHandlerBackup",
        software_root(classes_root)
    )
}

/// Restores whatever `take_over_folders` backed up (no-op if it never ran).
pub fn give_back_folders(classes_root: &str) {
    let Ok(backup) = CURRENT_USER.open(backup_key(classes_root)) else {
        return;
    };
    if backup.get_string("Saved").is_err() {
        return;
    }
    let default = backup.get_string("ShellDefault").unwrap_or_default();
    let open = backup.get_string("OpenCommand").unwrap_or_default();
    if let Ok(base) = CURRENT_USER.create(classes_root) {
        if open.is_empty() {
            let _ = base.remove_tree(r"Directory\shell\open");
        } else if let Ok(k) = base.create(r"Directory\shell\open\command") {
            let _ = k.set_string("", &open);
            let _ = k.remove_value("DelegateExecute");
        }
        if let Ok(shell) = base.create(r"Directory\shell") {
            let _ = if default.is_empty() {
                shell.remove_value("")
            } else {
                shell.set_string("", &default)
            };
        }
    }
    let _ = CURRENT_USER.remove_tree(backup_key(classes_root));
}

/// Removes our overrides (system defaults under HKLM take over again) and restores any prior
/// `Directory\shell` handler we took over.
pub fn disable(classes_root: &str) -> anyhow::Result<()> {
    let base = CURRENT_USER.create(classes_root)?;
    if ours(classes_root, r"Folder\shell\open") {
        let _ = base.remove_tree(r"Folder\shell\open");
    }
    if ours(classes_root, r"Folder\shell\explore") {
        let _ = base.remove_tree(r"Folder\shell\explore");
    }
    if ours(classes_root, &format!(r"{WIN_E_CLSID}\shell\opennewwindow")) {
        let _ = base.remove_tree(WIN_E_CLSID);
    }
    for (clsid, _) in SHELL_CLASS_VERBS {
        if ours(classes_root, &format!(r"{clsid}\shell\open")) {
            let _ = base.remove_tree(format!(r"{clsid}\shell\open"));
        }
    }
    give_back_folders(classes_root);
    remove_archive_verbs(classes_root);
    unregister_app(classes_root);
    Ok(())
}

pub fn is_enabled(classes_root: &str) -> bool {
    ours(classes_root, r"Folder\shell\open")
}
