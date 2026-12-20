//! OLE Drag & Drop (`SHDoDragDrop`) plumbing for dragging files out to Windows Explorer, the
//! desktop, other apps, or back into this application with the standard shell data object and drag
//! image.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, TRUE};
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILFindLastID, SHCreateDataObject, SHDoDragDrop, SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetSystemMetrics, GetWindowThreadProcessId, IsWindowVisible,
    SM_SWAPBUTTON, SW_HIDE, ShowWindow,
};
use windows::core::{BOOL, PCWSTR};

use crate::fileops::Transfer;

pub(crate) struct Pidl(pub(crate) *mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
        }
    }
}

pub(crate) fn parse(path: &Path) -> anyhow::Result<Pidl> {
    let w = crate::wide::shell_name(path);
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None)? };
    Ok(Pidl(pidl))
}

/// Shell data object for items that share one parent folder.
///
/// The parent `IShellFolder` is bound once and each child is parsed by its relative name inside it
/// (avoiding `SHParseDisplayName` per full path which takes ~1.5 ms per item). Falls back to full
/// path parsing for shell namespaces that only accept full paths.
pub fn data_object(items: &[PathBuf]) -> anyhow::Result<IDataObject> {
    use windows::Win32::UI::Shell::{IShellFolder, SHGetDesktopFolder};
    anyhow::ensure!(!items.is_empty(), "no items");
    let parent = items[0]
        .parent()
        .ok_or_else(|| anyhow::anyhow!("no parent"))?;
    let folder = parse(parent)?;
    let items: Vec<&PathBuf> = items
        .iter()
        .filter(|p| p.parent() == Some(parent))
        .collect();
    let shell_folder: Option<IShellFolder> = unsafe {
        SHGetDesktopFolder()
            .and_then(|d| d.BindToObject(folder.0, None))
            .ok()
    };
    let mut kept: Vec<(Pidl, bool)> = Vec::with_capacity(items.len());
    for p in &items {
        let by_name = shell_folder
            .as_ref()
            .zip(p.file_name())
            .and_then(|(sf, name)| {
                let w: Vec<u16> = name.to_string_lossy().encode_utf16().chain(Some(0)).collect();
                let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
                unsafe {
                    sf.ParseDisplayName(
                        HWND::default(),
                        None,
                        PCWSTR(w.as_ptr()),
                        None,
                        &mut child,
                        std::ptr::null_mut(),
                    )
                }
                .ok()?;
                (!child.is_null()).then_some(Pidl(child))
            });
        kept.push(match by_name {
            Some(c) => (c, true),
            None => (parse(p)?, false),
        });
    }
    let children: Vec<*const ITEMIDLIST> = kept
        .iter()
        .map(|(p, relative)| {
            if *relative {
                p.0 as *const _
            } else {
                unsafe { ILFindLastID(p.0) as *const _ }
            }
        })
        .collect();
    Ok(unsafe { SHCreateDataObject(Some(folder.0), Some(&children), None)? })
}

/// Run a modal OLE drag on the calling thread (must be the drag STA thread, see `sta::run_drag`).
/// `ui_thread` is the thread ID of the window where the drag started; its input state is attached
/// so this thread can take mouse capture while the button is still held.
pub fn drag_out(owner: HWND, ui_thread: u32, items: &[PathBuf]) -> anyhow::Result<DROPEFFECT> {
    drag_out_allowing(
        owner,
        ui_thread,
        items,
        DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
    )
}

/// [`drag_out`] for files that must not be moved by the target (copy or link only).
pub fn drag_out_copy_only(
    owner: HWND,
    ui_thread: u32,
    items: &[PathBuf],
) -> anyhow::Result<DROPEFFECT> {
    mark_copy_only(items, DRAG_LIMIT);
    let r = drag_out_allowing(owner, ui_thread, items, DROPEFFECT_COPY | DROPEFFECT_LINK);
    mark_copy_only(items, AFTER_DRAG);
    r
}

