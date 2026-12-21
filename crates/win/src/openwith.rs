//! Direct "Open with" handler enumeration via `SHAssocEnumHandlers`, avoiding classic
//! `WM_INITMENUPOPUP` stalls. Invocation runs `IAssocHandler::Invoke` on the calling STA thread.

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    ASSOC_FILTER, ASSOC_FILTER_NONE, ASSOC_FILTER_RECOMMENDED, IAssocHandler, SHAssocEnumHandlers,
};
use windows::core::{HSTRING, PWSTR};

use crate::icons::{BgraImage, ImageKind, fetch_shell_image};
use crate::shell::{data_object_for, ensure_com};

#[derive(Debug, Clone)]
pub struct OpenWithApp {
    pub name: String,
    pub icon_location: String,
    pub icon_index: i32,
    pub icon: Option<BgraImage>,
}

/// Enumerate Windows "Open with" handlers for `ext` (e.g. `".txt"`): recommended apps first,
/// then remaining apps, deduplicated by display name.
pub fn handlers(ext: &str) -> Vec<OpenWithApp> {
    ensure_com();
    let mut out: Vec<OpenWithApp> = Vec::new();
    for filter in [ASSOC_FILTER_RECOMMENDED, ASSOC_FILTER_NONE] {
        for mut app in enumerate(ext, filter) {
            if app.name.is_empty() || out.iter().any(|a| a.name == app.name) {
                continue;
            }
            app.icon = load_handler_icon(&app.icon_location);
            out.push(app);
        }
    }
    out
}

fn enumerate(ext: &str, filter: ASSOC_FILTER) -> Vec<OpenWithApp> {
    let Ok(en) = (unsafe { SHAssocEnumHandlers(&HSTRING::from(ext), filter) }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    loop {
        let mut h: [Option<IAssocHandler>; 1] = [None];
        let mut n = 0u32;
        if unsafe { en.Next(&mut h, Some(&mut n)) }.is_err() || n == 0 {
            break;
        }
        let Some(h) = h[0].take() else { break };
        let name = handler_text(&h, |h| unsafe { h.GetUIName() });
        let mut location = PWSTR::null();
        let mut index = 0i32;
        let icon_location = if unsafe { h.GetIconLocation(&mut location, &mut index) }.is_ok() {
            take_pwstr(location)
        } else {
            String::new()
        };
        out.push(OpenWithApp {
            name,
            icon_location,
            icon_index: index,
            icon: None,
        });
    }
    out
}

fn handler_text<F>(h: &IAssocHandler, get: F) -> String
where
    F: FnOnce(&IAssocHandler) -> windows::core::Result<PWSTR>,
{
    get(h).map(take_pwstr).unwrap_or_default()
}

fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as _)) };
    s
}

fn load_handler_icon(location: &str) -> Option<BgraImage> {
    // Skip indirect package resources (`@{...}`) for now; fetch executable/file icons directly.
    if location.trim_start().starts_with("@{") {
        return None;
    }
    let (raw_path, _idx) = split_location(location)?;
    let trimmed = raw_path.trim().trim_matches('"');
    let path = PathBuf::from(trimmed);
    if !path.is_file() {
        return None;
    }
    let px = (16 * unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() }.max(96)).div_ceil(96);
    fetch_shell_image(&path, px, ImageKind::Icon)
}

/// Split `C:\...\app.exe,-2` into `("C:\...\app.exe", -2)`.
pub fn split_location(location: &str) -> Option<(&str, i32)> {
    let s = location.trim();
    if s.is_empty() {
        return None;
    }
    match s.rfind(',') {
        Some(i) if s[i + 1..].trim().parse::<i32>().is_ok() => {
            Some((&s[..i], s[i + 1..].trim().parse().unwrap_or(0)))
        }
        _ => Some((s, 0)),
    }
}

