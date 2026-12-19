//! Explorer-compatible Win32 clipboard: `CF_HDROP`, `"Preferred DropEffect"`, `"Shell IDList Array"`
//! (CIDA), plus text and bitmap/PNG content for paste-as-file and image copy.
//! Always invoke clipboard operations from the dedicated clipboard STA thread (`sta::run_clipboard`).

use std::path::PathBuf;

use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::CF_HDROP;
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};
use windows::core::w;

use crate::fileops::Transfer;
use crate::wide::{shell_name, wide};

const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
const DROPEFFECT_LINK: u32 = 4;

pub(crate) struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub(crate) fn open(owner: HWND) -> anyhow::Result<Guard> {
    for _ in 0..10 {
        if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
            return Ok(Guard);
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    anyhow::bail!("could not open clipboard")
}

pub(crate) unsafe fn alloc(bytes: &[u8]) -> anyhow::Result<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let p = GlobalLock(h) as *mut u8;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

/// Empties the clipboard.
pub fn clear(owner: HWND) -> anyhow::Result<()> {
    let _g = open(owner)?;
    unsafe { EmptyClipboard()? };
    Ok(())
}

/// Monotonic counter incremented every time the clipboard content changes.
pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Put files on the clipboard for Copy or Move (Cut).
pub fn set_files(owner: HWND, paths: &[PathBuf], kind: Transfer) -> anyhow::Result<()> {
    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        pt: POINT::default(),
        fNC: false.into(),
        fWide: true.into(),
    };
    let mut bytes = Vec::new();
    bytes.extend_from_slice(unsafe {
        std::slice::from_raw_parts(
            &header as *const _ as *const u8,
            std::mem::size_of::<DROPFILES>(),
        )
    });
    for p in paths {
        for c in wide(p.as_os_str()) {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&[0, 0]);

    let effect = match kind {
        Transfer::Copy => DROPEFFECT_COPY | DROPEFFECT_LINK,
        Transfer::Move => DROPEFFECT_MOVE,
    };

    let _g = open(owner)?;
    unsafe {
        EmptyClipboard()?;
        let h = alloc(&bytes)?;
        SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(h.0)))?;
        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        let h2 = alloc(&effect.to_le_bytes())?;
        SetClipboardData(fmt, Some(HANDLE(h2.0)))?;
        if let Some(cida) = shell_id_list(paths) {
            let fmt = RegisterClipboardFormatW(w!("Shell IDList Array"));
            if let Ok(h3) = alloc(&cida) {
                let _ = SetClipboardData(fmt, Some(HANDLE(h3.0)));
            }
        }
    }
    Ok(())
}

/// Build the `"Shell IDList Array"` (CIDA) for same-folder items so Explorer enables
/// `"Paste shortcut"` when pasting from our clipboard.
fn shell_id_list(paths: &[PathBuf]) -> Option<Vec<u8>> {
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        ILClone, ILFindLastID, ILFree, ILGetSize, ILRemoveLastID, SHParseDisplayName,
    };
    use windows::core::PCWSTR;

    let parent = paths.first()?.parent()?.to_path_buf();
    if paths.iter().any(|p| p.parent() != Some(parent.as_path())) {
        return None;
    }

    unsafe fn bytes_of(pidl: *const ITEMIDLIST) -> Vec<u8> {
        unsafe {
            std::slice::from_raw_parts(pidl as *const u8, ILGetSize(Some(pidl)) as usize).to_vec()
        }
    }

    unsafe {
        let mut folder: *mut ITEMIDLIST = std::ptr::null_mut();
        let first = shell_name(&paths[0]);
        SHParseDisplayName(PCWSTR(first.as_ptr()), None, &mut folder, 0, None).ok()?;
        if folder.is_null() {
            return None;
        }
        let mut parts: Vec<Vec<u8>> = Vec::new();
        let up = ILClone(folder);
        let mut ok = !up.is_null();
        if ok {
            let _ = ILRemoveLastID(Some(up));
            parts.push(bytes_of(up));
            ILFree(Some(up));
        }
        ILFree(Some(folder));
        if !ok {
            return None;
        }
        for p in paths {
            let w = shell_name(p);
            let mut item: *mut ITEMIDLIST = std::ptr::null_mut();
            if SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut item, 0, None).is_err()
                || item.is_null()
            {
                ok = false;
                break;
            }
            parts.push(bytes_of(ILFindLastID(item)));
            ILFree(Some(item));
        }
        if !ok {
            return None;
        }
        let n = paths.len() as u32;
        let head = 4 + 4 * (n + 1);
        let mut out = Vec::new();
        out.extend_from_slice(&n.to_le_bytes());
        let mut at = head;
        for part in &parts {
            out.extend_from_slice(&at.to_le_bytes());
            at += part.len() as u32;
        }
        for part in &parts {
            out.extend_from_slice(part);
        }
        Some(out)
    }
}

