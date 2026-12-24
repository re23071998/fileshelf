//! "Set as default file manager" (HKCU only, no admin): folders, `Win+E`, Recycle Bin, and
//! This PC open in `file-explorer-re`. Archives are registered under Default Programs so the
//! user can optionally associate them in Windows' Default Apps.

use windows_registry::{CURRENT_USER, Key};

pub use crate::default_fm_undo::*;

fn set_command(base: &Key, sub: &str, command: &str) -> anyhow::Result<()> {
    let k = base.create(sub)?;
    k.set_string("", command)?;
    k.set_string("DelegateExecute", "")?;
    Ok(())
}

fn set_shell_class_verb(
    base: &Key,
    exe: &str,
    clsid: &str,
    shell_name: &str,
) -> anyhow::Result<()> {
    set_command(
        base,
        &format!(r"{clsid}\shell\open\command"),
        &format!("\"{exe}\" \"{shell_name}\""),
    )
}

/// Registers `exe` under `classes_root` (normally `CLASSES`; tests pass a scratch key).
pub fn enable(exe: &str, classes_root: &str) -> anyhow::Result<()> {
    let base = CURRENT_USER.create(classes_root)?;
    let cmd = format!("\"{exe}\" \"%1\"");
    set_command(&base, r"Folder\shell\open\command", &cmd)?;
    set_command(&base, r"Folder\shell\explore\command", &cmd)?;
    set_command(
        &base,
        &format!(r"{WIN_E_CLSID}\shell\opennewwindow\command"),
        &format!("\"{exe}\""),
    )?;
    for (clsid, shell_name) in SHELL_CLASS_VERBS {
        set_shell_class_verb(&base, exe, clsid, shell_name)?;
    }
    remove_archive_verbs(classes_root);
    register_app(exe, classes_root)
}

/// Registers `Fileshelf` in Default Programs for browsable archives, disc images, and the
/// `file:` protocol (changes no Windows `UserChoice` defaults directly).
pub fn register_app(exe: &str, classes_root: &str) -> anyhow::Result<()> {
    let base = CURRENT_USER.create(classes_root)?;
    let p = base.create(PROGID)?;
    p.set_string("", "Compressed Archive")?;
    base.create(format!(r"{PROGID}\DefaultIcon"))?
        .set_expand_string("", r"%SystemRoot%\system32\zipfldr.dll")?;
    let _ = base.remove_tree(format!(r"{PROGID}\shell"));
    base.create(format!(r"{PROGID}\shell\open\command"))?
        .set_string("", format!("\"{exe}\" \"%1\""))?;
    let app = base.create(format!(r"{PROGID}\Application"))?;
    app.set_string("ApplicationName", APP_NAME)?;
    app.set_string("ApplicationIcon", format!("\"{exe}\",0"))?;
    app.set_string("ApplicationCompany", APP_NAME)?;
    for e in ARCHIVE_EXTS {
        base.create(format!(r"{e}\OpenWithProgids"))?
            .set_string(PROGID, "")?;
    }

    let u = base.create(URL_PROGID)?;
    u.set_string("", "URL:File Protocol")?;
    u.set_string("URL Protocol", "")?;
    base.create(format!(r"{URL_PROGID}\DefaultIcon"))?
        .set_string("", format!("\"{exe}\",0"))?;
    let _ = base.remove_tree(format!(r"{URL_PROGID}\shell"));
    base.create(format!(r"{URL_PROGID}\shell\open\command"))?
        .set_string("", format!("\"{exe}\" \"%1\""))?;
    let uapp = base.create(format!(r"{URL_PROGID}\Application"))?;
    uapp.set_string("ApplicationName", APP_NAME)?;
    uapp.set_string("ApplicationIcon", format!("\"{exe}\",0"))?;
    uapp.set_string("ApplicationCompany", APP_NAME)?;

    let root = software_root(classes_root);
    let caps_path = format!(r"{root}\{APP_NAME}\Capabilities");
    let caps = CURRENT_USER.create(&caps_path)?;
    caps.set_string("ApplicationName", APP_NAME)?;
    caps.set_string("ApplicationDescription", "Fast Windows file explorer")?;
    let fa = caps.create("FileAssociations")?;
    for e in ARCHIVE_EXTS {
        fa.set_string(e, PROGID)?;
    }
    let ua = caps.create("URLAssociations")?;
    ua.set_string("file", URL_PROGID)?;
    CURRENT_USER
        .create(format!(r"{root}\RegisteredApplications"))?
        .set_string(APP_NAME, &caps_path)?;
    Ok(())
}

