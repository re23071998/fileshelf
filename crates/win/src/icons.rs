use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;

use crossbeam_channel as channel;
use parking_lot::{Condvar, Mutex};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, ReleaseDC,
};
use windows::Win32::Graphics::GdiPlus::{GdiplusStartup, GdiplusStartupInput};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_ICON,
    SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES,
    SHGetFileInfoW, SHGetImageList, SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE, SHIL_SMALL,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::PCWSTR;

use crate::wide::wide;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageKind {
    /// Fast file/folder shell icon (`SIIGBF_ICONONLY`).
    Icon,
    /// Folder-with-contents shell thumbnail (`SIIGBF_RESIZETOFIT`) on its own lane so
    /// slow media decoders never starve folder thumbnails.
    FolderThumbnail,
    /// Real media/document thumbnail with automatic shell-icon fallback (`SIIGBF_RESIZETOFIT`).
    Thumbnail,
}

/// Media classification of a resolved `.lnk` shortcut target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShortcutMediaKind {
    Image,
    Video,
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

fn is_cloud_placeholder_path(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x0000_1000;
    const RECALL_ON_OPEN: u32 = 0x0004_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    std::fs::symlink_metadata(path)
        .map(|m| (m.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS)) != 0)
        .unwrap_or(false)
}

fn resolve_shortcut_thumb_target(
    path: &Path,
) -> Option<(PathBuf, ImageKind, Option<ShortcutMediaKind>)> {
    let info = crate::shortcut::resolve(path).ok()?;
    if !info.icon.is_empty() {
        return None;
    }
    let target = info.target;
    if target.as_os_str().is_empty() || is_cloud_placeholder_path(&target) {
        return None;
    }
    let meta = std::fs::metadata(&target).ok()?;
    if meta.is_dir() {
        return target
            .parent()
            .is_some()
            .then_some((target, ImageKind::FolderThumbnail, None));
    }
    let ext = target
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    let media = if is_image_ext(ext.as_deref()) {
        Some(ShortcutMediaKind::Image)
    } else if is_video_ext(ext.as_deref()) {
        Some(ShortcutMediaKind::Video)
    } else {
        None
    };
    supports_thumbnail(ext.as_deref()).then_some((target, ImageKind::Thumbnail, media))
}

fn fetch_shell_image_direct(path: &Path, size: u32, kind: ImageKind) -> Option<BgraImage> {
    let path_wide = wide(path.as_os_str());
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(path_wide.as_ptr()), None).ok()? };

    let flags = match kind {
        ImageKind::Icon => SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
        ImageKind::FolderThumbnail | ImageKind::Thumbnail => {
            SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK
        }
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

fn fetch_shell_image_with_meta(
    path: &Path,
    size: u32,
    kind: ImageKind,
) -> (Option<BgraImage>, Option<ShortcutMediaKind>) {
    keep_gdiplus_alive();
    ensure_com_sta();

    if kind == ImageKind::Thumbnail && crate::shortcut::is_shortcut(path) {
        if let Some((target, target_kind, media)) = resolve_shortcut_thumb_target(path) {
            if let Some(img) = fetch_shell_image_direct(&target, size, target_kind) {
                return (Some(img), media);
            }
            return (fetch_shell_image_direct(path, size, ImageKind::Icon), media);
        }
        return (fetch_shell_image_direct(path, size, ImageKind::Icon), None);
    }

    (fetch_shell_image_direct(path, size, kind), None)
}

/// Fetch a Windows shell icon or thumbnail for `path` at `size` px using `IShellItemImageFactory`.
pub fn fetch_shell_image(path: &Path, size: u32, kind: ImageKind) -> Option<BgraImage> {
    fetch_shell_image_with_meta(path, size, kind).0
}

/// Fetch a Windows shell icon without touching disk (`SHGFI_USEFILEATTRIBUTES`), used as a
/// fallback for virtual paths such as entries inside archives.
fn fetch_virtual_icon(path: &Path, is_dir: bool, size: u32) -> Option<BgraImage> {
    keep_gdiplus_alive();
    ensure_com_sta();

    let attrs: FILE_FLAGS_AND_ATTRIBUTES = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    // Pass just the filename (or a dummy name for dirs) so Windows resolves the icon by
    // extension/attribute without trying to parse non-existent parent archive segments.
    let name_wide = if is_dir {
        wide(std::ffi::OsStr::new("folder"))
    } else {
        let name = path.file_name().unwrap_or_else(|| std::ffi::OsStr::new("file"));
        wide(name)
    };

    let shil = if size > 48 {
        SHIL_JUMBO
    } else if size > 32 {
        SHIL_EXTRALARGE
    } else if size > 16 {
        SHIL_LARGE
    } else {
        SHIL_SMALL
    };

    unsafe {
        let mut sfi = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(
            PCWSTR(name_wide.as_ptr()),
            attrs,
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES,
        );
        if ok != 0 {
            if let Ok(list) = SHGetImageList::<IImageList>(shil as i32) {
                if let Ok(hicon) = list.GetIcon(sfi.iIcon, ILD_TRANSPARENT.0) {
                    if !hicon.is_invalid() {
                        let img = hicon_to_bgra(hicon);
                        let _ = DestroyIcon(hicon);
                        if img.is_some() {
                            return img;
                        }
                    }
                }
            }
        }

        // Fallback to SHGFI_ICON directly if SHGetImageList failed.
        let mut sfi = SHFILEINFOW::default();
        let size_flag = if size <= 16 {
            SHGFI_SMALLICON
        } else {
            SHGFI_LARGEICON
        };
        let ok = SHGetFileInfoW(
            PCWSTR(name_wide.as_ptr()),
            attrs,
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_USEFILEATTRIBUTES | size_flag,
        );
        if ok != 0 && !sfi.hIcon.is_invalid() {
            let img = hicon_to_bgra(sfi.hIcon);
            let _ = DestroyIcon(sfi.hIcon);
            return img;
        }
    }
    None
}

fn fetch_shell_image_or_virtual(
    path: &Path,
    size: u32,
    kind: ImageKind,
    is_dir: bool,
) -> (Option<BgraImage>, Option<ShortcutMediaKind>) {
    let (img, media) = fetch_shell_image_with_meta(path, size, kind);
    (img.or_else(|| fetch_virtual_icon(path, is_dir, size)), media)
}

fn hicon_to_bgra(hicon: HICON) -> Option<BgraImage> {
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(hicon, &mut info).ok()?;
        let result = if !info.hbmColor.is_invalid() {
            hbitmap_to_bgra_with_mask(info.hbmColor, info.hbmMask)
        } else {
            None
        };
        if !info.hbmColor.is_invalid() {
            let _ = DeleteObject(info.hbmColor.into());
        }
        if !info.hbmMask.is_invalid() {
            let _ = DeleteObject(info.hbmMask.into());
        }
        result
    }
}

