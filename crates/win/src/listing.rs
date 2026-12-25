use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Result, bail};
use chrono::{DateTime, Local, TimeZone};
use fe_core::{EntryKind, FileEntry, SortField, SortOrder, attrs, filetime_to_unix_ms, sort_entries};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION, ERROR_NO_MORE_FILES,
    ERROR_NOT_READY, ERROR_PATH_NOT_FOUND, ERROR_UNRECOGNIZED_VOLUME, GetLastError,
};
use windows::Win32::Storage::FileSystem::{
    FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
    FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

use crate::wide::{from_wide, long_path};

const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

fn is_link_tag(tag: u32) -> bool {
    tag == IO_REPARSE_TAG_MOUNT_POINT || tag == IO_REPARSE_TAG_SYMLINK
}

/// Matches `IO_REPARSE_TAG_CLOUD` and all 16 cloud-filter provider subtypes (OneDrive, iCloud, etc.).
fn is_cloud_tag(tag: u32) -> bool {
    (tag & !0x0000_F000) == 0x9000_001A
}

fn is_drive_root(dir: &Path) -> bool {
    let s = dir.to_string_lossy();
    let b = s.as_bytes();
    (b.len() == 2 || (b.len() == 3 && (b[2] == b'\\' || b[2] == b'/')))
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
}

pub(crate) fn format_unix_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        None => {
            let dt: DateTime<Local> = DateTime::from_timestamp_millis(ms)
                .map(DateTime::from)
                .unwrap_or_else(Local::now);
            dt.format("%Y-%m-%d %H:%M").to_string()
        }
    }
}

fn to_entry(dir: &Path, data: &WIN32_FIND_DATAW) -> Option<FileEntry> {
    let name = from_wide(&data.cFileName);
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }

    let attr_bits = data.dwFileAttributes;
    let is_dir = (attr_bits & attrs::DIRECTORY) != 0;
    let is_reparse = (attr_bits & attrs::REPARSE_POINT) != 0;
    let reparse_tag = if is_reparse { data.dwReserved0 } else { 0 };
    let is_link = is_reparse && is_link_tag(reparse_tag);
    let is_cloud = is_reparse && is_cloud_tag(reparse_tag);

    let kind = if is_dir {
        EntryKind::Directory
    } else if is_link {
        EntryKind::Symlink
    } else {
        EntryKind::File
    };

    let size_bytes = if is_dir {
        None
    } else {
        Some(((data.nFileSizeHigh as u64) << 32) | (data.nFileSizeLow as u64))
    };

    let modified_ms = filetime_to_unix_ms(
        data.ftLastWriteTime.dwLowDateTime,
        data.ftLastWriteTime.dwHighDateTime,
    );
    let created_ms = filetime_to_unix_ms(
        data.ftCreationTime.dwLowDateTime,
        data.ftCreationTime.dwHighDateTime,
    );
    let modified_label = format_unix_ms(modified_ms);

    let full_path = dir.join(&name);
    let label = if is_dir && (attr_bits & (attrs::READONLY | attrs::SYSTEM)) != 0 {
        crate::localized::folder_label(&full_path, Some(attr_bits))
    } else {
        None
    };

    Some(
        FileEntry::new(name, full_path, kind)
            .size_bytes(size_bytes)
            .modified_ms_set(modified_ms)
            .created_ms_set(created_ms)
            .modified_label(modified_label)
            .attrs_set(attr_bits)
            .is_link_set(is_link)
            .is_cloud_set(is_cloud)
            .label_set(label),
    )
}

/// Fast Windows directory enumeration using `FindFirstFileExW` (`FindExInfoBasic` +
/// `FIND_FIRST_EX_LARGE_FETCH`). Handles legacy denied junctions (like
/// `C:\ProgramData\Application Data`) by listing the junction target while preserving
/// the displayed parent path.
pub fn list_directory(
    dir: &Path,
    sort_field: SortField,
    sort_order: SortOrder,
    show_hidden: bool,
    show_dotfiles: bool,
) -> Result<Vec<FileEntry>> {
    let never = AtomicBool::new(false);
    let mut entries = Vec::with_capacity(128);
    list_directory_streamed(
        dir,
        show_hidden,
        show_dotfiles,
        usize::MAX,
        &never,
        |mut batch| entries.append(&mut batch),
    )?;
    sort_entries(&mut entries, sort_field, sort_order);
    Ok(entries)
}

/// Stream a directory listing in chunks of `batch_size`, polling `cancelled` between items so
/// stale scans can abort immediately when the user navigates away.
/// Returns `Ok(true)` if enumeration completed, or `Ok(false)` if cancelled early.
pub fn list_directory_streamed<F>(
    dir: &Path,
    show_hidden: bool,
    show_dotfiles: bool,
    batch_size: usize,
    cancelled: &AtomicBool,
    mut on_batch: F,
) -> Result<bool>
where
    F: FnMut(Vec<FileEntry>),
{
    if cancelled.load(Ordering::Relaxed) {
        return Ok(false);
    }
    crate::netprobe::check_reachable(dir)?;
    if cancelled.load(Ordering::Relaxed) {
        return Ok(false);
    }

    let chunk = batch_size.max(1);
    match list_dir_raw_streamed(dir, dir, show_hidden, show_dotfiles, chunk, cancelled, &mut on_batch) {
        Err(err) if err.downcast_ref::<AccessDeniedMarker>().is_some() => {
            // Denied legacy junction: retry against its target if it's a directory link.
            if let Ok(target) = std::fs::read_link(dir) {
                let resolved = if target.is_absolute() {
                    target
                } else {
                    dir.parent()
                        .map_or(target.clone(), |parent| parent.join(&target))
                };
                if resolved != dir && resolved.is_dir() {
                    list_dir_raw_streamed(
                        &resolved,
                        dir,
                        show_hidden,
                        show_dotfiles,
                        chunk,
                        cancelled,
                        &mut on_batch,
                    )
                } else {
                    Err(err)
                }
            } else {
                Err(err)
            }
        }
        other => other,
    }
}

