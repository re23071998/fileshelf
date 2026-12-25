use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use fe_core::{DriveInfo, DriveKind};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_READY, ERROR_SUCCESS, GENERIC_READ,
    GENERIC_WRITE, GetLastError, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
    QueryDosDeviceW,
};
use windows::Win32::Storage::Vhd::{
    ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME, ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY,
    AttachVirtualDisk, DETACH_VIRTUAL_DISK_FLAG_NONE, DetachVirtualDisk,
    GET_STORAGE_DEPENDENCY_FLAG, GET_STORAGE_DEPENDENCY_FLAG_DISK_HANDLE,
    GET_STORAGE_DEPENDENCY_FLAG_HOST_VOLUMES, GetStorageDependencyInformation,
    GetVirtualDiskPhysicalPath, OPEN_VIRTUAL_DISK_FLAG_NONE, OpenVirtualDisk,
    STORAGE_DEPENDENCY_INFO, STORAGE_DEPENDENCY_INFO_VERSION_2, VIRTUAL_DISK_ACCESS_DETACH,
    VIRTUAL_DISK_ACCESS_READ, VIRTUAL_STORAGE_TYPE, VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
    VIRTUAL_STORAGE_TYPE_DEVICE_UNKNOWN, VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, CMF_NORMAL, CMINVOKECOMMANDINFO, IContextMenu, IShellItem,
    SHCreateItemFromParsingName,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};
use windows::core::{GUID, PCSTR, PCWSTR, PWSTR};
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

/// Whether `path` is a Windows-mountable disc image (`.iso`, `.img`).
pub fn is_disc_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("iso") || ext.eq_ignore_ascii_case("img"))
}

fn query_dos_device(name: &str) -> Option<String> {
    let name_w = wide(OsStr::new(name));
    let mut buf = [0u16; 512];
    let len = unsafe { QueryDosDeviceW(PCWSTR(name_w.as_ptr()), Some(&mut buf)) };
    if len == 0 {
        return None;
    }
    let s = from_wide(&buf);
    if s.is_empty() { None } else { Some(s) }
}