fn hbitmap_to_bgra_with_mask(hbmp: HBITMAP, hmask: HBITMAP) -> Option<BgraImage> {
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
        if lines == 0 {
            let _ = ReleaseDC(None, hdc);
            return None;
        }

        let any_alpha = data.chunks_exact(4).any(|px| px[3] != 0);
        if !any_alpha && !hmask.is_invalid() {
            let mut mask = vec![0u8; (width * height * 4) as usize];
            let mask_lines = GetDIBits(
                hdc,
                hmask,
                0,
                height,
                Some(mask.as_mut_ptr() as *mut _),
                &mut bmi,
                DIB_RGB_COLORS,
            );
            let _ = ReleaseDC(None, hdc);
            if mask_lines != 0 {
                for (px, m) in data.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                    px[3] = if m[0] != 0 { 0 } else { 255 };
                }
            } else {
                for px in data.chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        } else {
            let _ = ReleaseDC(None, hdc);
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
        }

        Some(BgraImage {
            width,
            height,
            data,
        })
    }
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
    pub shortcut_media: Option<ShortcutMediaKind>,
}

struct IconRequest {
    key: String,
    path: PathBuf,
    size: u32,
    kind: ImageKind,
    generation: u64,
}

struct IconLane {
    queue: Mutex<VecDeque<IconRequest>>,
    cv: Condvar,
    max_pending: usize,
}

impl IconLane {
    fn new(max_pending: usize) -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            max_pending,
        }
    }

    fn push(&self, req: IconRequest, in_flight: &Mutex<HashSet<String>>) {
        let mut q = self.queue.lock();
        if q.len() >= self.max_pending {
            if let Some(dropped) = q.pop_front() {
                in_flight.lock().remove(&dropped.key);
            }
        }
        q.push_back(req);
        self.cv.notify_one();
    }

    fn pop_blocking(&self) -> IconRequest {
        let mut q = self.queue.lock();
        loop {
            if let Some(req) = q.pop_front() {
                return req;
            }
            self.cv.wait(&mut q);
        }
    }
}

struct ThumbLane {
    stack: Mutex<Vec<IconRequest>>,
    cv: Condvar,
    max_pending: usize,
}

impl ThumbLane {
    fn new(max_pending: usize) -> Self {
        Self {
            stack: Mutex::new(Vec::new()),
            cv: Condvar::new(),
            max_pending,
        }
    }

    fn push(&self, req: IconRequest, in_flight: &Mutex<HashSet<String>>) {
        let mut s = self.stack.lock();
        if s.len() >= self.max_pending {
            let dropped = s.remove(0);
            in_flight.lock().remove(&dropped.key);
        }
        s.push(req);
        self.cv.notify_one();
    }

    fn pop_lifo_blocking(&self) -> IconRequest {
        let mut s = self.stack.lock();
        loop {
            if let Some(req) = s.pop() {
                return req;
            }
            self.cv.wait(&mut s);
        }
    }

    fn clear(&self, in_flight: &Mutex<HashSet<String>>) {
        let mut s = self.stack.lock();
        if s.is_empty() {
            return;
        }
        let mut flight = in_flight.lock();
        for req in s.drain(..) {
            flight.remove(&req.key);
        }
    }
}