pub fn has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
}

pub fn can_paste() -> bool {
    has_files() || has_picture_or_text()
}

pub enum Content {
    Png(Vec<u8>),
    Rgba { w: u32, h: u32, rgba: Vec<u8> },
    Text(String),
}

pub(crate) fn png_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

pub fn has_picture_or_text() -> bool {
    use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_UNICODETEXT};
    unsafe {
        [
            png_format(),
            CF_DIB.0 as u32,
            CF_DIBV5.0 as u32,
            CF_UNICODETEXT.0 as u32,
        ]
        .into_iter()
        .any(|f| IsClipboardFormatAvailable(f).is_ok())
    }
}

/// Reads text (checked first so Office text+image copies paste as text), or else PNG/DIB bitmap.
pub fn get_content(owner: HWND) -> anyhow::Result<Option<Content>> {
    use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_UNICODETEXT};

    unsafe fn bytes_of(h: HANDLE) -> Vec<u8> {
        unsafe {
            let hg = HGLOBAL(h.0);
            let n = GlobalSize(hg);
            let p = GlobalLock(hg) as *const u8;
            if p.is_null() {
                return Vec::new();
            }
            let v = std::slice::from_raw_parts(p, n).to_vec();
            let _ = GlobalUnlock(hg);
            v
        }
    }

    if !has_picture_or_text() {
        return Ok(None);
    }
    let _g = open(owner)?;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok()
            && let Ok(h) = GetClipboardData(CF_UNICODETEXT.0 as u32)
        {
            let b = bytes_of(h);
            let units: Vec<u16> = b
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect();
            let text = String::from_utf16_lossy(&units);
            if !text.trim().is_empty() {
                return Ok(Some(Content::Text(text)));
            }
        }
        if IsClipboardFormatAvailable(png_format()).is_ok()
            && let Ok(h) = GetClipboardData(png_format())
        {
            let png = bytes_of(h);
            if !png.is_empty() {
                return Ok(Some(Content::Png(png)));
            }
        }
        for f in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
            if IsClipboardFormatAvailable(f).is_ok()
                && let Ok(h) = GetClipboardData(f)
                && let Some((w, h, rgba)) = dib_to_rgba(&bytes_of(h))
            {
                return Ok(Some(Content::Rgba { w, h, rgba }));
            }
        }
    }
    Ok(None)
}

