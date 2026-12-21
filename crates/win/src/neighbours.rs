//! Launch Windows packaged media apps (Photos, Media Player, Movies & TV) with
//! `LauncherOptions.NeighboringFilesQuery` so Previous/Next walks the folder in
//! the active sort order.
//!
//! Uses a short-lived helper invocation of the current executable (`--open-with-folder`)
//! because `StorageFileQueryResult` is a WinRT object owned by the launching process;
//! once the helper exits immediately after launching, Photos falls back to enumerating
//! the folder itself and populates the full filmstrip.

use std::path::Path;

use fe_core::SortField;
use windows::Storage::Search::{CommonFileQuery, FolderDepth, QueryOptions, SortEntry};
use windows::Storage::{StorageFile, StorageFolder};
use windows::System::{Launcher, LauncherOptions};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_PROGID, AssocQueryStringW};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};
use windows_collections::IIterable;

use crate::wide::{from_wide, wide};

/// CLI flag passed to the short-lived helper invocation:
/// `file-explorer-re.exe --open-with-folder <file> <sort_property> <1|0>`
pub const ARG: &str = "--open-with-folder";

/// Returns `true` if `path`'s default Windows file association is a packaged media app
/// that understands `NeighboringFilesQuery` (Photos, Photos Legacy, Media Player, Movies & TV).
pub fn opens_in_packaged_app(path: &Path) -> bool {
    let Some(ext) = path.extension() else {
        return false;
    };
    let ext_str = format!(".{}", ext.to_string_lossy());
    let ext_w = wide(std::ffi::OsStr::new(&ext_str));
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_IGNOREUNKNOWN,
            ASSOCSTR_PROGID,
            PCWSTR(ext_w.as_ptr()),
            w!("open"),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    if ok.is_err() {
        return false;
    }
    let progid = from_wide(&buf);
    if !is_packaged_progid(&progid) {
        return false;
    }
    windows_registry::CLASSES_ROOT
        .open(format!(r"{progid}\Application"))
        .and_then(|key| key.get_string("AppUserModelID"))
        .is_ok_and(|id| walks_its_neighbours(&id))
}

/// Packaged Microsoft media app families that consume `NeighboringFilesQuery`.
pub fn walks_its_neighbours(aumid: &str) -> bool {
    let family = aumid.split('!').next().unwrap_or("").to_ascii_lowercase();
    [
        "microsoft.windows.photos_",
        "microsoft.photoslegacy_",
        "microsoft.zunemusic_",
        "microsoft.zunevideo_",
    ]
    .iter()
    .any(|prefix| family.starts_with(prefix))
}

/// Returns `true` if `progid` starts with ASCII `AppX` (case-insensitive) and has a suffix.
pub fn is_packaged_progid(progid: &str) -> bool {
    let b = progid.as_bytes();
    b.len() > 4 && b[..4].eq_ignore_ascii_case(b"appx")
}

/// Map a `fe_core::SortField` to its Windows property name for `NeighboringFilesQuery`.
pub fn sort_property(field: SortField) -> &'static str {
    match field {
        SortField::Modified => "System.DateModified",
        SortField::Created => "System.DateCreated",
        SortField::Size => "System.Size",
        SortField::Type => "System.ItemTypeText",
        SortField::Name => "System.ItemNameDisplay",
    }
}

/// Spawn a short-lived helper copy of the current executable to launch `path` with its
/// neighboring files query in the requested sort order.
pub fn launch(path: &Path, property: &str, ascending: bool) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;

    let exe = std::env::current_exe()?;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = std::process::Command::new(exe)
        .arg(ARG)
        .arg(path)
        .arg(property)
        .arg(if ascending { "1" } else { "0" })
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(anyhow::anyhow!("neighbor launcher helper exited with {status}"))
            };
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            anyhow::bail!("neighbor launcher helper timed out");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Entry point when the executable is invoked with [`ARG`].
/// Returns the process exit code so `main()` can exit immediately.
pub fn helper_main() -> i32 {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let (Some(path), Some(property), Some(asc)) = (args.get(2), args.get(3), args.get(4)) else {
        return 2;
    };
    let property = property.to_string_lossy();
    match launch_in_this_process(Path::new(path), &property, asc.to_string_lossy() == "1") {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// Execute the WinRT `Launcher::LaunchFileWithOptionsAsync` call on a fresh MTA thread.
pub fn launch_in_this_process(path: &Path, property: &str, ascending: bool) -> anyhow::Result<()> {
    let (path, property) = (path.to_path_buf(), property.to_string());
    std::thread::spawn(move || {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let res = launch_here(&path, &property, ascending);
        unsafe { CoUninitialize() };
        res
    })
    .join()
    .map_err(|_| anyhow::anyhow!("neighbor launcher thread panicked"))?
}

fn launch_here(path: &Path, property: &str, ascending: bool) -> anyhow::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("path has no parent folder"))?;
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.join()?;
    let folder = StorageFolder::GetFolderFromPathAsync(&HSTRING::from(dir.as_os_str()))?.join()?;
    let no_filter: IIterable<HSTRING> = Vec::<HSTRING>::new().into();
    let options = QueryOptions::CreateCommonFileQuery(CommonFileQuery::DefaultQuery, &no_filter)?;
    options.SetFolderDepth(FolderDepth::Shallow)?;
    let order = options.SortOrder()?;
    order.Clear()?;
    order.Append(&SortEntry {
        PropertyName: HSTRING::from(property),
        AscendingOrder: ascending,
    })?;
    let query = folder.CreateFileQueryWithOptions(&options)?;
    let launch = LauncherOptions::new()?;
    launch.SetNeighboringFilesQuery(&query)?;
    if Launcher::LaunchFileWithOptionsAsync(&file, &launch)?.join()? {
        Ok(())
    } else {
        anyhow::bail!("Launcher::LaunchFileWithOptionsAsync returned false")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_progid_and_aumid_matching() {
        assert!(is_packaged_progid("AppX43hnxtbyyps62jhe9sqpdzxn1790zetc"));
        assert!(is_packaged_progid("appx6eg8h5sxqq90pv53845wmnbewywdqq5h"));
        assert!(!is_packaged_progid("jpegfile"));
        assert!(!is_packaged_progid("AppX"));
        assert!(!is_packaged_progid(""));
        assert!(!is_packaged_progid("嘉立创EDA.eprj2"));

        assert!(walks_its_neighbours("Microsoft.Windows.Photos_8wekyb3d8bbwe!App"));
        assert!(walks_its_neighbours("Microsoft.PhotosLegacy_8wekyb3d8bbwe!App"));
        assert!(walks_its_neighbours("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"));
        assert!(walks_its_neighbours("Microsoft.ZuneVideo_8wekyb3d8bbwe!Microsoft.ZuneVideo"));
        assert!(!walks_its_neighbours("SomeOtherApp_xxxx!App"));
        assert!(!walks_its_neighbours(""));
    }
}
