//! Windows `IPropertyStore` metadata reader & writer (duration, resolution, frame rate,
//! bitrate, camera, dimensions, document properties, and editable description fields).
//! Blocking COM calls — invoke off the UI thread (e.g. via `sta::run_preview`).

use std::ffi::OsStr;
use std::path::Path;

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_Audio_ChannelCount, PKEY_Audio_EncodingBitrate, PKEY_Audio_SampleRate, PKEY_Author,
    PKEY_Comment, PKEY_Document_PageCount, PKEY_Image_BitDepth, PKEY_Image_Dimensions,
    PKEY_Keywords, PKEY_Media_Duration, PKEY_Media_Year, PKEY_Music_AlbumTitle, PKEY_Music_Artist,
    PKEY_Photo_CameraModel, PKEY_Photo_DateTaken, PKEY_Subject, PKEY_Title,
    PKEY_Video_EncodingBitrate, PKEY_Video_FrameHeight, PKEY_Video_FrameRate,
    PKEY_Video_FrameWidth, PKEY_Video_TotalBitrate,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{
    InitPropVariantFromStringAsVector, PROPVARIANT,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_BESTEFFORT, GPS_OPENSLOWITEM, GPS_READWRITE, IPropertyStore, IPropertyStoreCapabilities,
    PDFF_DEFAULT, PSCoerceToCanonicalValue, PSFormatForDisplayAlloc,
    SHGetPropertyStoreFromParsingName,
};
use windows::core::{Interface, PCWSTR};

use crate::shell::ensure_com;
use crate::wide::{shell_name, wide};

fn wanted() -> Vec<(&'static str, PROPERTYKEY)> {
    vec![
        ("Duration", PKEY_Media_Duration),
        ("Resolution", PKEY_Video_FrameWidth), // merged with height below
        ("Frame rate", PKEY_Video_FrameRate),
        ("Video bitrate", PKEY_Video_EncodingBitrate),
        ("Total bitrate", PKEY_Video_TotalBitrate),
        ("Audio bitrate", PKEY_Audio_EncodingBitrate),
        ("Sample rate", PKEY_Audio_SampleRate),
        ("Channels", PKEY_Audio_ChannelCount),
        ("Dimensions", PKEY_Image_Dimensions),
        ("Bit depth", PKEY_Image_BitDepth),
        ("Camera", PKEY_Photo_CameraModel),
        ("Date taken", PKEY_Photo_DateTaken),
        ("Artist", PKEY_Music_Artist),
        ("Album", PKEY_Music_AlbumTitle),
        ("Year", PKEY_Media_Year),
        ("Title", PKEY_Title),
        ("Pages", PKEY_Document_PageCount),
        ("Author", PKEY_Author),
        ("Comments", PKEY_Comment),
    ]
}

fn display(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let pv = store.GetValue(key).ok()?;
        let s = PSFormatForDisplayAlloc(key, &pv, PDFF_DEFAULT).ok()?;
        let out = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as *const _));
        out.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    }
}

/// Read non-empty formatted Windows property-store metadata for `path`.
/// Uses `GPS_BESTEFFORT | GPS_OPENSLOWITEM` so OneDrive cloud placeholders are not hydrated.
pub fn media_props(path: &Path) -> Vec<(&'static str, String)> {
    ensure_com();
    let w = shell_name(path);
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

    let mut out = Vec::new();
    for (label, key) in wanted() {
        if key == PKEY_Video_FrameWidth {
            if let (Some(wd), Some(h)) = (
                display(&store, &PKEY_Video_FrameWidth),
                display(&store, &PKEY_Video_FrameHeight),
            ) {
                out.push((label, format!("{wd} × {h}")));
            }
            continue;
        }
        if let Some(v) = display(&store, &key) {
            out.push((label, v));
        }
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
}