/// Convert a 24-bit or 32-bit `CF_DIB`/`CF_DIBV5` buffer into top-down RGBA bytes.
pub fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let u32_at = |i: usize| {
        dib.get(i..i + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let size = u32_at(0)? as usize;
    let width = u32_at(4)? as i32;
    let height = u32_at(8)? as i32;
    let bits = u16::from_le_bytes(dib.get(14..16)?.try_into().unwrap()) as usize;
    let compression = u32_at(16)?;
    let colors_used = u32_at(32)? as usize;
    if size < 40
        || width <= 0
        || height == 0
        || !matches!(bits, 24 | 32)
        || !matches!(compression, 0 | 3)
    {
        return None;
    }
    let (w, h, top_down) = (width as usize, height.unsigned_abs() as usize, height < 0);
    if w.checked_mul(h)? > (1 << 28) {
        return None;
    }
    let start =
        size + if compression == 3 && size == 40 { 12 } else { 0 } + colors_used.min(256) * 4;
    let stride = (w * bits).div_ceil(32) * 4;
    let px = dib.get(start..start.checked_add(stride.checked_mul(h)?)?)?;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        let src = if top_down { row } else { h - 1 - row };
        let line = &px[src * stride..src * stride + stride];
        if bits == 32 {
            rgba.extend(
                line[..w * 4]
                    .chunks_exact(4)
                    .flat_map(|p| [p[2], p[1], p[0], p[3]]),
            );
        } else {
            rgba.extend(
                line[..w * 3]
                    .chunks_exact(3)
                    .flat_map(|p| [p[2], p[1], p[0], 255]),
            );
        }
    }
    if bits == 32 && rgba.chunks_exact(4).all(|p| p[3] == 0) {
        rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    Some((w as u32, h as u32, rgba))
}

/// Reads files and intended transfer kind (`Transfer::Move` if cut, else `Transfer::Copy`).
pub fn get_files(owner: HWND) -> anyhow::Result<Option<(Vec<PathBuf>, Transfer)>> {
    if !has_files() {
        return Ok(None);
    }
    let _g = open(owner)?;
    unsafe {
        let h = GetClipboardData(CF_HDROP.0 as u32)?;
        let hdrop = HDROP(h.0);
        let n = DragQueryFileW(hdrop, u32::MAX, None);
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(hdrop, i, Some(&mut buf));
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        let mut kind = Transfer::Copy;
        if let Ok(he) = GetClipboardData(fmt) {
            let hg = HGLOBAL(he.0);
            if GlobalSize(hg) >= 4 {
                let p = GlobalLock(hg) as *const u32;
                if !p.is_null() {
                    if *p & DROPEFFECT_MOVE != 0 {
                        kind = Transfer::Move;
                    }
                    let _ = GlobalUnlock(hg);
                }
            }
        }
        Ok(Some((out, kind)))
    }
}

/// Put a top-down RGBA image on the clipboard as both `CF_DIB` (bottom-up) and `"PNG"`.
pub fn set_image(
    owner: HWND,
    w: u32,
    h: u32,
    rgba: &[u8],
    png: Option<&[u8]>,
) -> anyhow::Result<()> {
    use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFOHEADER};
    use windows::Win32::System::Ole::CF_DIB;

    anyhow::ensure!(rgba.len() == (w * h * 4) as usize, "invalid RGBA buffer size");
    let header = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: h as i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: w * h * 4,
        ..Default::default()
    };
    let mut dib = Vec::with_capacity(std::mem::size_of::<BITMAPINFOHEADER>() + rgba.len());
    dib.extend_from_slice(unsafe {
        std::slice::from_raw_parts(
            &header as *const _ as *const u8,
            std::mem::size_of::<BITMAPINFOHEADER>(),
        )
    });
    for row in (0..h as usize).rev() {
        for px in rgba[row * w as usize * 4..(row + 1) * w as usize * 4].chunks_exact(4) {
            dib.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    let _g = open(owner)?;
    unsafe {
        EmptyClipboard()?;
        SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(alloc(&dib)?.0)))?;
        if let Some(png_bytes) = png {
            let fmt = RegisterClipboardFormatW(w!("PNG"));
            SetClipboardData(fmt, Some(HANDLE(alloc(png_bytes)?.0)))?;
        }
    }
    Ok(())
}

/// Set plain UTF-16 text on the clipboard (used for "Copy as path").
pub fn set_text(owner: HWND, text: &str) -> anyhow::Result<()> {
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
    let _g = open(owner)?;
    unsafe {
        EmptyClipboard()?;
        SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(alloc(&bytes)?.0)))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(w: i32, h: i32, bits: u16) -> Vec<u8> {
        let mut v = vec![0u8; 40];
        v[0..4].copy_from_slice(&40u32.to_le_bytes());
        v[4..8].copy_from_slice(&w.to_le_bytes());
        v[8..12].copy_from_slice(&h.to_le_bytes());
        v[12..14].copy_from_slice(&1u16.to_le_bytes());
        v[14..16].copy_from_slice(&bits.to_le_bytes());
        v
    }

    #[test]
    fn bottom_up_24bit_dib_converts_with_row_padding() {
        let mut d = header(1, 2, 24);
        d.extend_from_slice(&[255, 0, 0, 0]);
        d.extend_from_slice(&[0, 0, 255, 0]);
        let (w, h, rgba) = dib_to_rgba(&d).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn top_down_32bit_dib_preserves_alpha_or_fills_opaque_when_all_zero() {
        let mut d = header(2, -1, 32);
        d.extend_from_slice(&[1, 2, 3, 128, 4, 5, 6, 0]);
        assert_eq!(dib_to_rgba(&d).unwrap().2, vec![3, 2, 1, 128, 6, 5, 4, 0]);
        let mut d = header(2, -1, 32);
        d.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        assert_eq!(dib_to_rgba(&d).unwrap().2, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }
}
