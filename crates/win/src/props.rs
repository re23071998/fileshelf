//! Windows `IPropertyStore` metadata reader & writer (duration, resolution, frame rate,
//! bitrate, camera, dimensions, document properties, and editable description fields).
//! Blocking COM calls — invoke off the UI thread (e.g. via `sta::run_preview`).

use std::ffi::OsStr;
use std::path::Path;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_Author, PKEY_Comment, PKEY_DateCreated, PKEY_DateModified, PKEY_ItemFolderPathDisplay,
    PKEY_ItemNameDisplay, PKEY_ItemPathDisplay, PKEY_ItemType, PKEY_ItemTypeText, PKEY_Keywords,
    PKEY_PropList_PreviewDetails, PKEY_Rating, PKEY_Size, PKEY_Subject, PKEY_Title,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{
    InitPropVariantFromStringAsVector, PROPVARIANT,
};
use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_BESTEFFORT, GPS_OPENSLOWITEM, GPS_READWRITE, IPropertyDescription,
    IPropertyDescriptionList, IPropertyStore, IPropertyStoreCapabilities, PDFF_DEFAULT,
    PSCoerceToCanonicalValue, PSFormatForDisplayAlloc, SHGetPropertyStoreFromParsingName,
};
use windows::core::{Interface, PCWSTR};

use crate::shell::ensure_com;
use crate::wide::{shell_name, wide};

/// Strip invisible Unicode bidi marks that Windows `FormatForDisplay` embeds around dates/dimensions.
fn clean_prop_text(raw: &str) -> String {
    raw.chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
            )
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Properties already rendered in the fixed top section (Type, Size, File location, Date modified)
/// or omitted by Windows 11 File Explorer's Details pane.
fn is_excluded_preview_key(key: &PROPERTYKEY) -> bool {
    *key == PKEY_ItemType
        || *key == PKEY_ItemTypeText
        || *key == PKEY_Size
        || *key == PKEY_ItemFolderPathDisplay
        || *key == PKEY_ItemPathDisplay
        || *key == PKEY_ItemNameDisplay
        || *key == PKEY_DateModified
        || *key == PKEY_DateCreated
}

fn display(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let pv = store.GetValue(key).ok()?;
        if pv.is_empty() {
            return None;
        }
        let s = PSFormatForDisplayAlloc(key, &pv, PDFF_DEFAULT).ok()?;
        let out = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as *const _));
        out.map(|v| clean_prop_text(&v)).filter(|v| !v.is_empty())
    }
}

/// Read non-empty formatted Windows property-store metadata for `path` using the exact
/// `System.PropList.PreviewDetails` property list and ordering that Windows File Explorer uses
/// in its Details pane (including third-party shell property handlers like Icaros).
/// Uses `GPS_BESTEFFORT | GPS_OPENSLOWITEM` so OneDrive cloud placeholders are not hydrated.
pub fn media_props(path: &Path) -> Vec<(String, String)> {
    ensure_com();
    let w = shell_name(path);
    let item: IShellItem2 =
        match unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None) } {
            Ok(i) => i,
            Err(_) => return Vec::new(),
        };
    let list: IPropertyDescriptionList =
        match unsafe { item.GetPropertyDescriptionList(&PKEY_PropList_PreviewDetails) } {
            Ok(l) => l,
            Err(_) => return Vec::new(),
        };
    let store: IPropertyStore = match unsafe {
        SHGetPropertyStoreFromParsingName(
            PCWSTR(w.as_ptr()),
            None,
            GPS_BESTEFFORT | GPS_OPENSLOWITEM,
        )
    } {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };

    let count = unsafe { list.GetCount() }.unwrap_or(0);
    let mut out = Vec::new();
    let mut seen: Vec<PROPERTYKEY> = Vec::new();

    for i in 0..count {
        let desc: IPropertyDescription = match unsafe { list.GetAt(i) } {
            Ok(d) => d,
            Err(_) => continue,
        };
        let mut key = PROPERTYKEY::default();
        if unsafe { desc.GetPropertyKey(&mut key) }.is_err() {
            continue;
        }
        if is_excluded_preview_key(&key) || seen.contains(&key) {
            continue;
        }
        let pv = match unsafe { store.GetValue(&key) } {
            Ok(v) if !v.is_empty() => v,
            _ => continue,
        };
        let formatted = unsafe {
            let Ok(s) = desc.FormatForDisplay(&pv, PDFF_DEFAULT) else {
                continue;
            };
            let text = s.to_string().ok();
            CoTaskMemFree(Some(s.0 as *const _));
            text.map(|v| clean_prop_text(&v))
        };
        let Some(value) = formatted.filter(|v| !v.is_empty()) else {
            continue;
        };
        if key == PKEY_Rating && value.eq_ignore_ascii_case("Unrated") {
            continue;
        }
        let label = unsafe {
            let Ok(s) = desc.GetDisplayName() else {
                continue;
            };
            let text = s.to_string().ok();
            CoTaskMemFree(Some(s.0 as *const _));
            text.map(|v| clean_prop_text(&v))
        };
        let Some(label) = label.filter(|v| !v.is_empty()) else {
            continue;
        };
        seen.push(key);
        out.push((label, value));
    }
    out
}