/// Run a modal OLE drag immediately while `ready` extracts files on a background thread.
///
/// Starting `SHDoDragDrop` immediately with a deferred `CF_HDROP` `IDataObject` ensures the drag
/// begins while the mouse button is still held; `GetData(CF_HDROP)` waits for extraction only when
/// the drop target asks for the paths.
pub fn drag_out_deferred(
    owner: HWND,
    ui_thread: u32,
    ready: std::thread::JoinHandle<anyhow::Result<Vec<PathBuf>>>,
) -> anyhow::Result<DROPEFFECT> {
    let resolved = std::sync::Arc::new(std::sync::OnceLock::new());
    let data = deferred_data_object(ready, resolved.clone());
    let r = drag_data(owner, ui_thread, data, DROPEFFECT_COPY | DROPEFFECT_LINK);
    if let Some(Ok(paths)) = resolved.get() {
        mark_copy_only(paths, AFTER_DRAG);
    }
    r
}

fn deferred_data_object(
    ready: std::thread::JoinHandle<anyhow::Result<Vec<PathBuf>>>,
    resolved: std::sync::Arc<std::sync::OnceLock<Result<Vec<PathBuf>, String>>>,
) -> IDataObject {
    let preferred_fmt = unsafe {
        windows::Win32::System::DataExchange::RegisterClipboardFormatW(windows::core::w!(
            "Preferred DropEffect"
        )) as u16
    };
    DeferredDrop {
        ready: Mutex::new(Some(ready)),
        resolved,
        preferred_fmt,
    }
    .into()
}

#[windows::core::implement(windows::Win32::System::Com::IDataObject)]
struct DeferredDrop {
    ready: Mutex<Option<std::thread::JoinHandle<anyhow::Result<Vec<PathBuf>>>>>,
    resolved: std::sync::Arc<std::sync::OnceLock<Result<Vec<PathBuf>, String>>>,
    preferred_fmt: u16,
}

impl DeferredDrop {
    fn paths(&self) -> Result<&[PathBuf], &str> {
        let res = self.resolved.get_or_init(|| {
            let Some(handle) = self.ready.lock().ok().and_then(|mut g| g.take()) else {
                return Err("drag: extraction handle already taken".to_string());
            };
            match handle.join() {
                Ok(Ok(paths)) => {
                    mark_copy_only(&paths, DRAG_LIMIT);
                    Ok(paths)
                }
                Ok(Err(e)) => {
                    log::warn!("drag: could not extract from archive: {e:#}");
                    Err(e.to_string())
                }
                Err(_) => {
                    log::warn!("drag: archive extraction thread panicked");
                    Err("extraction panicked".to_string())
                }
            }
        });
        match res {
            Ok(paths) => Ok(paths.as_slice()),
            Err(e) => Err(e.as_str()),
        }
    }
}

fn hglobal_medium(bytes: &[u8]) -> windows::core::Result<windows::Win32::System::Com::STGMEDIUM> {
    use std::mem::ManuallyDrop;
    use windows::Win32::System::Com::{STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let p = GlobalLock(h) as *mut u8;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: h },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }
}

