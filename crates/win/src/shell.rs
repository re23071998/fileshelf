use std::path::Path;
use std::thread;

use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::Shell::{SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::wide::wide;

/// Open a file or launch an executable via Windows `ShellExecuteExW` on a helper thread
/// so modal shell dialogs or COM message pumps never re-enter GPUI's UI thread.
pub fn open_path(path: &Path) {
    let path_owned = path.to_path_buf();
    let _ = thread::Builder::new()
        .name("fe-shell-open".to_string())
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let file_wide = wide(path_owned.as_os_str());
            let dir_wide = path_owned.parent().map(|p| wide(p.as_os_str()));
            let mut info = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_INVOKEIDLIST,
                lpFile: PCWSTR(file_wide.as_ptr()),
                lpDirectory: dir_wide
                    .as_ref()
                    .map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            let _ = ShellExecuteExW(&mut info);
        });
}