fn app_registered(exe: &str, classes_root: &str) -> bool {
    let expected_cmd = format!("\"{exe}\" \"%1\"");
    verb_command(classes_root, &format!(r"{PROGID}\shell\open"))
        .is_some_and(|c| c == expected_cmd)
        && verb_command(classes_root, &format!(r"{URL_PROGID}\shell\open"))
            .is_some_and(|c| c == expected_cmd)
        && CURRENT_USER
            .open(format!(
                r"{}\RegisteredApplications",
                software_root(classes_root)
            ))
            .and_then(|k| k.get_string(APP_NAME))
            .is_ok()
        && CURRENT_USER
            .open(format!(r"{classes_root}\{PROGID}\Application"))
            .and_then(|k| k.get_string("ApplicationName"))
            .is_ok()
        && CURRENT_USER
            .open(format!(r"{classes_root}\{PROGID}\shell\open\command"))
            .and_then(|k| k.get_string("DelegateExecute"))
            .is_err()
        && CURRENT_USER
            .open(format!(
                r"{}\{APP_NAME}\Capabilities\FileAssociations",
                software_root(classes_root)
            ))
            .is_ok_and(|k| {
                ARCHIVE_EXTS
                    .iter()
                    .all(|e| k.get_string(e).is_ok_and(|p| p == PROGID))
            })
        && CURRENT_USER
            .open(format!(
                r"{}\{APP_NAME}\Capabilities\URLAssociations",
                software_root(classes_root)
            ))
            .is_ok_and(|k| k.get_string("file").is_ok_and(|p| p == URL_PROGID))
}

/// Brings an older registration up to date (adds missing archive/shell class verbs).
pub fn add_archives(exe: &str, classes_root: &str) -> bool {
    if !is_enabled(classes_root) {
        return false;
    }
    let removed = remove_archive_verbs(classes_root);
    let added = !app_registered(exe, classes_root) && register_app(exe, classes_root).is_ok();
    let mut class_verbs = false;
    if let Ok(base) = CURRENT_USER.create(classes_root) {
        for (clsid, shell_name) in SHELL_CLASS_VERBS {
            if verb_command(classes_root, &format!(r"{clsid}\shell\open"))
                .is_none_or(|c| c.trim().is_empty())
            {
                class_verbs |= set_shell_class_verb(&base, exe, clsid, shell_name).is_ok();
            }
        }
    }
    removed || added || class_verbs
}

/// Another program's `Directory\shell` handler (which beats `Folder\shell`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherHandler {
    pub command: String,
    pub program: Option<std::path::PathBuf>,
    pub program_exists: bool,
}

fn program_of(command: &str) -> Option<std::path::PathBuf> {
    let c = command.trim();
    let p = match c.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => c.split(' ').next()?,
    };
    (!p.is_empty()).then(|| p.into())
}

/// Returns another file manager's `Directory\shell` handler if present and not ours.
pub fn other_folder_handler(classes_root: &str) -> Option<OtherHandler> {
    let verb = CURRENT_USER
        .open(format!(r"{classes_root}\Directory\shell"))
        .and_then(|k| k.get_string(""))
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "open".into());
    let command = verb_command(classes_root, &format!(r"Directory\shell\{verb}"))?;
    if command.to_lowercase().contains(APP_SUBSTR) {
        return None;
    }
    let program = program_of(&command);
    let program_exists = program.as_ref().is_some_and(|p| p.exists());
    Some(OtherHandler {
        command,
        program,
        program_exists,
    })
}

/// Takes over `Directory\shell` from another file manager, backing up its values on first run
/// so `disable()` restores them cleanly.
pub fn take_over_folders(exe: &str, classes_root: &str) -> anyhow::Result<()> {
    let base = CURRENT_USER.create(classes_root)?;
    let shell = base.create(r"Directory\shell")?;
    let backup = CURRENT_USER.create(backup_key(classes_root))?;
    if backup.get_string("Saved").is_err() {
        backup.set_string("ShellDefault", shell.get_string("").unwrap_or_default())?;
        backup.set_string(
            "OpenCommand",
            verb_command(classes_root, r"Directory\shell\open").unwrap_or_default(),
        )?;
        backup.set_string("Saved", "1")?;
    }
    shell.set_string("", "open")?;
    set_command(
        &base,
        r"Directory\shell\open\command",
        &format!("\"{exe}\" \"%1\""),
    )?;
    Ok(())
}