/// Editable description fields (Explorer Details tab). `tags` and `authors` use `"; "` separators.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Editable {
    pub title: String,
    pub subject: String,
    pub tags: String,
    pub comment: String,
    pub authors: String,
}

fn editable_keys() -> [PROPERTYKEY; 5] {
    [
        PKEY_Title,
        PKEY_Subject,
        PKEY_Keywords,
        PKEY_Comment,
        PKEY_Author,
    ]
}

/// Read editable metadata fields if `path`'s property handler supports writing at least one field.
pub fn editable(path: &Path) -> Option<Editable> {
    ensure_com();
    let w = shell_name(path);
    let store: IPropertyStore =
        unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, GPS_READWRITE) }
            .ok()?;
    let caps: IPropertyStoreCapabilities = store.cast().ok()?;
    let keys = editable_keys();
    if !keys
        .iter()
        .any(|k| unsafe { caps.IsPropertyWritable(k) }.is_ok())
    {
        return None;
    }
    let get = |k: &PROPERTYKEY| display(&store, k).unwrap_or_default();
    Some(Editable {
        title: get(&keys[0]),
        subject: get(&keys[1]),
        tags: get(&keys[2]),
        comment: get(&keys[3]),
        authors: get(&keys[4]),
    })
}

/// Write only the fields of `new` that changed from `old` into `path`. Empty strings clear the field.
pub fn set_editable(path: &Path, old: &Editable, new: &Editable) -> anyhow::Result<()> {
    ensure_com();
    let w = shell_name(path);
    let store: IPropertyStore =
        unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, GPS_READWRITE) }?;
    let pairs = [
        (&old.title, &new.title),
        (&old.subject, &new.subject),
        (&old.tags, &new.tags),
        (&old.comment, &new.comment),
        (&old.authors, &new.authors),
    ];
    let mut changed = false;
    for (key, (was, now)) in editable_keys().iter().zip(pairs) {
        if was == now {
            continue;
        }
        let text = now.trim();
        let mut pv = if text.is_empty() {
            PROPVARIANT::default()
        } else {
            let wt = wide(OsStr::new(text));
            unsafe { InitPropVariantFromStringAsVector(PCWSTR(wt.as_ptr())) }?
        };
        if !text.is_empty() {
            unsafe { PSCoerceToCanonicalValue(key, &mut pv) }?;
        }
        unsafe { store.SetValue(key, &pv) }?;
        changed = true;
    }
    if changed {
        unsafe { store.Commit() }?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_file_has_no_writable_property_store() {
        let dir = std::env::temp_dir().join(format!("fe-props-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let txt = dir.join("sample.txt");
        std::fs::write(&txt, b"hello").unwrap();
        assert_eq!(editable(&txt), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_details_reads_image_dimensions_without_excluded_keys() {
        let img = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("docs")
            .join("left-panel-images.png")
            .canonicalize()
            .unwrap();
        let props = media_props(&img);
        assert!(
            props.iter().any(|(k, v)| k == "Dimensions" && v.contains('x')),
            "expected Dimensions in preview details, got: {props:?}"
        );
        for excluded in ["Size", "Date modified", "Date created", "Type", "File location"] {
            assert!(
                !props.iter().any(|(k, _)| k == excluded),
                "did not expect {excluded} in media_props, got: {props:?}"
            );
        }
    }
}
