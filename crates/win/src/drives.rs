use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use fe_core::{DriveInfo, DriveKind};
use windows::Win32::Foundation::{ERROR_NOT_READY, GetLastError};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows::core::PCWSTR;
use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

use crate::wide::{from_wide, wide};

const DRIVE_UNKNOWN: u32 = 0;
const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

const NETWORK_WAIT: Duration = Duration::from_millis(400);

/// Cheap bitmask of currently mounted logical drives (bit 0 = A:, ..., bit 25 = Z:).
pub fn drive_mask() -> u32 {
    unsafe { GetLogicalDrives() }
}

/// Bitmask of drives hidden by Windows Group Policy (`Policies\Explorer\NoDrives`).
fn policy_hidden_mask() -> u32 {
    const SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    let user = CURRENT_USER
        .open(SUBKEY)
        .ok()
        .and_then(|k| k.get_u32("NoDrives").ok())
        .unwrap_or(0);
    let machine = LOCAL_MACHINE
        .open(SUBKEY)
        .ok()
        .and_then(|k| k.get_u32("NoDrives").ok())
        .unwrap_or(0);
    user | machine
}

fn drive_kind(root_wide: &[u16]) -> DriveKind {
    match unsafe { GetDriveTypeW(PCWSTR(root_wide.as_ptr())) } {
        DRIVE_FIXED => DriveKind::Fixed,
        DRIVE_REMOVABLE => DriveKind::Removable,
        DRIVE_REMOTE => DriveKind::Network,
        DRIVE_CDROM => DriveKind::Optical,
        DRIVE_RAMDISK => DriveKind::RamDisk,
        DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR | _ => DriveKind::Unknown,
    }
}

fn query_volume(root: PathBuf, kind: DriveKind) -> DriveInfo {
    let root_wide = wide(OsStr::new(&root));
    let mut vol_buf = [0u16; 261];
    let mut fs_buf = [0u16; 64];

    let mut label = String::new();
    let mut fs_name = String::new();
    let mut no_media = false;

    let vol_ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(root_wide.as_ptr()),
            Some(&mut vol_buf),
            None,
            None,
            None,
            Some(&mut fs_buf),
        )
    };

    if vol_ok.is_ok() {
        label = from_wide(&vol_buf);
        fs_name = from_wide(&fs_buf);
    } else {
        let err = unsafe { GetLastError() };
        if err == ERROR_NOT_READY && matches!(kind, DriveKind::Removable | DriveKind::Optical) {
            no_media = true;
        }
    }

    let mut free_available = 0u64;
    let mut total_bytes = 0u64;
    let mut total_free = 0u64;
    if !no_media {
        unsafe {
            let _ = GetDiskFreeSpaceExW(
                PCWSTR(root_wide.as_ptr()),
                Some(&mut free_available),
                Some(&mut total_bytes),
                Some(&mut total_free),
            );
        }
    }

    DriveInfo::new(root, label, total_bytes, free_available)
        .kind_set(kind)
        .fs_name_set(fs_name)
        .no_media_set(no_media)
}

/// Enumerate visible Windows logical drives in parallel, timing out offline network
/// drives after 400ms so the sidebar never stalls.
pub fn visible_drives() -> Vec<DriveInfo> {
    let mask = drive_mask() & !policy_hidden_mask();
    let mut handles = Vec::new();

    for bit in 0..26u8 {
        if (mask & (1u32 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit) as char;
        let root = PathBuf::from(format!("{letter}:\\"));
        let root_wide = wide(OsStr::new(&root));
        let kind = drive_kind(&root_wide);

        let (tx, rx) = mpsc::channel();
        let root_clone = root.clone();
        thread::spawn(move || {
            let _ = tx.send(query_volume(root_clone, kind));
        });
        handles.push((root, kind, rx));
    }

    let mut drives = Vec::with_capacity(handles.len());
    for (root, kind, rx) in handles {
        let info = if kind == DriveKind::Network {
            rx.recv_timeout(NETWORK_WAIT)
                .unwrap_or_else(|_| DriveInfo::new(root, "", 0, 0).kind_set(kind))
        } else {
            rx.recv()
                .unwrap_or_else(|_| DriveInfo::new(root, "", 0, 0).kind_set(kind))
        };
        if !info.no_media() {
            drives.push(info);
        }
    }

    drives
}
