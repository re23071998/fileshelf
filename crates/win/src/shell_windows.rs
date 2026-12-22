//! Native `IShellWindows` registration so `SHOpenFolderAndSelectItems` ("Show in folder" from
//! browsers, chat apps, etc.) selects the file directly in an open Fileshelf window (or opens a
//! window via a resident stand-in for common folders like Downloads/Desktop) with zero Explorer
//! flash or settle delay.
//!
//! Runs on a dedicated STA COM thread with a Win32 message loop so incoming COM `SelectItem` calls
//! are serviced cleanly without blocking the GPUI UI thread. Registers both the canonical
//! `SHParseDisplayName` PIDL and the `SHGetDesktopFolder().ParseDisplayName` (trailing `\`) PIDL
//! so Chromium-based browsers match reliably.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, E_NOTIMPL, HWND, LPARAM, LRESULT, RECT, SHANDLE_PTR, VARIANT_BOOL,
    VARIANT_TRUE, WPARAM,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    DISPATCH_FLAGS, DISPPARAMS, EXCEPINFO, IBindCtx, IDispatch, IDispatch_Impl, IServiceProvider,
    IServiceProvider_Impl, IStream, ITypeInfo,
};
use windows::Win32::System::Ole::{
    IOleWindow_Impl, OLECMDEXECOPT, OLECMDF, OLECMDID, OLEMENUGROUPWIDTHS, READYSTATE,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Variant::{InitVariantFromBuffer, VARIANT};
use windows::Win32::UI::Controls::{LPFNSVADDPROPSHEETPAGE, TBBUTTON};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, FOLDERSETTINGS,
    ILCombine, ILFree, ILGetSize, IShellBrowser, IShellBrowser_Impl, IShellView, IShellView_Impl,
    IShellWindows, IWebBrowser_Impl, IWebBrowser2, IWebBrowser2_Impl, IWebBrowserApp_Impl,
    KF_FLAG_DONT_VERIFY, SHGetDesktopFolder, SHGetKnownFolderPath, SHGetNameFromIDList,
    SHParseDisplayName, SIGDN_FILESYSPATH, SWC_BROWSER, ShellWindows, _SVGIO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, TranslateMessage, WM_APP, WM_QUIT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP,
};
use windows::core::{
    BOOL, BSTR, GUID, HRESULT, Interface, PCWSTR, PWSTR, Ref, Result, implement, w,
};

const WAKE_MSG: u32 = WM_APP + 11;

enum Cmd {
    Register { hwnd: isize, dir: PathBuf },
    Update { hwnd: isize, dir: PathBuf },
    Unregister { hwnd: isize },
    Shutdown,
}

type SelectHandler = Arc<dyn Fn(Option<isize>, PathBuf) + Send + Sync>;

struct State {
    tid: u32,
    queue: Mutex<VecDeque<Cmd>>,
}

static STATE: OnceLock<Arc<State>> = OnceLock::new();

/// Starts the dedicated STA `IShellWindows` thread and registers resident stand-ins for common
/// user folders (Downloads, Desktop, Documents, Pictures).
/// `on_select(Some(hwnd), path)` fires when Windows matches a live registered window;
/// `on_select(None, path)` fires when Windows matches a resident stand-in.
pub fn init(on_select: impl Fn(Option<isize>, PathBuf) + Send + Sync + 'static) {
    if STATE.get().is_some() {
        return;
    }
    let handler: SelectHandler = Arc::new(on_select);
    let (tid_tx, tid_rx) = std::sync::mpsc::sync_channel::<u32>(1);
    let queue = Mutex::new(VecDeque::new());

    let _ = std::thread::Builder::new()
        .name("fe-shell-windows".into())
        .spawn(move || {
            let mut msg = MSG::default();
            unsafe {
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            }
            let tid = unsafe { GetCurrentThreadId() };
            let _ = tid_tx.send(tid);
            run_sta_thread(handler);
        });

    if let Ok(tid) = tid_rx.recv() {
        let _ = STATE.set(Arc::new(State { tid, queue }));
    }
}

fn post(cmd: Cmd) {
    let Some(state) = STATE.get() else {
        return;
    };
    if let Ok(mut q) = state.queue.lock() {
        q.push_back(cmd);
    }
    unsafe {
        let _ = PostThreadMessageW(state.tid, WAKE_MSG, WPARAM(0), LPARAM(0));
    }
}

