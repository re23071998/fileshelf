//! `.lnk` shortcut creation and resolution via `IShellLinkW` + `IPersistFile`.
//! Blocking COM calls — invoke off the UI thread.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::core::{Interface, PCWSTR};

use crate::fileops::unique_name;
use crate::shell::ensure_com;
use crate::wide::{from_wide, shell_name};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortcutInfo {
    /// Empty when the target is not a file-system path (e.g. a Control Panel item).
    pub target: PathBuf,
    pub args: String,
    pub working_dir: PathBuf,
    pub icon: String,
    pub icon_index: i32,
}

/// Returns `true` if `path` has a `.lnk` extension (case-insensitive).
pub fn is_shortcut(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

/// Resolve a `.lnk` file into its target path, arguments, working directory, and icon.
pub fn resolve(path: &Path) -> anyhow::Result<ShortcutInfo> {
    ensure_com();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = link.cast()?;
        let w = shell_name(path);
        file.Load(PCWSTR(w.as_ptr()), STGM_READ)?;

        let mut buf = vec![0u16; 32768];
        let mut fd = WIN32_FIND_DATAW::default();
        let _ = link.GetPath(&mut buf, &mut fd, 0);
        let target = from_wide(&buf);
        buf.fill(0);
        let _ = link.GetArguments(&mut buf);
        let args = from_wide(&buf);
        buf.fill(0);
        let _ = link.GetWorkingDirectory(&mut buf);
        let working_dir = from_wide(&buf);
        buf.fill(0);
        let mut icon_index = 0i32;
        let _ = link.GetIconLocation(&mut buf, &mut icon_index);
        let icon = from_wide(&buf);

        Ok(ShortcutInfo {
            target: target.into(),
            args,
            working_dir: working_dir.into(),
            icon,
            icon_index,
        })
    }
}

/// Create (or overwrite) a `.lnk` shortcut at `link_path` pointing to `target`.
pub fn create(link_path: &Path, target: &Path) -> anyhow::Result<()> {
    ensure_com();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let t = shell_name(target);
        link.SetPath(PCWSTR(t.as_ptr()))?;
        let dir = if target.is_dir() {
            Some(target)
        } else {
            target.parent()
        };
        if let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
            let dw = shell_name(d);
            let _ = link.SetWorkingDirectory(PCWSTR(dw.as_ptr()));
        }
        let file: IPersistFile = link.cast()?;
        let l = shell_name(link_path);
        file.Save(PCWSTR(l.as_ptr()), true)?;
    }
    Ok(())
}

/// Create a unique `<name> - Shortcut.lnk` in `dest_dir` pointing to `target`.
pub fn create_shortcut_in(dest_dir: &Path, target: &Path) -> anyhow::Result<PathBuf> {
    let base_name = target
        .file_stem()
        .or_else(|| target.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Shortcut".to_string());
    let link_path = unique_name(dest_dir, &format!("{base_name} - Shortcut"), ".lnk");
    create(&link_path, target)?;
    Ok(link_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_and_resolve_shortcut_roundtrip() {
        let base = std::env::temp_dir().join(format!("fe-lnk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let target = base.join("sample.txt");
        std::fs::write(&target, "hello").unwrap();

        let lnk = create_shortcut_in(&base, &target).unwrap();
        assert!(is_shortcut(&lnk));
        assert!(lnk.exists());

        let info = resolve(&lnk).unwrap();
        assert_eq!(
            info.target.to_string_lossy().to_lowercase(),
            target.to_string_lossy().to_lowercase()
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