/// Parse an MSIX/package indirect icon string `@{FullName?ms-resource://.../Files/...}` into
/// `(package_family_name, relative_asset_path)`.
pub fn package_icon_file(location: &str) -> Option<(String, String)> {
    let inner = location.strip_prefix("@{")?.strip_suffix('}')?;
    let (full_name, resource) = inner.split_once('?')?;
    let parts: Vec<&str> = full_name.split('_').collect();
    let [name, _, _, _, publisher] = parts[..] else {
        return None;
    };
    let path = resource.strip_prefix("ms-resource://")?;
    let at = path.to_ascii_lowercase().find("/files/")?;
    let file = &path[at + "/files/".len()..];
    (!name.is_empty() && !publisher.is_empty() && !file.is_empty())
        .then(|| (format!("{name}_{publisher}"), file.to_string()))
}

/// Return the shared lowercase extension (e.g. `".txt"`) if all `items` share one.
pub fn ext_for_items(items: &[PathBuf]) -> Option<String> {
    let ext = |p: &Path| {
        p.extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
    };
    let first = ext(items.first()?)?;
    items
        .iter()
        .all(|p| ext(p).as_ref() == Some(&first))
        .then_some(first)
}

/// Invoke the handler named `name` for `ext` on `items`. Must be called on a shell STA thread
/// (`sta::run` or `sta::run_menu`).
pub fn invoke(ext: &str, name: &str, items: &[PathBuf]) -> anyhow::Result<()> {
    ensure_com();
    let handler = find_handler(ext, name)
        .ok_or_else(|| anyhow::anyhow!("no Open With handler named {name:?} for {ext}"))?;
    let data = data_object_for(items)?;
    unsafe { handler.Invoke(Some(&data)) }?;
    for item in items {
        crate::shell::add_to_recent(item);
    }
    Ok(())
}

fn find_handler(ext: &str, name: &str) -> Option<IAssocHandler> {
    for filter in [ASSOC_FILTER_RECOMMENDED, ASSOC_FILTER_NONE] {
        let Ok(en) = (unsafe { SHAssocEnumHandlers(&HSTRING::from(ext), filter) }) else {
            continue;
        };
        loop {
            let mut h: [Option<IAssocHandler>; 1] = [None];
            let mut n = 0u32;
            if unsafe { en.Next(&mut h, Some(&mut n)) }.is_err() || n == 0 {
                break;
            }
            let Some(h) = h[0].take() else { break };
            if handler_text(&h, |h| unsafe { h.GetUIName() }) == name {
                return Some(h);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_for_items_requires_uniform_extension() {
        assert_eq!(
            ext_for_items(&[PathBuf::from(r"C:\a\b.TXT")]).as_deref(),
            Some(".txt")
        );
        assert_eq!(
            ext_for_items(&[
                PathBuf::from(r"C:\a\b.txt"),
                PathBuf::from(r"C:\a\c.TXT")
            ])
            .as_deref(),
            Some(".txt")
        );
        assert_eq!(
            ext_for_items(&[
                PathBuf::from(r"C:\a\b.txt"),
                PathBuf::from(r"C:\a\c.png")
            ]),
            None
        );
        assert_eq!(ext_for_items(&[PathBuf::from(r"C:\a\noext")]), None);
        assert_eq!(ext_for_items(&[]), None);
    }

    #[test]
    fn split_location_parses_trailing_resource_index() {
        assert_eq!(split_location(r"C:\app.exe,-2"), Some((r"C:\app.exe", -2)));
        assert_eq!(split_location(r"C:\app.png"), Some((r"C:\app.png", 0)));
        assert_eq!(split_location("   "), None);
    }

    #[test]
    fn package_icon_file_extracts_family_and_asset() {
        let loc = "@{Microsoft.Paint_11.2609.441.0_x64__8wekyb3d8bbwe?ms-resource://Microsoft.Paint/Files/Assets/PaintAppList.png}";
        assert_eq!(
            package_icon_file(loc),
            Some((
                "Microsoft.Paint_8wekyb3d8bbwe".into(),
                "Assets/PaintAppList.png".into()
            ))
        );
        assert_eq!(package_icon_file(r"C:\Program Files\app.exe"), None);
    }
}