/// Registers an open Fileshelf window `hwnd` showing filesystem directory `dir`.
pub fn register_window(hwnd: isize, dir: PathBuf) {
    if hwnd == 0 || !dir.is_dir() {
        return;
    }
    post(Cmd::Register { hwnd, dir });
}

/// Updates the folder associated with a registered Fileshelf window `hwnd`.
pub fn update_window(hwnd: isize, dir: PathBuf) {
    if hwnd == 0 || !dir.is_dir() {
        return;
    }
    post(Cmd::Update { hwnd, dir });
}

/// Revokes `IShellWindows` registrations for a closing Fileshelf window `hwnd`.
pub fn unregister_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    post(Cmd::Unregister { hwnd });
}

/// Revokes all `IShellWindows` registrations cleanly on shutdown.
pub fn shutdown() {
    post(Cmd::Shutdown);
}

fn nope<T>() -> Result<T> {
    Err(E_NOTIMPL.into())
}

fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

pub(crate) fn norm_dir_key(s: &str) -> String {
    let low = s.replace('/', "\\").to_ascii_lowercase();
    let trimmed = low.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        format!("{trimmed}\\")
    } else if trimmed.is_empty() && !low.is_empty() {
        "\\".into()
    } else {
        trimmed.to_string()
    }
}

fn pidl_variant(dir: &Path, desktop_pidl: bool) -> Option<VARIANT> {
    unsafe {
        let mut pidl = std::ptr::null_mut();
        if desktop_pidl {
            // Chromium parses folder names with a trailing separator through the desktop
            // IShellFolder, which can yield a different PIDL than SHParseDisplayName.
            let mut path = dir.to_path_buf();
            path.push("");
            let mut name = wide_os(path.as_os_str());
            SHGetDesktopFolder()
                .ok()?
                .ParseDisplayName(
                    HWND::default(),
                    None::<&IBindCtx>,
                    PWSTR(name.as_mut_ptr()),
                    None,
                    &mut pidl,
                    std::ptr::null_mut(),
                )
                .ok()?;
        } else {
            let name = wide_os(dir.as_os_str());
            SHParseDisplayName(PCWSTR(name.as_ptr()), None, &mut pidl, 0, None).ok()?;
        }
        let variant = InitVariantFromBuffer(pidl as *const c_void, ILGetSize(Some(pidl))).ok();
        CoTaskMemFree(Some(pidl as *const c_void));
        variant
    }
}

fn common_resident_dirs() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for id in [
        FOLDERID_Downloads,
        FOLDERID_Desktop,
        FOLDERID_Documents,
        FOLDERID_Pictures,
    ] {
        if let Ok(ptr) = unsafe { SHGetKnownFolderPath(&id, KF_FLAG_DONT_VERIFY, None) } {
            if let Ok(s) = unsafe { ptr.to_string() } {
                let p = PathBuf::from(s);
                if p.is_dir() && !out.iter().any(|existing: &PathBuf| existing.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
                    out.push(p);
                }
            }
            unsafe {
                CoTaskMemFree(Some(ptr.0 as *const c_void));
            }
        }
    }
    out
}

struct Entry {
    sw: IShellWindows,
    cookie: i32,
    desktop_pidl: bool,
    dir_slot: Arc<Mutex<String>>,
}

fn register_one(
    hwnd: isize,
    dir: &Path,
    resident: bool,
    desktop_pidl: bool,
    dir_slot: Arc<Mutex<String>>,
    on_select: SelectHandler,
) -> Result<Entry> {
    unsafe {
        let location = pidl_variant(dir, desktop_pidl).ok_or(E_INVALIDARG)?;
        let sw: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
        let me: IWebBrowser2 = Browser {
            hwnd,
            dir: Arc::clone(&dir_slot),
            resident,
            on_select,
        }
        .into();
        let cookie = sw.Register(&me.cast::<IDispatch>()?, hwnd as i32, SWC_BROWSER)?;
        if let Err(err) = sw.OnNavigate(cookie, &location) {
            let _ = sw.Revoke(cookie);
            return Err(err);
        }
        Ok(Entry {
            sw,
            cookie,
            desktop_pidl,
            dir_slot,
        })
    }
}