fn hdrop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Shell::DROPFILES;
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
        for c in crate::wide::wide(p.as_os_str()) {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

#[allow(non_snake_case)]
impl windows::Win32::System::Com::IDataObject_Impl for DeferredDrop_Impl {
    fn GetData(
        &self,
        f: *const windows::Win32::System::Com::FORMATETC,
    ) -> windows::core::Result<windows::Win32::System::Com::STGMEDIUM> {
        use windows::Win32::Foundation::{DV_E_FORMATETC, E_FAIL};
        use windows::Win32::System::Com::TYMED_HGLOBAL;
        use windows::Win32::System::Ole::CF_HDROP;
        let f = unsafe { &*f };
        if f.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
            return Err(DV_E_FORMATETC.into());
        }
        if f.cfFormat == self.preferred_fmt {
            return hglobal_medium(&DROPEFFECT_COPY.0.to_le_bytes());
        }
        if f.cfFormat == CF_HDROP.0 {
            let paths = self
                .paths()
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            return hglobal_medium(&hdrop_bytes(paths));
        }
        Err(DV_E_FORMATETC.into())
    }

    fn GetDataHere(
        &self,
        _: *const windows::Win32::System::Com::FORMATETC,
        _: *mut windows::Win32::System::Com::STGMEDIUM,
    ) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn QueryGetData(
        &self,
        f: *const windows::Win32::System::Com::FORMATETC,
    ) -> windows::core::HRESULT {
        use windows::Win32::Foundation::{DV_E_FORMATETC, S_OK};
        use windows::Win32::System::Com::TYMED_HGLOBAL;
        use windows::Win32::System::Ole::CF_HDROP;
        let f = unsafe { &*f };
        if f.tymed & (TYMED_HGLOBAL.0 as u32) != 0
            && (f.cfFormat == CF_HDROP.0 || f.cfFormat == self.preferred_fmt)
        {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _: *const windows::Win32::System::Com::FORMATETC,
        _: *mut windows::Win32::System::Com::FORMATETC,
    ) -> windows::core::HRESULT {
        windows::Win32::Foundation::E_NOTIMPL
    }

    fn SetData(
        &self,
        _: *const windows::Win32::System::Com::FORMATETC,
        _: *const windows::Win32::System::Com::STGMEDIUM,
        _: BOOL,
    ) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn EnumFormatEtc(
        &self,
        direction: u32,
    ) -> windows::core::Result<windows::Win32::System::Com::IEnumFORMATETC> {
        use windows::Win32::System::Com::{DATADIR_GET, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::CF_HDROP;
        if direction != DATADIR_GET.0 as u32 {
            return Err(windows::Win32::Foundation::E_NOTIMPL.into());
        }
        let fmt = |cf: u16| FORMATETC {
            cfFormat: cf,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        unsafe {
            windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc(&[
                fmt(CF_HDROP.0),
                fmt(self.preferred_fmt),
            ])
        }
    }

    fn DAdvise(
        &self,
        _: *const windows::Win32::System::Com::FORMATETC,
        _: u32,
        _: windows::core::Ref<windows::Win32::System::Com::IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(windows::Win32::Foundation::OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> windows::core::Result<windows::Win32::System::Com::IEnumSTATDATA> {
        Err(windows::Win32::Foundation::OLE_E_ADVISENOTSUPPORTED.into())
    }
}

/// How long a copy-only drag may last before its paths expire.
const DRAG_LIMIT: Duration = Duration::from_secs(600);
/// How long paths remain marked after the drag loop ends.
const AFTER_DRAG: Duration = Duration::from_secs(5);

static COPY_ONLY: Mutex<Vec<(String, Instant)>> = Mutex::new(Vec::new());

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// Mark `items` as belonging to a copy-only drag for `for_how_long`.
pub fn mark_copy_only(items: &[PathBuf], for_how_long: Duration) {
    let now = Instant::now();
    let Ok(mut marks) = COPY_ONLY.lock() else {
        return;
    };
    marks.retain(|(_, until)| *until > now);
    for p in items {
        let k = key(p);
        marks.retain(|(m, _)| *m != k);
        marks.push((k, now + for_how_long));
    }
}

fn copy_only_at(sources: &[PathBuf], now: Instant) -> bool {
    let Ok(marks) = COPY_ONLY.lock() else {
        return false;
    };
    !sources.is_empty()
        && sources
            .iter()
            .all(|s| marks.iter().any(|(m, until)| *until > now && *m == key(s)))
}

fn drag_out_allowing(
    owner: HWND,
    ui_thread: u32,
    items: &[PathBuf],
    allowed: DROPEFFECT,
) -> anyhow::Result<DROPEFFECT> {
    drag_data(owner, ui_thread, data_object(items)?, allowed)
}

/// Modal OLE drag loop for a pre-built `IDataObject`.
pub(crate) fn drag_data(
    owner: HWND,
    ui_thread: u32,
    data: IDataObject,
    allowed: DROPEFFECT,
) -> anyhow::Result<DROPEFFECT> {
    let waited = asked_ms_ago();
    unsafe {
        let down = |vk: i32| (GetAsyncKeyState(vk) as u16 & 0x8000) != 0;
        if !down(VK_LBUTTON.0 as i32) && !down(VK_RBUTTON.0 as i32) {
            log::warn!(
                "drag: not begun, button was up again {} after drag was requested",
                ms(waited)
            );
            return Ok(DROPEFFECT(0));
        }
        if waited.is_some_and(|w| w >= 200) {
            log::warn!("drag: begins {} after it was requested", ms(waited));
        }
        let me = GetCurrentThreadId();
        let attached = ui_thread != 0 && AttachThreadInput(me, ui_thread, true).as_bool();
        buttons_into_key_state();
        let serial = DRAGS.fetch_add(1, Ordering::SeqCst) + 1;
        DRAGGING.store(true, Ordering::SeqCst);
        let began = Instant::now();
        let r = SHDoDragDrop(Some(owner), &data, None, allowed);
        let took = began.elapsed().as_millis();
        if took < 60 {
            log::warn!(
                "drag: Windows ended it after {took} ms ({r:?}); thread input was {}",
                if attached {
                    "attached to UI thread"
                } else {
                    "NOT attached to UI thread"
                }
            );
        }
        if attached {
            let _ = AttachThreadInput(me, ui_thread, false);
        }
        DRAGGING.store(false, Ordering::SeqCst);
        put_away_drag_images(serial);
        Ok(r?)
    }
}

static SAID_KEY_STATE: AtomicBool = AtomicBool::new(false);

/// Write the physical mouse buttons and Ctrl/Shift/Alt into this thread's logical key state
/// because `AttachThreadInput` resets `GetKeyState`/`GetKeyboardState`.
fn buttons_into_key_state() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardState, SetKeyboardState, VK_CONTROL, VK_MENU, VK_SHIFT,
    };
    let mut state = [0u8; 256];
    unsafe {
        if GetKeyboardState(&mut state).is_err() {
            return;
        }
        let swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
        for vk in [
            VK_LBUTTON.0,
            VK_RBUTTON.0,
            VK_CONTROL.0,
            VK_SHIFT.0,
            VK_MENU.0,
        ] {
            let held = (GetAsyncKeyState(physical_button(vk, swapped) as i32) as u16 & 0x8000) != 0;
            let was = state[vk as usize] & 0x80 != 0;
            if held != was && !SAID_KEY_STATE.swap(true, Ordering::Relaxed) {
                log::warn!(
                    "drag: thread key state had key {vk:#04x} {} while it is {} (synced; logged once)",
                    if was { "down" } else { "up" },
                    if held { "down" } else { "up" }
                );
            }
            state[vk as usize] = (state[vk as usize] & !0x80) | if held { 0x80 } else { 0 };
        }
        let _ = SetKeyboardState(&state);
    }
}

fn physical_button(vk: u16, swapped: bool) -> u16 {
    match vk {
        _ if !swapped => vk,
        v if v == VK_LBUTTON.0 => VK_RBUTTON.0,
        v if v == VK_RBUTTON.0 => VK_LBUTTON.0,
        _ => vk,
    }
}

static ASKED: Mutex<Option<Instant>> = Mutex::new(None);

/// Record on the UI thread when a pointer press crosses the drag threshold.
pub fn drag_asked() {
    if DRAGGING.load(Ordering::SeqCst) {
        log::warn!("drag: requested while previous drag has not ended yet");
    }
    *ASKED.lock().unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
}

fn asked_ms_ago() -> Option<u128> {
    ASKED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
        .map(|t| t.elapsed().as_millis())
}

fn ms(waited: Option<u128>) -> String {
    waited.map_or_else(|| "an unknown time".to_string(), |w| format!("{w} ms"))
}

static DRAGS: AtomicU32 = AtomicU32::new(0);
static DRAGGING: AtomicBool = AtomicBool::new(false);

/// Whether an OLE drag initiated by this process is currently running.
pub fn our_drag_running() -> bool {
    DRAGGING.load(Ordering::SeqCst)
}

/// Hide any leftover `SysDragImage` windows when no drag of ours is running.
pub fn sweep_drag_images() {
    if !DRAGGING.load(Ordering::SeqCst) {
        let n = hide_drag_images();
        if n > 0 {
            log::info!("dnd: hid {n} leftover drag image window(s)");
        }
    }
}

fn put_away_drag_images(serial: u32) {
    hide_drag_images();
    std::thread::spawn(move || {
        for wait in [600u64, 1400, 3000] {
            std::thread::sleep(Duration::from_millis(wait));
            if DRAGS.load(Ordering::SeqCst) != serial || DRAGGING.load(Ordering::SeqCst) {
                return;
            }
            let n = hide_drag_images();
            if n > 0 {
                log::info!("dnd: hid {n} drag image window(s) {wait} ms after drag end");
            }
        }
    });
}

/// Hide all visible `SysDragImage` windows owned by this process; returns the count hidden.
pub fn hide_drag_images() -> usize {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == GetCurrentProcessId() && IsWindowVisible(hwnd).as_bool() {
                let mut buf = [0u16; 32];
                let n = GetClassNameW(hwnd, &mut buf) as usize;
                if String::from_utf16_lossy(&buf[..n]) == "SysDragImage" {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    *(lp.0 as *mut usize) += 1;
                }
            }
        }
        TRUE
    }
    let mut hidden = 0usize;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut hidden as *mut usize as isize));
    }
    hidden
}