/// The exe our `Folder\shell\open` command currently points at (`None` when not enabled).
pub fn registered_exe(classes_root: &str) -> Option<std::path::PathBuf> {
    let v = CURRENT_USER
        .open(format!(r"{classes_root}\Folder\shell\open\command"))
        .and_then(|k| k.get_string(""))
        .ok()?;
    let v = v.trim();
    let exe = match v.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => v.split(' ').next()?,
    };
    exe.to_lowercase().contains(APP_SUBSTR).then(|| exe.into())
}

/// If we are registered as default but our registered exe moved/vanished, repoints to `current`.
pub fn heal(current: &str, classes_root: &str) -> bool {
    if !std::path::Path::new(current).exists() {
        return false;
    }
    match registered_exe(classes_root) {
        Some(old) if !old.exists() => enable(current, classes_root).is_ok(),
        Some(_) => false,
        None if ours(classes_root, r"Folder\shell\explore") => enable(current, classes_root).is_ok(),
        None => false,
    }
}

/// True when `arg` is a shell namespace (`::{CLSID}`, `shell:...`) or non-directory that should
/// be handed back to Windows File Explorer.
pub fn should_forward_to_explorer(arg: &str) -> bool {
    let a = arg.trim().trim_matches('"');
    !a.is_empty()
        && (a.starts_with("::")
            || a.get(..6)
                .is_some_and(|p| p.eq_ignore_ascii_case("shell:"))
            || !std::path::Path::new(a).is_dir())
}

/// Opens a shell place (`::{CLSID}`, `shell:...`) or folder in Windows File Explorer using
/// `opennewwindow`, which bypasses our `Folder\shell\open` override and avoids recursion loops.
pub fn open_place_in_explorer(arg: &str) -> bool {
    use windows::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows::core::{PCWSTR, w};
    let file = crate::wide::wide(std::ffi::OsStr::new(arg.trim().trim_matches('"')));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("opennewwindow"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL.0,
        ..Default::default()
    };
    crate::shell::ensure_com();
    unsafe { ShellExecuteExW(&mut info) }.is_ok()
}

/// Opens Windows Settings → Apps → Default apps filtered to `Fileshelf` so the user can assign
/// protected `UserChoice` defaults (archives, disc images, and `file:` protocol) in one place.
pub fn open_default_apps_settings() -> bool {
    use windows::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows::core::{PCWSTR, w};
    let uri = format!("ms-settings:defaultapps?registeredAppUser={APP_NAME}");
    let file = crate::wide::wide(std::ffi::OsStr::new(&uri));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL.0,
        ..Default::default()
    };
    crate::shell::ensure_com();
    unsafe { ShellExecuteExW(&mut info) }.is_ok()
}

/// Whether `arg` names a shell place (`::{CLSID}...`, `shell:...`).
pub fn is_shell_place(arg: &str) -> bool {
    let a = arg.trim().trim_matches('"');
    a.starts_with("::")
        || a.get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("shell:"))
}

