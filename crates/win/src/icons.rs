use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::thread;

use crossbeam_channel as channel;
use parking_lot::Mutex;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, ReleaseDC,
};
use windows::Win32::Graphics::GdiPlus::{GdiplusStartup, GdiplusStartupInput};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    SIIGBF_RESIZETOFIT,
};
use windows::core::PCWSTR;

use crate::wide::wide;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageKind {
    /// Fast file/folder shell icon (`SIIGBF_ICONONLY`).
    Icon,
    /// Real media/document thumbnail with automatic shell-icon fallback (`SIIGBF_RESIZETOFIT`).
    Thumbnail,
}

/// Top-down straight-alpha BGRA image buffer ready for GPUI `RenderImage`.
#[derive(Clone, Debug)]
pub struct BgraImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Keep a GDI+ token alive for the process lifetime so third-party shell handlers
/// cannot deadlock on `GdiplusStartup` under the Windows loader lock.
fn keep_gdiplus_alive() {
    static TOKEN: OnceLock<usize> = OnceLock::new();
    TOKEN.get_or_init(|| unsafe {
        let mut token = 0usize;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let _ = GdiplusStartup(&mut token, &input, std::ptr::null_mut());
        token
    });
}

fn ensure_com_sta() {
    thread_local! {
        static INIT: OnceLock<()> = const { OnceLock::new() };
    }
    INIT.with(|cell| {
        cell.get_or_init(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        });
    });
}

/// Fetch a Windows shell icon or thumbnail for `path` at `size` px using `IShellItemImageFactory`.
pub fn fetch_shell_image(path: &Path, size: u32, kind: ImageKind) -> Option<BgraImage> {
    keep_gdiplus_alive();
    ensure_com_sta();

    let path_wide = wide(path.as_os_str());
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(path_wide.as_ptr()), None).ok()? };

    let flags = match kind {
        ImageKind::Icon => SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
        ImageKind::Thumbnail => SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK,
    };

    let hbmp = unsafe {
        factory
            .GetImage(
                SIZE {
                    cx: size as i32,
                    cy: size as i32,
                },
                flags,
            )
            .ok()?
    };

    let result = hbitmap_to_bgra(hbmp);
    unsafe {
        let _ = DeleteObject(hbmp.into());
    }
    result
}

fn hbitmap_to_bgra(hbmp: HBITMAP) -> Option<BgraImage> {
    unsafe {
        let mut bm = BITMAP::default();
        let got = GetObjectW(
            hbmp.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        );
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }

        let width = bm.bmWidth as u32;
        let height = bm.bmHeight as u32;
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bm.bmWidth,
                // Negative height forces top-down scanlines.
                biHeight: -(bm.bmHeight),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut data = vec![0u8; (width * height * 4) as usize];
        let hdc = GetDC(None);
        let lines = GetDIBits(
            hdc,
            hbmp,
            0,
            height,
            Some(data.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = ReleaseDC(None, hdc);
        if lines == 0 {
            return None;
        }

        // Opaque shell bitmaps sometimes leave alpha=0; otherwise un-premultiply RGB
        // because GPUI expects straight-alpha BGRA.
        let any_alpha = data.chunks_exact(4).any(|px| px[3] != 0);
        if !any_alpha {
            for px in data.chunks_exact_mut(4) {
                px[3] = 255;
            }
        } else {
            for px in data.chunks_exact_mut(4) {
                let a = px[3] as u32;
                if a > 0 && a < 255 {
                    px[0] = ((px[0] as u32 * 255) / a).min(255) as u8;
                    px[1] = ((px[1] as u32 * 255) / a).min(255) as u8;
                    px[2] = ((px[2] as u32 * 255) / a).min(255) as u8;
                }
            }
        }

        Some(BgraImage {
            width,
            height,
            data,
        })
    }
}

/// Whether `ext` has per-file unique icons (`.exe`, `.ico`, `.lnk`, `.url`, `.msi`, etc.)
/// rather than sharing one icon per file extension.
pub fn has_unique_icon(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some("exe" | "ico" | "cur" | "ani" | "lnk" | "url" | "msi" | "appref-ms" | "scr")
    )
}

/// Whether `ext` is an image format shown in Pictures view.
pub fn is_image_ext(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "bmp"
                | "tif"
                | "tiff"
                | "avif"
                | "heic"
                | "heif"
                | "jxl"
                | "svg"
                | "psd"
                | "dds"
                | "tga"
                | "exr"
                | "hdr"
        )
    )
}

