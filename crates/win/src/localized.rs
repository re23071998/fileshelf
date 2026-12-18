//! Localized folder names, matching Windows Explorer: a read-only or system folder whose
//! `desktop.ini` defines `LocalizedResourceName` under `[.ShellClassInfo]` displays its
//! localized label while keeping its real filesystem path.
//!
//! Results are cached per folder path (capped at 4096 entries) and per indirect resource string,
//! so UI draws can query `label_if_known` without touching the disk.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use fe_core::attrs;
use windows::Win32::Globalization::{
    GetLocaleInfoEx, LOCALE_IDEFAULTANSICODEPAGE, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetFileAttributesW};
use windows::Win32::UI::Shell::SHLoadIndirectString;
use windows::core::PCWSTR;

use crate::wide::{from_wide, long_path, wide};

type Cache<K> = Mutex<HashMap<K, Option<Arc<str>>>>;

fn by_path() -> &'static Cache<PathBuf> {
    static CACHE: OnceLock<Cache<PathBuf>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn by_resource() -> &'static Cache<String> {
    static CACHE: OnceLock<Cache<String>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Resolve the localized name of `dir`, if it has one.
/// Pass `attrs` when already known from `FindFirstFileExW` to avoid an extra `GetFileAttributesW`.
pub fn folder_label(dir: &Path, file_attrs: Option<u32>) -> Option<Arc<str>> {
    if let Some(hit) = by_path().lock().ok()?.get(dir) {
        return hit.clone();
    }
    if is_network(dir) {
        return None;
    }

    let a = file_attrs.unwrap_or_else(|| unsafe {
        GetFileAttributesW(PCWSTR(long_path(dir).as_ptr()))
    });

    // Explorer only inspects desktop.ini for read-only or system folders (PathIsSystemFolder).
    let label = if a != u32::MAX
        && (a & attrs::DIRECTORY) != 0
        && (a & (attrs::READONLY | attrs::SYSTEM)) != 0
    {
        std::fs::read(dir.join("desktop.ini"))
            .ok()
            .and_then(|raw| resource_name(&decode_ini(&raw)))
            .and_then(|res| resolve_resource(&res))
    } else {
        None
    };

    if let Ok(mut cache) = by_path().lock() {
        if cache.len() > 4096 {
            cache.clear();
        }
        cache.insert(dir.to_path_buf(), label.clone());
    }
    label
}

/// Cache-only lookup for UI draws (breadcrumbs, tab titles). Never touches disk.
pub fn label_if_known(dir: &Path) -> Option<Arc<str>> {
    by_path().lock().ok()?.get(dir)?.clone()
}

/// Whether `folder_label` has already queried `dir`.
pub fn is_known(dir: &Path) -> bool {
    by_path().lock().is_ok_and(|c| c.contains_key(dir))
}

/// Warm the cache on a background thread for a batch of directories.
/// Returns how many newly resolved directories had a localized name.
pub fn warm<I: IntoIterator<Item = PathBuf>>(dirs: I) -> usize {
    dirs.into_iter()
        .filter(|d| !is_known(d))
        .filter(|d| folder_label(d, None).is_some())
        .count()
}

/// Returns true for UNC paths and mapped network drives (`DRIVE_REMOTE == 4`).
pub fn is_network(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let b = s.as_bytes();
    if s.starts_with(r"\\?\UNC\") || (s.starts_with(r"\\") && !s.starts_with(r"\\?\")) {
        return true;
    }
    let letter = match b {
        [l, b':', ..] => *l,
        [b'\\', b'\\', b'?', b'\\', l, b':', ..] => *l,
        _ => return false,
    };
    let root_str = format!("{}:\\", letter as char);
    let root = wide(OsStr::new(&root_str));
    // DRIVE_REMOTE = 4
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == 4 }
}

fn legacy_ansi_codepage() -> u32 {
    static CP: OnceLock<u32> = OnceLock::new();
    *CP.get_or_init(|| {
        let mut buf = [0u16; 8];
        let n = unsafe {
            GetLocaleInfoEx(PCWSTR::null(), LOCALE_IDEFAULTANSICODEPAGE, Some(&mut buf))
        };
        let cp = if n > 1 {
            String::from_utf16_lossy(&buf[..n as usize - 1])
                .trim()
                .parse()
                .unwrap_or(1252)
        } else {
            1252
        };
        if cp == 0 || cp == 65001 { 1252 } else { cp }
    })
}

