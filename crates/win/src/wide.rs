use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

/// Encode an `OsStr` as a NUL-terminated UTF-16 vector for Win32 `*W` APIs.
pub fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Decode a NUL-terminated UTF-16 buffer into a `String`.
pub fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Convert a path into a NUL-terminated UTF-16 extended-length path (`\\?\...` or `\\?\UNC\...`)
/// so Win32 APIs work cleanly beyond `MAX_PATH` (260 chars).
pub fn long_path(path: &Path) -> Vec<u16> {
    let raw = path.to_string_lossy().replace('/', "\\");
    let prefixed = if raw.starts_with(r"\\?\") {
        raw
    } else if let Some(rest) = raw.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{rest}")
    } else {
        format!(r"\\?\{raw}")
    };
    wide(OsStr::new(&prefixed))
}

/// Normalize a path for Windows shell APIs (`SHCreateItemFromParsingName`, `SHParseDisplayName`),
/// which reject forward slashes and verbatim `\\?\` prefixes.
pub fn shell_name(path: &Path) -> Vec<u16> {
    let raw = path.to_string_lossy().replace('/', "\\");
    let clean = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw
    };
    wide(OsStr::new(&clean))
}