#[derive(Debug)]
struct AccessDeniedMarker;

impl std::fmt::Display for AccessDeniedMarker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Access denied")
    }
}

impl std::error::Error for AccessDeniedMarker {}

fn list_dir_raw_streamed<F>(
    query_dir: &Path,
    display_dir: &Path,
    show_hidden: bool,
    show_dotfiles: bool,
    batch_size: usize,
    cancelled: &AtomicBool,
    on_batch: &mut F,
) -> Result<bool>
where
    F: FnMut(Vec<FileEntry>),
{
    let mut pattern = long_path(query_dir);
    pattern.pop(); // trailing NUL
    if pattern.last() != Some(&(b'\\' as u16)) {
        pattern.push(b'\\' as u16);
    }
    pattern.push(b'*' as u16);
    pattern.push(0);

    let mut data = WIN32_FIND_DATAW::default();
    let handle = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };

    let handle = match handle {
        Ok(h) => h,
        Err(_) => {
            let err = unsafe { GetLastError() };
            if err == ERROR_FILE_NOT_FOUND {
                return Ok(true);
            }
            if is_drive_root(query_dir)
                && (err == ERROR_INVALID_FUNCTION || err == ERROR_UNRECOGNIZED_VOLUME)
            {
                // Blank optical disc / unformatted removable media on a drive root.
                return Ok(true);
            }
            if err == ERROR_ACCESS_DENIED {
                return Err(anyhow::Error::new(AccessDeniedMarker));
            }
            if err == ERROR_PATH_NOT_FOUND {
                bail!("Folder not found: {}", display_dir.display());
            }
            if err == ERROR_NOT_READY {
                bail!("Drive is not ready: {}", display_dir.display());
            }
            bail!(
                "Failed to read {} (Win32 error {})",
                display_dir.display(),
                err.0
            );
        }
    };

    let mut batch = Vec::with_capacity(batch_size.min(512));
    loop {
        if cancelled.load(Ordering::Relaxed) {
            unsafe {
                let _ = FindClose(handle);
            }
            return Ok(false);
        }

        if let Some(entry) = to_entry(display_dir, &data) {
            let skip = if entry.is_protected_system() {
                true
            } else if entry.is_dotfile() {
                !show_dotfiles
            } else {
                !show_hidden && entry.is_hidden()
            };
            if !skip {
                batch.push(entry);
                if batch.len() >= batch_size {
                    on_batch(std::mem::take(&mut batch));
                }
            }
        }
        if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
            let err = unsafe { GetLastError() };
            if err != ERROR_NO_MORE_FILES {
                unsafe {
                    let _ = FindClose(handle);
                }
                bail!(
                    "Error while reading {} (Win32 error {})",
                    display_dir.display(),
                    err.0
                );
            }
            break;
        }
    }

    unsafe {
        let _ = FindClose(handle);
    }

    if !batch.is_empty() && !cancelled.load(Ordering::Relaxed) {
        on_batch(batch);
    }

    Ok(!cancelled.load(Ordering::Relaxed))
}

/// Fast low-overhead directory enumeration using `FindFirstFileExW`
/// (`FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH`).
///
/// Invokes `on_entry(name, dwFileAttributes)` for every entry except `.` and `..`,
/// stopping early if `on_entry` returns `false`. Avoids per-entry `metadata()` syscalls.
pub fn for_each_dir_entry(dir: &Path, mut on_entry: impl FnMut(&str, u32) -> bool) {
    let mut pattern = dir.to_path_buf();
    pattern.push("*");
    let wide_pat = long_path(&pattern);
    let mut data = WIN32_FIND_DATAW::default();

    let Ok(handle) = (unsafe {
        FindFirstFileExW(
            PCWSTR(wide_pat.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    }) else {
        return;
    };

    loop {
        let name = from_wide(&data.cFileName);
        if !name.is_empty() && name != "." && name != ".." {
            if !on_entry(&name, data.dwFileAttributes) {
                break;
            }
        }
        if unsafe { FindNextFileW(handle, &mut data) }.is_err() {
            break;
        }
    }

    unsafe {
        let _ = FindClose(handle);
    }
}

/// Default starting directory for a new explorer tab.
pub fn default_start_dir() -> PathBuf {
    crate::known::profile_dir().unwrap_or_else(|| PathBuf::from(r"C:\"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_in_batches_and_honors_cancellation() {
        let dir = std::env::temp_dir().join(format!("fe-stream-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("file_{i}.txt")), b"x").unwrap();
        }

        let cancel = AtomicBool::new(false);
        let mut batches = Vec::new();
        let completed = list_directory_streamed(&dir, true, true, 2, &cancel, |b| {
            batches.push(b.len());
        })
        .unwrap();
        assert!(completed);
        assert_eq!(batches, vec![2, 2, 1]);

        let cancel = AtomicBool::new(false);
        let mut seen = 0usize;
        let completed = list_directory_streamed(&dir, true, true, 2, &cancel, |b| {
            seen += b.len();
            cancel.store(true, Ordering::Relaxed);
        })
        .unwrap();
        assert!(!completed);
        assert_eq!(seen, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
