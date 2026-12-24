use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::Duration;

use fe_core::{DriveInfo, DriveKind};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_NOT_READY, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, OPEN_EXISTING,
    QueryDosDeviceW,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{GUID, PCWSTR, s, w};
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

#[repr(C)]
struct VirtualStorageType {
    device_id: u32,
    vendor_id: GUID,
}

type OpenVirtualDiskFn = unsafe extern "system" fn(
    virtual_storage_type: *const VirtualStorageType,
    path: PCWSTR,
    virtual_disk_access_mask: u32,
    flags: u32,
    parameters: *const std::ffi::c_void,
    handle: *mut HANDLE,
) -> u32;

type AttachVirtualDiskFn = unsafe extern "system" fn(
    virtual_disk_handle: HANDLE,
    security_descriptor: *const std::ffi::c_void,
    flags: u32,
    provider_specific_flags: u32,
    parameters: *const std::ffi::c_void,
    overlapped: *const std::ffi::c_void,
) -> u32;

type GetVirtualDiskPhysicalPathFn = unsafe extern "system" fn(
    virtual_disk_handle: HANDLE,
    disk_path_size_in_bytes: *mut u32,
    disk_path: *mut u16,
) -> u32;

#[derive(Clone, Copy)]
struct VirtDiskApi {
    open: OpenVirtualDiskFn,
    attach: AttachVirtualDiskFn,
    physical_path: GetVirtualDiskPhysicalPathFn,
}

fn virtdisk_api() -> Option<VirtDiskApi> {
    static API: OnceLock<Option<VirtDiskApi>> = OnceLock::new();
    *API.get_or_init(|| unsafe {
        let module = LoadLibraryW(w!("virtdisk.dll")).ok()?;
        let open = GetProcAddress(module, s!("OpenVirtualDisk"))?;
        let attach = GetProcAddress(module, s!("AttachVirtualDisk"))?;
        let physical_path = GetProcAddress(module, s!("GetVirtualDiskPhysicalPath"))?;
        Some(VirtDiskApi {
            open: std::mem::transmute::<_, OpenVirtualDiskFn>(open),
            attach: std::mem::transmute::<_, AttachVirtualDiskFn>(attach),
            physical_path: std::mem::transmute::<_, GetVirtualDiskPhysicalPathFn>(physical_path),
        })
    })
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

fn drive_for_physical_path(phys: &str) -> Option<PathBuf> {
    let dos_name = phys
        .strip_prefix(r"\\.\"
            )
        .or_else(|| phys.strip_prefix(r"\\?\"))
        .unwrap_or(phys);
    let target_device = query_dos_device(dos_name)?;
    let mask = drive_mask();
    for bit in 0..26u32 {
        if (mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let drive = format!("{letter}:");
        if let Some(dev) = query_dos_device(&drive) {
            if dev.eq_ignore_ascii_case(&target_device) {
                return Some(PathBuf::from(format!("{letter}:\\")));
            }
        }
    }
    None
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

fn physical_path_of(api: VirtDiskApi, handle: HANDLE) -> Option<String> {
    let mut buf = [0u16; 260];
    let mut bytes = (buf.len() * 2) as u32;
    let rc = unsafe { (api.physical_path)(handle, &mut bytes, buf.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    let s = from_wide(&buf);
    if s.is_empty() { None } else { Some(s) }
}

/// Mounts a disc image (`.iso` / `.img`) via Windows' native `VirtDisk` API (read-only,
/// permanent lifetime so it stays mounted under This PC until ejected) and returns its
/// mounted drive root (e.g. `E:\`). If the image is already mounted, returns its existing
/// drive root.
pub fn mount_disc_image(path: &Path) -> anyhow::Result<PathBuf> {
    const VIRTUAL_STORAGE_TYPE_DEVICE_UNKNOWN: u32 = 0;
    const VIRTUAL_STORAGE_TYPE_DEVICE_ISO: u32 = 1;
    const VIRTUAL_DISK_ACCESS_READ: u32 = 0x000d_0000;
    const ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY: u32 = 0x0000_0001;
    const ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME: u32 = 0x0000_0004;
    const VENDOR_MICROSOFT: GUID = GUID::from_values(
        0xEC98_4AEC,
        0xA0F9,
        0x47E9,
        [0x90, 0x1F, 0x71, 0x41, 0x5A, 0x66, 0x34, 0x5B],
    );

    let api = virtdisk_api().ok_or_else(|| anyhow::anyhow!("Windows VirtDisk API is unavailable"))?;

    let raw = path.to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let path_w = wide(OsStr::new(clean));

    let mut handle = HANDLE::default();
    let iso_type = VirtualStorageType {
        device_id: VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
        vendor_id: VENDOR_MICROSOFT,
    };
    let mut open_rc = unsafe {
        (api.open)(
            &iso_type,
            PCWSTR(path_w.as_ptr()),
            VIRTUAL_DISK_ACCESS_READ,
            0,
            std::ptr::null(),
            &mut handle,
        )
    };
    if open_rc != 0 {
        let auto_type = VirtualStorageType {
            device_id: VIRTUAL_STORAGE_TYPE_DEVICE_UNKNOWN,
            vendor_id: GUID::zeroed(),
        };
        open_rc = unsafe {
            (api.open)(
                &auto_type,
                PCWSTR(path_w.as_ptr()),
                VIRTUAL_DISK_ACCESS_READ,
                0,
                std::ptr::null(),
                &mut handle,
            )
        };
    }
    if open_rc != 0 || handle.is_invalid() {
        anyhow::bail!("Could not open disc image (Windows error {open_rc})");
    }

    let before_mask = drive_mask();
    let attach_rc = unsafe {
        (api.attach)(
            handle,
            std::ptr::null(),
            ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME,
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };

    let mut mounted = None;
    // Poll briefly while Windows PnP assigns a drive letter to the attached virtual optical drive.
    for _ in 0..40 {
        if let Some(phys) = physical_path_of(api, handle) {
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
        if attach_rc != 0 {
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
    if attach_rc != 0 {
        anyhow::bail!("Could not mount disc image (Windows error {attach_rc})");
    }
    anyhow::bail!("Disc image mounted, but Windows did not assign a drive letter")
}

/// Ejects a removable drive or mounted disc image (`root`, e.g. `E:\`).
/// Locks and dismounts the volume when writable, unlocks media removal, and sends
/// `IOCTL_STORAGE_EJECT_MEDIA` (which also detaches Windows-mounted `.iso`/`.img` drives).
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
        .ok_or_else(|| anyhow::anyhow!("Invalid drive path: {}", root.display()))?;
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