fn drive_for_device_path(target_device: &str) -> Option<char> {
    let mask = drive_mask();
    for bit in 0..26u32 {
        if (mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let drive = format!("{letter}:");
        if let Some(dev) = query_dos_device(&drive) {
            if dev.eq_ignore_ascii_case(target_device) {
                return Some(letter);
            }
        }
    }
    None
}

fn drive_for_physical_path(phys: &str) -> Option<PathBuf> {
    let dos_name = phys
        .strip_prefix(r"\\.\")
        .or_else(|| phys.strip_prefix(r"\\?\"))
        .unwrap_or(phys);
    let target_device = query_dos_device(dos_name)?;
    drive_for_device_path(&target_device).map(|letter| PathBuf::from(format!("{letter}:\\")))
}

fn first_drive_in_mask(mask: u32) -> Option<PathBuf> {
    for bit in 0..26u32 {
        if (mask & (1 << bit)) != 0 {
            let letter = (b'A' + bit as u8) as char;
            return Some(PathBuf::from(format!("{letter}:\\")));
        }
    }
    None
}

fn physical_path_of(handle: HANDLE) -> Option<String> {
    let mut buf = [0u16; 260];
    let mut bytes = (buf.len() * 2) as u32;
    let rc = unsafe { GetVirtualDiskPhysicalPath(handle, &mut bytes, PWSTR(buf.as_mut_ptr())) };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let s = from_wide(&buf);
    if s.is_empty() { None } else { Some(s) }
}

fn pwstr_to_string(ptr: PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { ptr.to_string() }.unwrap_or_default()
}

fn resolve_backing_path(host_vol: &str, rel_path: &str) -> Option<String> {
    if rel_path.is_empty() {
        return None;
    }
    if host_vol.is_empty() {
        if rel_path.len() > 12 && rel_path[..12].eq_ignore_ascii_case(r"\Device\Mup\") {
            return Some(format!(r"\\{}", &rel_path[12..]));
        }
        return Some(rel_path.to_string());
    }
    let rel_trimmed = rel_path.trim_start_matches('\\');
    if host_vol.len() >= 8 && host_vol[..8].eq_ignore_ascii_case(r"\Device\") {
        let dev = host_vol.trim_end_matches('\\');
        if let Some(letter) = drive_for_device_path(dev) {
            return Some(format!(r"{letter}:\{rel_trimmed}"));
        }
        return Some(format!(r"\\?\GLOBALROOT{dev}\{rel_trimmed}"));
    }
    Some(format!(r"{}\{rel_trimmed}", host_vol.trim_end_matches('\\')))
}

fn query_storage_dependency(
    handle: HANDLE,
    flags: GET_STORAGE_DEPENDENCY_FLAG,
) -> Option<(VIRTUAL_STORAGE_TYPE, String)> {
    let min_words = std::mem::size_of::<STORAGE_DEPENDENCY_INFO>().div_ceil(8).max(128);
    let mut buf = vec![0u64; min_words];

    loop {
        let buf_bytes = (buf.len() * std::mem::size_of::<u64>()) as u32;
        let info_ptr = buf.as_mut_ptr() as *mut STORAGE_DEPENDENCY_INFO;
        unsafe {
            (*info_ptr).Version = STORAGE_DEPENDENCY_INFO_VERSION_2;
        }
        let mut size_used = 0u32;
        let rc = unsafe {
            GetStorageDependencyInformation(handle, flags, buf_bytes, info_ptr, Some(&mut size_used))
        };
        if rc == ERROR_INSUFFICIENT_BUFFER && size_used > buf_bytes {
            buf.resize((size_used as usize).div_ceil(8), 0);
            continue;
        }
        if rc != ERROR_SUCCESS {
            return None;
        }
        let count = unsafe { (*info_ptr).NumberEntries } as usize;
        if count == 0 {
            return None;
        }
        let entries_ptr = unsafe { (*info_ptr).Anonymous.Version2Entries.as_ptr() };
        for i in 0..count {
            let entry = unsafe { &*entries_ptr.add(i) };
            let host_vol = pwstr_to_string(entry.HostVolumeName);
            let rel_path = pwstr_to_string(entry.DependentVolumeRelativePath);
            if let Some(full_path) = resolve_backing_path(&host_vol, &rel_path) {
                return Some((entry.VirtualStorageType, full_path));
            }
        }
        return None;
    }
}

fn virtual_disk_backing_for_volume(handle: HANDLE) -> Option<(VIRTUAL_STORAGE_TYPE, String)> {
    query_storage_dependency(handle, GET_STORAGE_DEPENDENCY_FLAG_HOST_VOLUMES).or_else(|| {
        query_storage_dependency(
            handle,
            GET_STORAGE_DEPENDENCY_FLAG_HOST_VOLUMES | GET_STORAGE_DEPENDENCY_FLAG_DISK_HANDLE,
        )
    })
}

/// If `letter` corresponds to a Windows-mounted virtual disc image (`.iso`, `.img`, `.vhd`,
/// `.vhdx`), detaches it via `DetachVirtualDisk` so Windows removes the virtual drive device
/// completely (matching Windows File Explorer's Eject behavior).
/// Returns `Ok(true)` if a virtual disk was detached, or `Ok(false)` if the drive is not a
/// virtual disk.
fn try_detach_virtual_disk(letter: char) -> anyhow::Result<bool> {
    let volume = format!(r"\\.\{letter}:");
    let volume_w = wide(OsStr::new(&volume));
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;

    let vol_handle = unsafe {
        CreateFileW(
            PCWSTR(volume_w.as_ptr()),
            GENERIC_READ.0,
            share,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .or_else(|_| {
            CreateFileW(
                PCWSTR(volume_w.as_ptr()),
                0,
                share,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        })
    };
    let Ok(vol_handle) = vol_handle else {
        return Ok(false);
    };

    let backing = virtual_disk_backing_for_volume(vol_handle);
    // Close our volume handle before detaching so it does not keep the virtual drive busy.
    unsafe {
        let _ = CloseHandle(vol_handle);
    }

    let Some((storage_type, backing_path)) = backing else {
        return Ok(false);
    };

    let path_w = wide(OsStr::new(&backing_path));
    let auto_type = VIRTUAL_STORAGE_TYPE {
        DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_UNKNOWN,
        VendorId: GUID::zeroed(),
    };
    let mut vdisk_handle = HANDLE::default();
    let attempts = [
        (&storage_type, VIRTUAL_DISK_ACCESS_DETACH),
        (&auto_type, VIRTUAL_DISK_ACCESS_DETACH),
        (&storage_type, VIRTUAL_DISK_ACCESS_READ),
        (&auto_type, VIRTUAL_DISK_ACCESS_READ),
    ];
    let mut open_rc = ERROR_SUCCESS;
    for (vtype, access) in attempts {
        vdisk_handle = HANDLE::default();
        open_rc = unsafe {
            OpenVirtualDisk(
                vtype,
                PCWSTR(path_w.as_ptr()),
                access,
                OPEN_VIRTUAL_DISK_FLAG_NONE,
                None,
                &mut vdisk_handle,
            )
        };
        if open_rc == ERROR_SUCCESS && !vdisk_handle.is_invalid() {
            break;
        }
    }
    if open_rc != ERROR_SUCCESS || vdisk_handle.is_invalid() {
        anyhow::bail!(
            "Could not open virtual disc image for drive {letter}: (Windows error {})",
            open_rc.0
        );
    }

    let detach_rc = unsafe { DetachVirtualDisk(vdisk_handle, DETACH_VIRTUAL_DISK_FLAG_NONE, 0) };
    unsafe {
        let _ = CloseHandle(vdisk_handle);
    }
    if detach_rc != ERROR_SUCCESS {
        anyhow::bail!(
            "Could not detach virtual drive {letter}: (Windows error {})",
            detach_rc.0
        );
    }

    wait_for_drive_removal(letter);
    Ok(true)
}

fn wait_for_drive_removal(letter: char) {
    let bit = 1u32 << (letter.to_ascii_uppercase() as u8 - b'A');
    for _ in 0..40 {
        if (drive_mask() & bit) == 0 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn wait_for_drive_ejected(letter: char) {
    let bit = 1u32 << (letter.to_ascii_uppercase() as u8 - b'A');
    let root_w = wide(OsStr::new(&format!("{letter}:\\")));
    let mut vol_buf = [0u16; 261];
    for _ in 0..40 {
        if (drive_mask() & bit) == 0 {
            break;
        }
        let vol_ok = unsafe {
            GetVolumeInformationW(
                PCWSTR(root_w.as_ptr()),
                Some(&mut vol_buf),
                None,
                None,
                None,
                None,
            )
        };
        if vol_ok.is_err() && unsafe { GetLastError() } == ERROR_NOT_READY {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Invokes the Windows Shell `"eject"` verb on `{letter}:\` via `IContextMenu::InvokeCommand`
/// on the shell STA lane, matching Windows File Explorer's right-click Eject behavior
/// (including the native "Safe to Remove Hardware" notification for USB drives).
fn try_shell_eject_drive(letter: char) -> bool {
    let (tx, rx) = mpsc::channel();
    crate::sta::run(move |hwnd| {
        let ok = (|| -> windows::core::Result<()> {
            let drive = format!("{letter}:\\");
            let drive_w = wide(OsStr::new(&drive));
            let item: IShellItem = unsafe {
                SHCreateItemFromParsingName(PCWSTR(drive_w.as_ptr()), None)?
            };
            let ctx_menu: IContextMenu = unsafe { item.BindToHandler(None, &BHID_SFUIObject)? };
            let hmenu = unsafe { CreatePopupMenu()? };
            let res = unsafe {
                let query_res = ctx_menu.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL);
                let invoke_res = if query_res.is_ok() {
                    let info = CMINVOKECOMMANDINFO {
                        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                        hwnd,
                        lpVerb: PCSTR(c"eject".as_ptr() as *const u8),
                        nShow: SW_SHOWNORMAL.0,
                        ..Default::default()
                    };
                    ctx_menu.InvokeCommand(&info)
                } else {
                    Err(query_res.into())
                };
                let _ = DestroyMenu(hmenu);
                invoke_res
            };
            res
        })()
        .is_ok();
        let _ = tx.send(ok);
    });

    if rx.recv().unwrap_or(false) {
        wait_for_drive_ejected(letter);
        true
    } else {
        false
    }
}

/// Mounts a disc image (`.iso` / `.img`) via Windows' native `VirtDisk` API (read-only,
/// permanent lifetime so it stays mounted under This PC until ejected) and returns its
/// mounted drive root (e.g. `E:\`). If the image is already mounted, returns its existing
/// drive root.
pub fn mount_disc_image(path: &Path) -> anyhow::Result<PathBuf> {
    let raw = path.to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let path_w = wide(OsStr::new(clean));

    let mut handle = HANDLE::default();
    let iso_type = VIRTUAL_STORAGE_TYPE {
        DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
        VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    let mut open_rc = unsafe {
        OpenVirtualDisk(
            &iso_type,
            PCWSTR(path_w.as_ptr()),
            VIRTUAL_DISK_ACCESS_READ,
            OPEN_VIRTUAL_DISK_FLAG_NONE,
            None,
            &mut handle,
        )
    };
    if open_rc != ERROR_SUCCESS {
        let auto_type = VIRTUAL_STORAGE_TYPE {
            DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_UNKNOWN,
            VendorId: GUID::zeroed(),
        };
        open_rc = unsafe {
            OpenVirtualDisk(
                &auto_type,
                PCWSTR(path_w.as_ptr()),
                VIRTUAL_DISK_ACCESS_READ,
                OPEN_VIRTUAL_DISK_FLAG_NONE,
                None,
                &mut handle,
            )
        };
    }
    if open_rc != ERROR_SUCCESS || handle.is_invalid() {
        anyhow::bail!("Could not open disc image (Windows error {})", open_rc.0);
    }

    let before_mask = drive_mask();
    let attach_rc = unsafe {
        AttachVirtualDisk(
            handle,
            None,
            ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME,
            0,
            None,
            None,
        )
    };

    let mut mounted = None;
    // Poll briefly while Windows PnP assigns a drive letter to the attached virtual optical drive.
    for _ in 0..40 {
        if let Some(phys) = physical_path_of(handle) {
            if let Some(drive) = drive_for_physical_path(&phys) {
                mounted = Some(drive);
                break;
            }
        }
        let new_drives = drive_mask() & !before_mask;
        if new_drives != 0 {
            if let Some(drive) = first_drive_in_mask(new_drives) {
                thread::sleep(Duration::from_millis(80));
                mounted = Some(drive);
                break;
            }
        }
        if attach_rc != ERROR_SUCCESS {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }

    unsafe {
        let _ = CloseHandle(handle);
    }

    if let Some(drive) = mounted {
        return Ok(drive);
    }
    if attach_rc != ERROR_SUCCESS {
        anyhow::bail!("Could not mount disc image (Windows error {})", attach_rc.0);
    }
    anyhow::bail!("Disc image mounted, but Windows did not assign a drive letter")
}

/// Ejects a removable drive or mounted disc image (`root`, e.g. `E:\`).
/// - Windows-mounted virtual disc images (`.iso`/`.img`/`.vhd`) are detached via `VirtDisk`
///   so the virtual optical drive device is removed from File Explorer.
/// - Physical removable/optical drives invoke the Windows Shell `"eject"` verb so Windows
///   handles ejection identically to File Explorer (including the "Safe to Remove Hardware"
///   notification for USB drives).
/// - Falls back to locking/dismounting the volume and sending `IOCTL_STORAGE_EJECT_MEDIA` if
///   the shell verb is unavailable.
pub fn eject_drive(root: &Path) -> anyhow::Result<()> {
    const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
    const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
    const IOCTL_STORAGE_MEDIA_REMOVAL: u32 = 0x002D_4804;
    const IOCTL_STORAGE_EJECT_MEDIA: u32 = 0x002D_4808;

    let s = root.to_string_lossy();
    let letter = s
        .chars()
        .next()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_uppercase())
        .ok_or_else(|| anyhow::anyhow!("Invalid drive path: {}", root.display()))?;

    if try_detach_virtual_disk(letter)? {
        return Ok(());
    }

    if try_shell_eject_drive(letter) {
        return Ok(());
    }

    let volume = format!(r"\\.\{letter}:");
    let volume_w = wide(OsStr::new(&volume));

    let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
    let handle = unsafe {
        CreateFileW(
            PCWSTR(volume_w.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            share,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .or_else(|_| {
            CreateFileW(
                PCWSTR(volume_w.as_ptr()),
                GENERIC_READ.0,
                share,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        })
    }
    .map_err(|e| anyhow::anyhow!("Could not open drive {letter}: ({e})"))?;

    let mut bytes_returned = 0u32;
    let eject_res = unsafe {
        // Best-effort lock & dismount so removable drives flush cleanly.
        let _ = DeviceIoControl(
            handle,
            FSCTL_LOCK_VOLUME,
            None,
            0,
            None,
            0,
            Some(&mut bytes_returned),
            None,
        );
        let _ = DeviceIoControl(
            handle,
            FSCTL_DISMOUNT_VOLUME,
            None,
            0,
            None,
            0,
            Some(&mut bytes_returned),
            None,
        );
        let prevent: u8 = 0;
        let _ = DeviceIoControl(
            handle,
            IOCTL_STORAGE_MEDIA_REMOVAL,
            Some(&prevent as *const u8 as *const std::ffi::c_void),
            1,
            None,
            0,
            Some(&mut bytes_returned),
            None,
        );
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_EJECT_MEDIA,
            None,
            0,
            None,
            0,
            Some(&mut bytes_returned),
            None,
        )
    };

    unsafe {
        let _ = CloseHandle(handle);
    }

    eject_res.map_err(|e| anyhow::anyhow!("Could not eject drive {letter}: ({e})"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_backing_path_handles_volume_guid_and_unc() {
        assert_eq!(
            resolve_backing_path(
                r"\\?\Volume{12345678-1234-1234-1234-1234567890ab}\",
                r"\Users\alice\Downloads\disc.iso",
            )
            .as_deref(),
            Some(r"\\?\Volume{12345678-1234-1234-1234-1234567890ab}\Users\alice\Downloads\disc.iso")
        );
        assert_eq!(
            resolve_backing_path(
                r"\\?\Volume{12345678-1234-1234-1234-1234567890ab}",
                r"disc.iso",
            )
            .as_deref(),
            Some(r"\\?\Volume{12345678-1234-1234-1234-1234567890ab}\disc.iso")
        );
        assert_eq!(
            resolve_backing_path("", r"\Device\Mup\server\share\disc.iso").as_deref(),
            Some(r"\\server\share\disc.iso")
        );
        assert_eq!(resolve_backing_path(r"C:\", ""), None);
    }
}