/// Plain-drag policy when neither Ctrl nor Shift is held:
/// `0` = Explorer default (Move on same volume, Copy across volumes),
/// `1` = always Move, `2` = always Copy.
static PLAIN_DRAG: AtomicU8 = AtomicU8::new(0);

/// Configure the plain-drag transfer policy (`0`, `1`, or `2`).
pub fn set_plain_drag(kind: u8) {
    PLAIN_DRAG.store(kind.min(2), Ordering::Relaxed);
}

/// Determine whether a drop of `sources` into `dest_dir` should Copy or Move.
pub fn default_transfer(sources: &[PathBuf], dest_dir: &Path, ctrl: bool, shift: bool) -> Transfer {
    transfer_with(
        sources,
        dest_dir,
        ctrl,
        shift,
        PLAIN_DRAG.load(Ordering::Relaxed),
    )
}

fn transfer_with(
    sources: &[PathBuf],
    dest_dir: &Path,
    ctrl: bool,
    shift: bool,
    plain: u8,
) -> Transfer {
    if copy_only_at(sources, Instant::now()) {
        return Transfer::Copy;
    }
    if ctrl {
        return Transfer::Copy;
    }
    if shift {
        return Transfer::Move;
    }
    match plain {
        1 => return Transfer::Move,
        2 => return Transfer::Copy,
        _ => {}
    }
    let vol = |p: &Path| {
        p.components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
    };
    match sources.first() {
        Some(s) if vol(s) == vol(dest_dir) => Transfer::Move,
        _ => Transfer::Copy,
    }
}