fn decode_codepage(raw: &[u8], cp: u32) -> Option<String> {
    if raw.is_empty() {
        return Some(String::new());
    }
    let n = unsafe { MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), raw, None) };
    if n <= 0 {
        return None;
    }
    let mut out = vec![0u16; n as usize];
    let n = unsafe {
        MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), raw, Some(&mut out))
    };
    (n > 0).then(|| String::from_utf16_lossy(&out[..n as usize]))
}

fn decode_ini(raw: &[u8]) -> String {
    decode_ini_with_codepage(raw, legacy_ansi_codepage())
}

fn decode_ini_with_codepage(raw: &[u8], codepage: u32) -> String {
    if raw.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = raw[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        let body = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
        std::str::from_utf8(body).map(str::to_owned).unwrap_or_else(|_| {
            decode_codepage(body, codepage)
                .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned())
        })
    }
}

/// Extract `LocalizedResourceName=` from the `[.ShellClassInfo]` section.
fn resource_name(ini: &str) -> Option<String> {
    let mut in_section = false;
    for line in ini.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line.eq_ignore_ascii_case("[.ShellClassInfo]");
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if k.trim().eq_ignore_ascii_case("LocalizedResourceName") {
                let v = v.trim();
                return (!v.is_empty()).then(|| v.to_string());
            }
        }
    }
    None
}

/// Resolve `@%SystemRoot%\system32\shell32.dll,-21813` via `SHLoadIndirectString`;
/// plain strings without `@` are returned as-is.
fn resolve_resource(res: &str) -> Option<Arc<str>> {
    if !res.starts_with('@') {
        return Some(Arc::from(res));
    }
    if let Some(hit) = by_resource().lock().ok()?.get(res) {
        return hit.clone();
    }
    let expanded = expand_env(res);
    let input = wide(OsStr::new(&expanded));
    let mut out = vec![0u16; 512];
    let got = unsafe {
        SHLoadIndirectString(PCWSTR(input.as_ptr()), &mut out, None)
            .ok()
            .map(|_| from_wide(&out))
            .filter(|s| !s.is_empty())
            .map(Arc::<str>::from)
    };
    if let Ok(mut cache) = by_resource().lock() {
        cache.insert(res.to_string(), got.clone());
    }
    got
}

/// Expand `%VAR%` environment variables (leaving unknown names intact).
pub fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 32);
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) => {
                let name = &after[..j];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shell_class_info_ini() {
        let ini = "\r\n[.ShellClassInfo]\r\nLocalizedResourceName=@%SystemRoot%\\system32\\shell32.dll,-21813\r\n";
        assert_eq!(
            resource_name(ini).as_deref(),
            Some("@%SystemRoot%\\system32\\shell32.dll,-21813")
        );
        assert_eq!(resource_name("[Other]\nLocalizedResourceName=x\n"), None);
        assert_eq!(
            resource_name("[.shellclassinfo]\nIconResource=a\nlocalizedresourcename = Custom\n")
                .as_deref(),
            Some("Custom")
        );
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(
                "[.ShellClassInfo]\nLocalizedResourceName=Ad\n"
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes),
            )
            .collect();
        assert_eq!(resource_name(&decode_ini(&utf16)).as_deref(), Some("Ad"));
    }

    #[test]
    fn resolves_indirect_shell32_resource() {
        let root = std::env::temp_dir().join(format!("fe-loc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let labeled = root.join("labeled");
        std::fs::create_dir_all(&labeled).unwrap();
        std::fs::write(
            labeled.join("desktop.ini"),
            "[.ShellClassInfo]\r\nLocalizedResourceName=@%SystemRoot%\\system32\\shell32.dll,-21813\r\n",
        )
        .unwrap();

        let got = folder_label(&labeled, Some(attrs::DIRECTORY | attrs::READONLY));
        let plain = folder_label(&root, None);
        let _ = std::fs::remove_dir_all(&root);

        assert!(
            got.as_deref().is_some_and(|s| !s.is_empty() && !s.starts_with('@')),
            "expected resolved localized name, got {got:?}"
        );
        assert_eq!(plain, None);
    }

    #[test]
    fn detects_network_paths() {
        assert!(is_network(Path::new(r"\\nas\share\folder")));
        assert!(is_network(Path::new(r"\\?\UNC\nas\share")));
        assert!(!is_network(Path::new(r"C:\Users")));
        assert!(!is_network(Path::new(r"\\?\C:\Users")));
    }
}