fn run_sta_thread(on_select: SelectHandler) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let mut resident_entries: Vec<Entry> = Vec::new();
    let mut live_entries: HashMap<isize, Vec<Entry>> = HashMap::new();

    // Register resident stand-ins for common folders on a hidden tool window.
    if let Ok(hidden) = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    } {
        for dir in common_resident_dirs() {
            let slot = Arc::new(Mutex::new(dir.to_string_lossy().into_owned()));
            for desktop_pidl in [false, true] {
                if let Ok(entry) = register_one(
                    hidden.0 as isize,
                    &dir,
                    true,
                    desktop_pidl,
                    Arc::clone(&slot),
                    Arc::clone(&on_select),
                ) {
                    resident_entries.push(entry);
                }
            }
        }
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() } {
        if msg.message == WAKE_MSG {
            let mut cmds = Vec::new();
            if let Some(state) = STATE.get()
                && let Ok(mut q) = state.queue.lock()
            {
                cmds.extend(q.drain(..));
            }
            for cmd in cmds {
                match cmd {
                    Cmd::Register { hwnd, dir } => {
                        if let Some(old) = live_entries.remove(&hwnd) {
                            for e in old {
                                unsafe {
                                    let _ = e.sw.Revoke(e.cookie);
                                }
                            }
                        }
                        let slot = Arc::new(Mutex::new(dir.to_string_lossy().into_owned()));
                        let mut regs = Vec::new();
                        for desktop_pidl in [false, true] {
                            if let Ok(entry) = register_one(
                                hwnd,
                                &dir,
                                false,
                                desktop_pidl,
                                Arc::clone(&slot),
                                Arc::clone(&on_select),
                            ) {
                                regs.push(entry);
                            }
                        }
                        if !regs.is_empty() {
                            live_entries.insert(hwnd, regs);
                        }
                    }
                    Cmd::Update { hwnd, dir } => {
                        if let Some(regs) = live_entries.get(&hwnd) {
                            let dir_str = dir.to_string_lossy().into_owned();
                            for e in regs {
                                if let Ok(mut guard) = e.dir_slot.lock() {
                                    *guard = dir_str.clone();
                                }
                                if let Some(location) = pidl_variant(&dir, e.desktop_pidl) {
                                    unsafe {
                                        let _ = e.sw.OnNavigate(e.cookie, &location);
                                    }
                                }
                            }
                        } else {
                            let slot = Arc::new(Mutex::new(dir.to_string_lossy().into_owned()));
                            let mut regs = Vec::new();
                            for desktop_pidl in [false, true] {
                                if let Ok(entry) = register_one(
                                    hwnd,
                                    &dir,
                                    false,
                                    desktop_pidl,
                                    Arc::clone(&slot),
                                    Arc::clone(&on_select),
                                ) {
                                    regs.push(entry);
                                }
                            }
                            if !regs.is_empty() {
                                live_entries.insert(hwnd, regs);
                            }
                        }
                    }
                    Cmd::Unregister { hwnd } => {
                        if let Some(old) = live_entries.remove(&hwnd) {
                            for e in old {
                                unsafe {
                                    let _ = e.sw.Revoke(e.cookie);
                                }
                            }
                        }
                    }
                    Cmd::Shutdown => {
                        for (_, regs) in live_entries.drain() {
                            for e in regs {
                                unsafe {
                                    let _ = e.sw.Revoke(e.cookie);
                                }
                            }
                        }
                        for e in resident_entries.drain(..) {
                            unsafe {
                                let _ = e.sw.Revoke(e.cookie);
                            }
                        }
                        unsafe {
                            let _ = PostThreadMessageW(
                                GetCurrentThreadId(),
                                WM_QUIT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                }
            }
        } else {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    for (_, regs) in live_entries.drain() {
        for e in regs {
            unsafe {
                let _ = e.sw.Revoke(e.cookie);
            }
        }
    }
    for e in resident_entries.drain(..) {
        unsafe {
            let _ = e.sw.Revoke(e.cookie);
        }
    }
}

fn dir_url(dir: &Arc<Mutex<String>>) -> String {
    let s = dir.lock().map(|g| g.clone()).unwrap_or_default();
    format!("file:///{}", s.replace('\\', "/"))
}

#[implement(IWebBrowser2, IServiceProvider)]
struct Browser {
    hwnd: isize,
    dir: Arc<Mutex<String>>,
    resident: bool,
    on_select: SelectHandler,
}

impl IServiceProvider_Impl for Browser_Impl {
    fn QueryService(
        &self,
        _svc: *const GUID,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        if unsafe { *riid == IShellBrowser::IID } {
            let sb: IShellBrowser = ShellBrowser {
                hwnd: self.hwnd,
                dir: Arc::clone(&self.dir),
                resident: self.resident,
                on_select: Arc::clone(&self.on_select),
            }
            .into();
            return unsafe { sb.query(&*riid, out).ok() };
        }
        let v: IShellView = View {
            hwnd: self.hwnd,
            dir: Arc::clone(&self.dir),
            resident: self.resident,
            on_select: Arc::clone(&self.on_select),
        }
        .into();
        unsafe { v.query(&*riid, out).ok() }
    }
}

impl IDispatch_Impl for Browser_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> {
        nope()
    }
    fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> Result<()> {
        nope()
    }
    fn Invoke(
        &self,
        _: i32,
        _: *const GUID,
        _: u32,
        _: DISPATCH_FLAGS,
        _: *const DISPPARAMS,
        _: *mut VARIANT,
        _: *mut EXCEPINFO,
        _: *mut u32,
    ) -> Result<()> {
        nope()
    }
}

#[implement(IShellBrowser)]
struct ShellBrowser {
    hwnd: isize,
    dir: Arc<Mutex<String>>,
    resident: bool,
    on_select: SelectHandler,
}

impl IOleWindow_Impl for ShellBrowser_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(HWND(self.hwnd as *mut c_void))
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

impl IShellBrowser_Impl for ShellBrowser_Impl {
    fn InsertMenusSB(&self, _: windows::Win32::UI::WindowsAndMessaging::HMENU, _: *mut OLEMENUGROUPWIDTHS) -> Result<()> {
        nope()
    }
    fn SetMenuSB(&self, _: windows::Win32::UI::WindowsAndMessaging::HMENU, _: isize, _: HWND) -> Result<()> {
        Ok(())
    }
    fn RemoveMenusSB(&self, _: windows::Win32::UI::WindowsAndMessaging::HMENU) -> Result<()> {
        Ok(())
    }
    fn SetStatusTextSB(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn EnableModelessSB(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn TranslateAcceleratorSB(&self, _: *const MSG, _: u16) -> Result<()> {
        nope()
    }
    fn BrowseObject(&self, _: *const ITEMIDLIST, _: u32) -> Result<()> {
        nope()
    }
    fn GetViewStateStream(&self, _: u32) -> Result<IStream> {
        nope()
    }
    fn GetControlWindow(&self, _: u32) -> Result<HWND> {
        nope()
    }
    fn SendControlMsg(&self, _: u32, _: u32, _: WPARAM, _: LPARAM, _: *mut LRESULT) -> Result<()> {
        nope()
    }
    fn QueryActiveShellView(&self) -> Result<IShellView> {
        Ok(View {
            hwnd: self.hwnd,
            dir: Arc::clone(&self.dir),
            resident: self.resident,
            on_select: Arc::clone(&self.on_select),
        }
        .into())
    }
    fn OnViewWindowActive(&self, _: Ref<'_, IShellView>) -> Result<()> {
        Ok(())
    }
    fn SetToolbarItems(&self, _: *const TBBUTTON, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
}

#[implement(IDispatch, IServiceProvider)]
struct Doc {
    hwnd: isize,
    dir: Arc<Mutex<String>>,
    resident: bool,
    on_select: SelectHandler,
}

impl IDispatch_Impl for Doc_Impl {
    fn GetTypeInfoCount(&self) -> Result<u32> {
        Ok(0)
    }
    fn GetTypeInfo(&self, _: u32, _: u32) -> Result<ITypeInfo> {
        nope()
    }
    fn GetIDsOfNames(&self, _: *const GUID, _: *const PCWSTR, _: u32, _: u32, _: *mut i32) -> Result<()> {
        nope()
    }
    fn Invoke(
        &self,
        _: i32,
        _: *const GUID,
        _: u32,
        _: DISPATCH_FLAGS,
        _: *const DISPPARAMS,
        _: *mut VARIANT,
        _: *mut EXCEPINFO,
        _: *mut u32,
    ) -> Result<()> {
        nope()
    }
}

impl IServiceProvider_Impl for Doc_Impl {
    fn QueryService(
        &self,
        _svc: *const GUID,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> Result<()> {
        let v: IShellView = View {
            hwnd: self.hwnd,
            dir: Arc::clone(&self.dir),
            resident: self.resident,
            on_select: Arc::clone(&self.on_select),
        }
        .into();
        unsafe { v.query(&*riid, out).ok() }
    }
}

#[implement(IShellView)]
struct View {
    hwnd: isize,
    dir: Arc<Mutex<String>>,
    resident: bool,
    on_select: SelectHandler,
}

impl IOleWindow_Impl for View_Impl {
    fn GetWindow(&self) -> Result<HWND> {
        Ok(HWND(self.hwnd as *mut c_void))
    }
    fn ContextSensitiveHelp(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

impl IShellView_Impl for View_Impl {
    fn TranslateAccelerator(&self, _: *const MSG) -> HRESULT {
        E_NOTIMPL
    }
    fn EnableModeless(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn UIActivate(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn Refresh(&self) -> Result<()> {
        Ok(())
    }
    fn CreateViewWindow(
        &self,
        _: Ref<'_, IShellView>,
        _: *const FOLDERSETTINGS,
        _: Ref<'_, IShellBrowser>,
        _: *const RECT,
    ) -> Result<HWND> {
        nope()
    }
    fn DestroyViewWindow(&self) -> Result<()> {
        Ok(())
    }
    fn GetCurrentInfo(&self) -> Result<FOLDERSETTINGS> {
        nope()
    }
    fn AddPropertySheetPages(&self, _: u32, _: LPFNSVADDPROPSHEETPAGE, _: LPARAM) -> Result<()> {
        nope()
    }
    fn SaveViewState(&self) -> Result<()> {
        Ok(())
    }
    fn SelectItem(&self, pidl: *const ITEMIDLIST, _flags: u32) -> Result<()> {
        let dir = self.dir.lock().map(|g| g.clone()).unwrap_or_default();
        let path = item_path(pidl, &dir).ok_or(E_FAIL)?;
        let target_hwnd = (!self.resident).then_some(self.hwnd);
        (self.on_select)(target_hwnd, path);
        Ok(())
    }
    fn GetItemObject(&self, _: &_SVGIO, _: *const GUID, _: *mut *mut c_void) -> Result<()> {
        nope()
    }
}

fn item_path(pidl: *const ITEMIDLIST, dir: &str) -> Option<PathBuf> {
    let name = |p: *const ITEMIDLIST| unsafe {
        let s = SHGetNameFromIDList(p, SIGDN_FILESYSPATH).ok()?;
        let r = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as *const c_void));
        r.map(PathBuf::from)
    };
    let dir_key = norm_dir_key(dir);
    if let Some(abs) = name(pidl)
        && abs
            .parent()
            .is_some_and(|d| norm_dir_key(&d.to_string_lossy()) == dir_key)
    {
        return Some(abs);
    }
    let w = wide_os(std::ffi::OsStr::new(dir));
    let joined = unsafe {
        let mut base = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut base, 0, None)
            .ok()
            .and_then(|_| {
                let abs = ILCombine(Some(base), Some(pidl));
                let p = name(abs);
                ILFree(Some(abs));
                CoTaskMemFree(Some(base as *const c_void));
                p
            })
    };
    joined
        .filter(|p| {
            p.parent()
                .is_some_and(|d| norm_dir_key(&d.to_string_lossy()) == dir_key)
                || p.exists()
        })
        .or_else(|| name(pidl))
}

impl IWebBrowser_Impl for Browser_Impl {
    fn GoBack(&self) -> Result<()> {
        nope()
    }
    fn GoForward(&self) -> Result<()> {
        nope()
    }
    fn GoHome(&self) -> Result<()> {
        nope()
    }
    fn GoSearch(&self) -> Result<()> {
        nope()
    }
    fn Navigate(
        &self,
        _: &BSTR,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
    ) -> Result<()> {
        nope()
    }
    fn Refresh(&self) -> Result<()> {
        nope()
    }
    fn Refresh2(&self, _: *const VARIANT) -> Result<()> {
        nope()
    }
    fn Stop(&self) -> Result<()> {
        nope()
    }
    fn Application(&self) -> Result<IDispatch> {
        nope()
    }
    fn Parent(&self) -> Result<IDispatch> {
        nope()
    }
    fn Container(&self) -> Result<IDispatch> {
        nope()
    }
    fn Document(&self) -> Result<IDispatch> {
        Ok(Doc {
            hwnd: self.hwnd,
            dir: Arc::clone(&self.dir),
            resident: self.resident,
            on_select: Arc::clone(&self.on_select),
        }
        .into())
    }
    fn TopLevelContainer(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn Type(&self) -> Result<BSTR> {
        nope()
    }
    fn Left(&self) -> Result<i32> {
        nope()
    }
    fn SetLeft(&self, _: i32) -> Result<()> {
        nope()
    }
    fn Top(&self) -> Result<i32> {
        nope()
    }
    fn SetTop(&self, _: i32) -> Result<()> {
        nope()
    }
    fn Width(&self) -> Result<i32> {
        nope()
    }
    fn SetWidth(&self, _: i32) -> Result<()> {
        nope()
    }
    fn Height(&self) -> Result<i32> {
        nope()
    }
    fn SetHeight(&self, _: i32) -> Result<()> {
        nope()
    }
    fn LocationName(&self) -> Result<BSTR> {
        Ok(BSTR::from(dir_url(&self.dir)))
    }
    fn LocationURL(&self) -> Result<BSTR> {
        Ok(BSTR::from(dir_url(&self.dir)))
    }
    fn Busy(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
}

impl IWebBrowserApp_Impl for Browser_Impl {
    fn Quit(&self) -> Result<()> {
        nope()
    }
    fn ClientToWindow(&self, _: *mut i32, _: *mut i32) -> Result<()> {
        nope()
    }
    fn PutProperty(&self, _: &BSTR, _: &VARIANT) -> Result<()> {
        nope()
    }
    fn GetProperty(&self, _: &BSTR) -> Result<VARIANT> {
        nope()
    }
    fn Name(&self) -> Result<BSTR> {
        nope()
    }
    fn HWND(&self) -> Result<SHANDLE_PTR> {
        Ok(SHANDLE_PTR(self.hwnd))
    }
    fn FullName(&self) -> Result<BSTR> {
        nope()
    }
    fn Path(&self) -> Result<BSTR> {
        nope()
    }
    fn Visible(&self) -> Result<VARIANT_BOOL> {
        Ok(VARIANT_TRUE)
    }
    fn SetVisible(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
    fn StatusBar(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetStatusBar(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
    fn StatusText(&self) -> Result<BSTR> {
        nope()
    }
    fn SetStatusText(&self, _: &BSTR) -> Result<()> {
        nope()
    }
    fn ToolBar(&self) -> Result<i32> {
        nope()
    }
    fn SetToolBar(&self, _: i32) -> Result<()> {
        nope()
    }
    fn MenuBar(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetMenuBar(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
    fn FullScreen(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetFullScreen(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
}

impl IWebBrowser2_Impl for Browser_Impl {
    fn Navigate2(
        &self,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
        _: *const VARIANT,
    ) -> Result<()> {
        nope()
    }
    fn QueryStatusWB(&self, _: OLECMDID) -> Result<OLECMDF> {
        nope()
    }
    fn ExecWB(&self, _: OLECMDID, _: OLECMDEXECOPT, _: *const VARIANT, _: *mut VARIANT) -> Result<()> {
        nope()
    }
    fn ShowBrowserBar(&self, _: *const VARIANT, _: *const VARIANT, _: *const VARIANT) -> Result<()> {
        nope()
    }
    fn ReadyState(&self) -> Result<READYSTATE> {
        nope()
    }
    fn Offline(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetOffline(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
    fn Silent(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetSilent(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
    fn RegisterAsBrowser(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetRegisterAsBrowser(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
    fn RegisterAsDropTarget(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetRegisterAsDropTarget(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
    fn TheaterMode(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetTheaterMode(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
    fn AddressBar(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetAddressBar(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
    fn Resizable(&self) -> Result<VARIANT_BOOL> {
        nope()
    }
    fn SetResizable(&self, _: VARIANT_BOOL) -> Result<()> {
        nope()
    }
}

#[cfg(test)]
mod tests {
    use super::norm_dir_key;

    #[test]
    fn dir_keys_ignore_trailing_slashes_except_drive_root() {
        assert_eq!(norm_dir_key(r"C:\"), r"c:\");
        assert_eq!(norm_dir_key(r"c:/"), r"c:\");
        assert_eq!(norm_dir_key(r"D:\Games\"), r"d:\games");
        assert_eq!(norm_dir_key(r"d:/games"), r"d:\games");
    }
}