/// Whether `ext` is a video format (gets a play icon overlay on thumbnails and appears in Pictures view).
pub fn is_video_ext(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some(
            "mp4"
                | "mkv"
                | "webm"
                | "mov"
                | "avi"
                | "wmv"
                | "m4v"
                | "flv"
                | "ts"
                | "m2ts"
                | "mpg"
                | "mpeg"
                | "3gp"
                | "ogv"
        )
    )
}

/// Whether `ext` is an audio format that can carry embedded album art thumbnails.
pub fn is_audio_ext(ext: Option<&str>) -> bool {
    matches!(
        ext,
        Some(
            "mp3"
                | "m4a"
                | "flac"
                | "ogg"
                | "oga"
                | "opus"
                | "wav"
                | "wma"
                | "aac"
                | "aif"
                | "aiff"
                | "alac"
                | "wv"
                | "ape"
                | "mka"
                | "dsf"
                | "dff"
        )
    )
}

/// Whether `ext` is displayed as a full-bleed tile in Pictures view (images and videos).
pub fn is_picture_media(ext: Option<&str>) -> bool {
    is_image_ext(ext) || is_video_ext(ext)
}

/// Whether `ext` typically provides a rich Windows shell thumbnail (photos, videos, audio album art, PDFs, etc.).
pub fn supports_thumbnail(ext: Option<&str>) -> bool {
    is_picture_media(ext)
        || is_audio_ext(ext)
        || matches!(
            ext,
            Some("pdf" | "docx" | "xlsx" | "pptx" | "ttf" | "otf")
        )
}

#[derive(Debug)]
pub struct IconResult {
    pub key: String,
    pub image: Option<BgraImage>,
}

struct IconRequest {
    key: String,
    path: PathBuf,
    size: u32,
    kind: ImageKind,
}

/// Two-lane background pool: a dedicated fast lane for shell icons (so slow video/PDF
/// thumbnail providers never starve folder/file icons) plus worker threads for thumbnails.
pub struct IconPool {
    icon_tx: channel::Sender<IconRequest>,
    thumb_tx: channel::Sender<IconRequest>,
    rx: channel::Receiver<IconResult>,
    in_flight: Arc<Mutex<HashSet<String>>>,
}

impl IconPool {
    pub fn new(thumb_workers: usize, on_ready: impl Fn() + Send + Sync + 'static) -> Self {
        let (icon_tx, icon_rx) = channel::bounded::<IconRequest>(512);
        let (thumb_tx, thumb_rx) = channel::bounded::<IconRequest>(512);
        let (res_tx, res_rx) = channel::unbounded::<IconResult>();
        let in_flight = Arc::new(Mutex::new(HashSet::new()));
        let on_ready = Arc::new(on_ready);

        let spawn_worker = |name: String, rx: channel::Receiver<IconRequest>| {
            let tx = res_tx.clone();
            let in_flight = Arc::clone(&in_flight);
            let on_ready = Arc::clone(&on_ready);
            let _ = thread::Builder::new().name(name).spawn(move || {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                while let Ok(req) = rx.recv() {
                    let image = fetch_shell_image(&req.path, req.size, req.kind);
                    in_flight.lock().remove(&req.key);
                    let _ = tx.send(IconResult {
                        key: req.key,
                        image,
                    });
                    on_ready();
                }
            });
        };

        spawn_worker("fe-icon-quick".to_string(), icon_rx);
        for ix in 0..thumb_workers.max(1) {
            spawn_worker(format!("fe-thumb-{ix}"), thumb_rx.clone());
        }

        Self {
            icon_tx,
            thumb_tx,
            rx: res_rx,
            in_flight,
        }
    }

    pub fn request(&self, key: String, path: PathBuf, size: u32, kind: ImageKind) {
        let mut guard = self.in_flight.lock();
        if !guard.insert(key.clone()) {
            return;
        }
        drop(guard);

        let tx = match kind {
            ImageKind::Icon => &self.icon_tx,
            ImageKind::Thumbnail => &self.thumb_tx,
        };

        if tx
            .try_send(IconRequest {
                key: key.clone(),
                path,
                size,
                kind,
            })
            .is_err()
        {
            self.in_flight.lock().remove(&key);
        }
    }

    pub fn drain_results(&self) -> Vec<IconResult> {
        let mut out = Vec::new();
        while let Ok(res) = self.rx.try_recv() {
            out.push(res);
        }
        out
    }
}