fn forward_log() -> std::path::PathBuf {
    std::env::temp_dir().join("fileshelf-forward.txt")
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// True when `arg` was forwarded to Explorer within the last 5 seconds (loop guard).
pub fn forwarded_recently(arg: &str) -> bool {
    forwarded_within(&forward_log(), arg, now_ms(), 5_000)
}

/// Records that `arg` is being handed to Explorer.
pub fn note_forward(arg: &str) {
    note_in(&forward_log(), arg, now_ms());
}

fn forwarded_within(log: &std::path::Path, arg: &str, now: u128, window_ms: u128) -> bool {
    let Ok(text) = std::fs::read_to_string(log) else {
        return false;
    };
    text.lines().filter_map(|l| l.split_once('\t')).any(|(t, a)| {
        a == arg
            && t.parse::<u128>()
                .is_ok_and(|t| now.saturating_sub(t) <= window_ms)
    })
}

fn note_in(log: &std::path::Path, arg: &str, now: u128) {
    let old = std::fs::read_to_string(log).unwrap_or_default();
    let mut lines: Vec<&str> = old.lines().filter(|l| !l.is_empty()).collect();
    let keep = lines.len().saturating_sub(7);
    lines.drain(..keep);
    let mut out: String = lines.iter().map(|l| format!("{l}\n")).collect();
    out.push_str(&format!("{now}\t{arg}\n"));
    let _ = std::fs::write(log, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_folder_handler_take_over_and_restore() {
        let root = format!(r"Software\fe-test-handler-{}\Classes", std::process::id());
        let base = CURRENT_USER.create(&root).unwrap();
        assert_eq!(other_folder_handler(&root), None);
        base.create(r"Directory\shell")
            .unwrap()
            .set_string("", "open")
            .unwrap();
        base.create(r"Directory\shell\open\command")
            .unwrap()
            .set_string("", r#""E:\apps\other\OtherFM.exe" "%1""#)
            .unwrap();
        let h = other_folder_handler(&root).unwrap();
        assert_eq!(
            h.program,
            Some(std::path::PathBuf::from(r"E:\apps\other\OtherFM.exe"))
        );
        take_over_folders(r"C:\x\fileshelf.exe", &root).unwrap();
        assert_eq!(other_folder_handler(&root), None);
        // Repeated take_over_folders must not overwrite the original backup
        take_over_folders(r"C:\x\fileshelf.exe", &root).unwrap();
        disable(&root).unwrap();
        assert_eq!(
            other_folder_handler(&root).map(|h| h.command),
            Some(r#""E:\apps\other\OtherFM.exe" "%1""#.to_string())
        );
        let _ = CURRENT_USER.remove_tree(root.trim_end_matches(r"\Classes"));
    }

    #[test]
    fn enable_disable_heal_in_scratch_key() {
        let root = format!(r"Software\fe-test-fm-{}\Classes", std::process::id());
        enable(r"C:\x\fileshelf.exe", &root).unwrap();
        assert!(is_enabled(&root));
        let k = CURRENT_USER
            .open(format!(r"{root}\{WIN_E_CLSID}\shell\opennewwindow\command"))
            .unwrap();
        assert_eq!(k.get_string("").unwrap(), "\"C:\\x\\fileshelf.exe\"");
        assert_eq!(
            verb_command(&root, &format!(r"{RECYCLE_BIN_CLSID}\shell\open")).as_deref(),
            Some(r#""C:\x\fileshelf.exe" "shell:RecycleBinFolder""#)
        );
        assert_eq!(
            verb_command(&root, &format!(r"{THIS_PC_CLSID}\shell\open")).as_deref(),
            Some(r#""C:\x\fileshelf.exe" "shell:MyComputerFolder""#)
        );
        assert!(app_registered(r"C:\x\fileshelf.exe", &root));

        // Missing open verb while explore verb is ours -> healed
        let base = CURRENT_USER.create(&root).unwrap();
        let _ = base.remove_tree(r"Folder\shell\open\command");
        assert!(!is_enabled(&root));
        let me = std::env::current_exe().unwrap();
        let fake = std::env::temp_dir().join(format!("fileshelf-heal-{}.exe", std::process::id()));
        std::fs::copy(&me, &fake).unwrap();
        assert!(heal(&fake.display().to_string(), &root));
        assert!(is_enabled(&root));
        let _ = std::fs::remove_file(&fake);

        disable(&root).unwrap();
        assert!(!is_enabled(&root));
        assert!(CURRENT_USER.open(format!(r"{root}\{PROGID}")).is_err());
        assert!(CURRENT_USER.open(format!(r"{root}\{URL_PROGID}")).is_err());

        // Another app's shell class verbs survive disable()
        set_command(
            &base,
            &format!(r"{RECYCLE_BIN_CLSID}\shell\open\command"),
            r"C:\other\other.exe",
        )
        .unwrap();
        disable(&root).unwrap();
        assert_eq!(
            verb_command(&root, &format!(r"{RECYCLE_BIN_CLSID}\shell\open")).as_deref(),
            Some(r"C:\other\other.exe")
        );

        let _ = CURRENT_USER.remove_tree(format!(r"Software\fe-test-fm-{}", std::process::id()));

        assert!(should_forward_to_explorer(
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}"
        ));
        assert!(is_shell_place("Shell:Fonts"));
        assert!(!should_forward_to_explorer(r"C:\Windows"));
    }

    #[test]
    fn forward_loop_guard() {
        let log = std::env::temp_dir().join(format!("fe-fwd-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&log);
        assert!(!forwarded_within(&log, r"\\nas", 1_000, 5_000));
        note_in(&log, r"\\nas", 1_000);
        assert!(forwarded_within(&log, r"\\nas", 4_000, 5_000));
        assert!(!forwarded_within(&log, r"\\nas", 9_000, 5_000));
        assert!(!forwarded_within(&log, r"\\other", 2_000, 5_000));
        let _ = std::fs::remove_file(&log);
    }
}