/// Three-lane background pool:
/// - `fe-icon-quick`: dedicated fast lane for shell icons (`SIIGBF_ICONONLY`)
/// - `fe-dir-thumb-*`: dedicated LIFO lane for folder thumbnails so heavy media decodes
///   never block folders
/// - `fe-thumb-*`: LIFO worker pool for media/document thumbnails, cancellable on navigation
pub struct IconPool {
    icon_lane: Arc<IconLane>,
    dir_thumb_lane: Arc<ThumbLane>,
    thumb_lane: Arc<ThumbLane>,
    rx: channel::Receiver<IconResult>,
    in_flight: Arc<Mutex<HashSet<String>>>,
    thumb_generation: Arc<AtomicU64>,
}

impl IconPool {
    pub fn new(thumb_workers: usize, on_ready: impl Fn() + Send + Sync + 'static) -> Self {
        let icon_lane = Arc::new(IconLane::new(512));
        let dir_thumb_lane = Arc::new(ThumbLane::new(256));
        let thumb_lane = Arc::new(ThumbLane::new(512));
        let (res_tx, res_rx) = channel::unbounded::<IconResult>();
        let in_flight = Arc::new(Mutex::new(HashSet::new()));
        let thumb_generation = Arc::new(AtomicU64::new(0));
        let on_ready = Arc::new(on_ready);

        // Fast shell-icon worker (FIFO, never cancelled).
        {
            let lane = Arc::clone(&icon_lane);
            let tx = res_tx.clone();
            let in_flight = Arc::clone(&in_flight);
            let on_ready = Arc::clone(&on_ready);
            let _ = thread::Builder::new()
                .name("fe-icon-quick".to_string())
                .spawn(move || {
                    unsafe {
                        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                    }
                    loop {
                        let req = lane.pop_blocking();
                        let is_dir = req.key.starts_with("__folder__@")
                            || req.key.starts_with("dir:")
                            || req.key.starts_with("dirthumb:");
                        let (image, shortcut_media) = fetch_shell_image_or_virtual(
                            &req.path,
                            req.size,
                            req.kind,
                            is_dir,
                        );
                        in_flight.lock().remove(&req.key);
                        let _ = tx.send(IconResult {
                            key: req.key,
                            image,
                            shortcut_media,
                        });
                        on_ready();
                    }
                });
        }

        let spawn_thumb_worker = |name: String, lane: Arc<ThumbLane>| {
            let tx = res_tx.clone();
            let in_flight = Arc::clone(&in_flight);
            let thumb_generation = Arc::clone(&thumb_generation);
            let on_ready = Arc::clone(&on_ready);
            let _ = thread::Builder::new().name(name).spawn(move || {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                loop {
                    let req = lane.pop_lifo_blocking();
                    if req.generation != thumb_generation.load(Ordering::Relaxed) {
                        in_flight.lock().remove(&req.key);
                        continue;
                    }
                    let is_dir = req.key.starts_with("__folder__@")
                        || req.key.starts_with("dir:")
                        || req.key.starts_with("dirthumb:");
                    let (image, shortcut_media) = fetch_shell_image_or_virtual(
                        &req.path,
                        req.size,
                        req.kind,
                        is_dir,
                    );
                    in_flight.lock().remove(&req.key);
                    let _ = tx.send(IconResult {
                        key: req.key,
                        image,
                        shortcut_media,
                    });
                    on_ready();
                }
            });
        };

        for ix in 0..2 {
            spawn_thumb_worker(format!("fe-dir-thumb-{ix}"), Arc::clone(&dir_thumb_lane));
        }
        for ix in 0..thumb_workers.max(1) {
            spawn_thumb_worker(format!("fe-thumb-{ix}"), Arc::clone(&thumb_lane));
        }

        Self {
            icon_lane,
            dir_thumb_lane,
            thumb_lane,
            rx: res_rx,
            in_flight,
            thumb_generation,
        }
    }

    pub fn request(&self, key: String, path: PathBuf, size: u32, kind: ImageKind) {
        let mut guard = self.in_flight.lock();
        if !guard.insert(key.clone()) {
            return;
        }
        drop(guard);

        let generation = self.thumb_generation.load(Ordering::Relaxed);
        let req = IconRequest {
            key,
            path,
            size,
            kind,
            generation,
        };

        match kind {
            ImageKind::Icon => self.icon_lane.push(req, &self.in_flight),
            ImageKind::FolderThumbnail => self.dir_thumb_lane.push(req, &self.in_flight),
            ImageKind::Thumbnail => self.thumb_lane.push(req, &self.in_flight),
        }
    }

    /// Discards queued (not yet started) thumbnail requests from previous folders so newly
    /// opened folders render immediately instead of waiting behind stale decodes.
    pub fn cancel_pending_thumbnails(&self) {
        self.thumb_generation.fetch_add(1, Ordering::Relaxed);
        self.dir_thumb_lane.clear(&self.in_flight);
        self.thumb_lane.clear(&self.in_flight);
    }

    pub fn drain_results(&self) -> Vec<IconResult> {
        let mut out = Vec::new();
        while let Ok(res) = self.rx.try_recv() {
            out.push(res);
        }
        out
    }
}