/// True when dropping `sources` into `dest_dir` as a Move makes no sense (onto itself, its own
/// descendant, or into the folder they already live in).
pub fn is_invalid_drop(sources: &[PathBuf], dest_dir: &Path) -> bool {
    is_invalid_drop_as(sources, dest_dir, Transfer::Move)
}

/// [`is_invalid_drop`] parameterized by transfer `kind` (allows Copy into the same folder as a
/// duplicate, while still forbidding dropping a folder into itself or its own descendant).
pub fn is_invalid_drop_as(sources: &[PathBuf], dest_dir: &Path, kind: Transfer) -> bool {
    sources
        .iter()
        .any(|s| dest_dir == s || dest_dir.starts_with(s))
        || (kind == Transfer::Move && sources.iter().all(|s| s.parent() == Some(dest_dir)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_rules() {
        let src = vec![PathBuf::from(r"C:\a\x.txt")];
        assert_eq!(
            default_transfer(&src, Path::new(r"C:\b"), false, false),
            Transfer::Move
        );
        assert_eq!(
            default_transfer(&src, Path::new(r"D:\b"), false, false),
            Transfer::Copy
        );
        assert_eq!(
            default_transfer(&src, Path::new(r"D:\b"), false, true),
            Transfer::Move
        );
        assert_eq!(
            default_transfer(&src, Path::new(r"C:\b"), true, false),
            Transfer::Copy
        );
        assert_eq!(
            transfer_with(&src, Path::new(r"C:\b"), false, false, 2),
            Transfer::Copy
        );
        assert_eq!(
            transfer_with(&src, Path::new(r"C:\b"), false, true, 2),
            Transfer::Move
        );
        assert_eq!(
            transfer_with(&src, Path::new(r"D:\b"), false, false, 1),
            Transfer::Move
        );
        assert_eq!(
            transfer_with(&src, Path::new(r"D:\b"), true, false, 1),
            Transfer::Copy
        );
        assert_eq!(
            transfer_with(&src, Path::new(r"D:\b"), false, false, 0),
            Transfer::Copy
        );
        assert!(is_invalid_drop(&src, Path::new(r"C:\a")));
        assert!(is_invalid_drop(
            &[PathBuf::from(r"C:\a")],
            Path::new(r"C:\a\sub")
        ));
        assert!(!is_invalid_drop(&src, Path::new(r"C:\b")));
        assert!(!is_invalid_drop_as(
            &src,
            Path::new(r"C:\a"),
            Transfer::Copy
        ));
        assert!(is_invalid_drop_as(
            &[PathBuf::from(r"C:\a")],
            Path::new(r"C:\a"),
            Transfer::Copy
        ));
        assert!(is_invalid_drop_as(
            &[PathBuf::from(r"C:\a")],
            Path::new(r"C:\a\sub"),
            Transfer::Copy
        ));
    }

    #[test]
    fn with_the_buttons_swapped_the_held_primary_button_is_read_from_the_right_one() {
        let (l, r, ctrl) = (
            VK_LBUTTON.0,
            VK_RBUTTON.0,
            windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL.0,
        );
        assert_eq!(physical_button(l, false), l);
        assert_eq!(physical_button(r, false), r);
        assert_eq!(physical_button(l, true), r);
        assert_eq!(physical_button(r, true), l);
        assert_eq!(physical_button(ctrl, true), ctrl, "keys are not swapped");
    }

    #[test]
    fn a_file_dragged_copy_only_is_copied_by_our_own_windows_even_on_the_same_drive() {
        let mine = PathBuf::from("C:/fe-copy-only-test/mine.txt");
        let other = PathBuf::from("C:/fe-copy-only-test/other.txt");
        let one = |p: &PathBuf, shift: bool| {
            default_transfer(
                std::slice::from_ref(p),
                Path::new("C:/fe-copy-only-dest"),
                false,
                shift,
            )
        };
        assert_eq!(one(&mine, false), Transfer::Move);
        mark_copy_only(std::slice::from_ref(&mine), Duration::from_secs(60));
        assert_eq!(one(&mine, false), Transfer::Copy);
        assert_eq!(one(&mine, true), Transfer::Copy, "Shift does not move it");
        assert_eq!(
            default_transfer(
                &[PathBuf::from("c:/FE-COPY-ONLY-TEST/MINE.TXT")],
                Path::new("C:/fe-copy-only-dest"),
                false,
                false
            ),
            Transfer::Copy,
            "case does not matter"
        );
        assert_eq!(one(&other, false), Transfer::Move);
        assert_eq!(
            default_transfer(
                &[mine.clone(), other],
                Path::new("C:/fe-copy-only-dest"),
                false,
                false
            ),
            Transfer::Move
        );
        assert!(copy_only_at(std::slice::from_ref(&mine), Instant::now()));
        assert!(!copy_only_at(
            std::slice::from_ref(&mine),
            Instant::now() + Duration::from_secs(61)
        ));
        mark_copy_only(std::slice::from_ref(&mine), Duration::ZERO);
        assert_eq!(one(&mine, false), Transfer::Move);
    }

    #[test]
    fn a_drag_picture_left_on_the_screen_is_hidden_and_other_windows_are_not() {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::{PCWSTR, w};
        unsafe extern "system" fn proc_(
            h: HWND,
            m: u32,
            wp: windows::Win32::Foundation::WPARAM,
            lp: LPARAM,
        ) -> windows::Win32::Foundation::LRESULT {
            unsafe { DefWindowProcW(h, m, wp, lp) }
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let make = |class: PCWSTR| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(proc_),
                    hInstance: hinst.into(),
                    lpszClassName: class,
                    ..Default::default()
                };
                RegisterClassW(&wc);
                let h = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    class,
                    w!(""),
                    WS_POPUP,
                    -32000,
                    -32000,
                    1,
                    1,
                    None,
                    None,
                    Some(hinst.into()),
                    None,
                )
                .unwrap();
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                h
            };
            let picture = make(w!("SysDragImage"));
            let other = make(w!("file_explorer_re.NotADragImage"));
            assert!(IsWindowVisible(picture).as_bool());
            assert!(hide_drag_images() >= 1);
            assert!(
                !IsWindowVisible(picture).as_bool(),
                "the drag picture is hidden"
            );
            assert!(
                IsWindowVisible(other).as_bool(),
                "another window is left alone"
            );
            assert_eq!(hide_drag_images(), 0, "nothing more to hide");
            let _ = DestroyWindow(picture);
            let _ = DestroyWindow(other);
        }
    }

    #[test]
    fn builds_data_object() {
        let d = std::env::temp_dir().join(format!("fe-dnd-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), b"x").unwrap();
        crate::shell::ensure_com();
        assert!(data_object(&[d.join("a.txt")]).is_ok());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn deferred_data_object_answers_query_before_extraction_and_resolves_on_get_data() {
        use std::sync::mpsc;
        use windows::Win32::Foundation::S_OK;
        use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

        let (tx, rx) = mpsc::channel::<()>();
        let want = vec![PathBuf::from(r"C:\temp\from-zip\hello.txt")];
        let want_clone = want.clone();
        let handle = std::thread::spawn(move || {
            let _ = rx.recv();
            Ok(want_clone)
        });
        let resolved = std::sync::Arc::new(std::sync::OnceLock::new());
        let obj = deferred_data_object(handle, resolved.clone());

        let fmt = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        assert_eq!(unsafe { obj.QueryGetData(&fmt) }, S_OK);
        assert!(
            resolved.get().is_none(),
            "QueryGetData must not block on extraction"
        );

        let en = unsafe {
            obj.EnumFormatEtc(windows::Win32::System::Com::DATADIR_GET.0 as u32)
        }
        .expect("formats are listed");
        let mut listed = [FORMATETC::default(); 4];
        let mut got = 0u32;
        let _ = unsafe { en.Next(&mut listed, Some(&mut got)) };
        assert_eq!(got, 2);
        assert_eq!(listed[0].cfFormat, CF_HDROP.0);
        assert!(
            resolved.get().is_none(),
            "EnumFormatEtc must not block on extraction"
        );

        tx.send(()).unwrap();
        let mut medium = unsafe { obj.GetData(&fmt) }.unwrap();
        let hdrop = HDROP(unsafe { medium.u.hGlobal }.0);
        let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
        assert_eq!(count, 1);
        let mut buf = vec![0u16; 260];
        let len = unsafe { DragQueryFileW(hdrop, 0, Some(&mut buf)) } as usize;
        assert_eq!(
            PathBuf::from(String::from_utf16_lossy(&buf[..len])),
            want[0]
        );
        unsafe { ReleaseStgMedium(&mut medium) };
        assert!(
            copy_only_at(&want, Instant::now()),
            "extracted paths are marked copy-only"
        );
    }
}
