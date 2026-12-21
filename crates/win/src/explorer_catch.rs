//! Optional WinEvent hook that intercepts hardcoded `explorer.exe /select,"<file>"` launches
//! (e.g. from download managers or apps that bypass `Folder\shell\open`), reads their folder and
//! selection via `IShellWindows`, closes the Explorer window, and opens the place in
//! `file-explorer-re`. Off by default.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    IDataObject, IDispatch, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Shell::{
    IFolderView, IPersistFolder2, IShellBrowser, IShellItemArray, IShellView, IShellWindows,
    SHCreateShellItemArrayFromDataObject, SHGetNameFromIDList, SID_STopLevelBrowser,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SVGIO_SELECTION, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_SHOW, FindWindowExW, GA_ROOT, GetAncestor, GetClassNameW,
    GetMessageW, KillTimer, MSG, OBJID_WINDOW, PostMessageW, SW_HIDE, SW_SHOW, SetTimer,
    ShowWindow, TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_CLOSE,
    WM_TIMER,
};
use windows::core::{Interface, PCWSTR};

use crate::wide::wide;

/// Folder and optionally selected item read from a caught Explorer window.
/// `folder == None` indicates a bare Explorer default launch (Home / Quick Access / This PC),
/// letting the app use its own configured startup/home view or focus the current session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caught {
    pub folder: Option<PathBuf>,
    pub selected: Option<PathBuf>,
}

enum ExplorerPlace {
    NotReady,
    Elsewhere,
    Folder(Caught),
}

static ON: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static QUIET_UNTIL: AtomicU64 = AtomicU64::new(0);
static HANDLER: Mutex<Option<Box<dyn Fn(Caught) + Send>>> = Mutex::new(None);

const SETTLE: Duration = Duration::from_millis(600);
const GIVE_UP: Duration = Duration::from_secs(4);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Suppresses Explorer interception for `d` (used when we intentionally open Windows File Explorer).
pub fn quiet_for(d: Duration) {
    QUIET_UNTIL.store(now_ms() + d.as_millis() as u64, Ordering::Relaxed);
}

/// Enables or disables Explorer interception. On first enable, spawns the STA WinEvent hook thread.
pub fn set(on: bool, found: impl Fn(Caught) + Send + 'static) {
    ON.store(on, Ordering::Relaxed);
    if !on {
        return;
    }
    if let Ok(mut h) = HANDLER.lock() {
        *h = Some(Box::new(found));
    }
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::Builder::new()
        .name("fe-explorer-catch".into())
        .spawn(run)
        .ok();
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn child(parent: HWND, class: &str) -> Option<HWND> {
    let c = wide(std::ffi::OsStr::new(class));
    unsafe { FindWindowExW(Some(parent), None, PCWSTR(c.as_ptr()), PCWSTR::null()) }
        .ok()
        .filter(|h| !h.is_invalid())
}

fn browser_of(disp: &IDispatch) -> Option<IShellBrowser> {
    let sp: IServiceProvider = disp.cast().ok()?;
    unsafe { sp.QueryService::<IShellBrowser>(&SID_STopLevelBrowser) }.ok()
}

fn explorer_browser(windows: &IShellWindows, hwnd: HWND) -> Option<IShellBrowser> {
    let tab = child(hwnd, "ShellTabWindowClass");
    let count = unsafe { windows.Count() }.ok()?;
    let mut fallback = None;
    for i in 0..count {
        let Ok(disp) = (unsafe { windows.Item(&VARIANT::from(i)) }) else {
            continue;
        };
        let Some(b) = browser_of(&disp) else {
            continue;
        };
        let Ok(bh) = (unsafe { b.GetWindow() }) else {
            continue;
        };
        if Some(bh) == tab {
            return Some(b);
        }
        if bh == hwnd || unsafe { GetAncestor(bh, GA_ROOT) } == hwnd {
            fallback.get_or_insert(b);
        }
    }
    fallback
}

fn first_selected(view: &IShellView) -> Option<PathBuf> {
    let data: IDataObject = unsafe { view.GetItemObject(SVGIO_SELECTION) }.ok()?;
    let items: IShellItemArray = unsafe { SHCreateShellItemArrayFromDataObject(&data) }.ok()?;
    if unsafe { items.GetCount() }.ok()? == 0 {
        return None;
    }
    let item = unsafe { items.GetItemAt(0) }.ok()?;
    for sigdn in [SIGDN_FILESYSPATH, SIGDN_DESKTOPABSOLUTEPARSING] {
        if let Ok(p) = unsafe { item.GetDisplayName(sigdn) } {
            let s = unsafe { p.to_string() }.ok();
            unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
            if let Some(s) = s.filter(|s| !s.is_empty()) {
                return Some(PathBuf::from(s));
            }
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VirtualCatch {
    DefaultHome,
    Path(&'static str),
}

fn virtual_shell_place(parsing_name: &str) -> Option<VirtualCatch> {
    let lower = parsing_name.trim().to_ascii_lowercase();
    let norm = lower.strip_prefix("shell:").unwrap_or(&lower);
    match norm {
        // Windows 11 Home (CLSID_HomeFolder), Quick Access, and This PC (CLSID_MyComputer)
        "::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}"
        | "::{679f85cb-0220-4080-b29b-5540cc05aab6}"
        | "::{20d04fe0-3aea-1069-a2d8-08002b30309d}" => Some(VirtualCatch::DefaultHome),
        // Recycle Bin
        "::{645ff040-5081-101b-9f08-00aa002f954e}" => {
            Some(VirtualCatch::Path("shell:RecycleBinFolder"))
        }
        _ => None,
    }
}

fn pidl_name(
    pidl: *const windows::Win32::UI::Shell::Common::ITEMIDLIST,
    sigdn: windows::Win32::UI::Shell::SIGDN,
) -> Option<String> {
    let name = unsafe { SHGetNameFromIDList(pidl, sigdn) }.ok()?;
    let s = unsafe { name.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
    s.filter(|s| !s.is_empty())
}

fn explorer_place_now(hwnd: isize) -> ExplorerPlace {
    let read = || -> Option<(
        IShellView,
        *mut windows::Win32::UI::Shell::Common::ITEMIDLIST,
    )> {
        let windows: IShellWindows =
            unsafe { CoCreateInstance(&ShellWindows, None, CLSCTX_ALL) }.ok()?;
        let browser = explorer_browser(&windows, HWND(hwnd as *mut _))?;
        let view = unsafe { browser.QueryActiveShellView() }.ok()?;
        let fv: IFolderView = view.cast().ok()?;
        let pf: IPersistFolder2 = unsafe { fv.GetFolder() }.ok()?;
        let pidl = unsafe { pf.GetCurFolder() }.ok()?;
        Some((view, pidl))
    };
    let Some((view, pidl)) = read() else {
        return ExplorerPlace::NotReady;
    };
    let fs_path = pidl_name(pidl, SIGDN_FILESYSPATH);
    let parsing = if fs_path.is_none() {
        pidl_name(pidl, SIGDN_DESKTOPABSOLUTEPARSING)
    } else {
        None
    };
    unsafe { CoTaskMemFree(Some(pidl as *const _)) };

    if let Some(f) = fs_path {
        return ExplorerPlace::Folder(Caught {
            folder: Some(PathBuf::from(f)),
            selected: first_selected(&view),
        });
    }
    if let Some(p) = parsing {
        if let Some(virt) = virtual_shell_place(&p) {
            let folder = match virt {
                VirtualCatch::DefaultHome => None,
                VirtualCatch::Path(s) => Some(PathBuf::from(s)),
            };
            return ExplorerPlace::Folder(Caught {
                folder,
                selected: None,
            });
        }
        log::debug!("explorer catch: leaving non-folder shell place {p:?}");
    }
    ExplorerPlace::Elsewhere
}

thread_local! {
    static SEEN: std::cell::RefCell<HashSet<isize>> = std::cell::RefCell::new(HashSet::new());
    static WAITING: std::cell::RefCell<Vec<(isize, Instant)>> = const { std::cell::RefCell::new(Vec::new()) };
}

unsafe extern "system" fn on_show(
    _: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _: u32,
    _: u32,
) {
    if id_object != OBJID_WINDOW.0
        || id_child != 0
        || hwnd.is_invalid()
        || !ON.load(Ordering::Relaxed)
    {
        return;
    }
    if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd || class_of(hwnd) != "CabinetWClass" {
        return;
    }
    let key = hwnd.0 as isize;
    if !SEEN.with(|s| s.borrow_mut().insert(key)) {
        return;
    }
    if now_ms() < QUIET_UNTIL.load(Ordering::Relaxed) {
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    WAITING.with(|w| w.borrow_mut().push((key, Instant::now())));
}

fn give_back(key: isize) {
    unsafe {
        let _ = ShowWindow(HWND(key as *mut _), SW_SHOW);
    }
}

fn run() {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(on_show),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if hook.is_invalid() {
        log::warn!("explorer catch: SetWinEventHook failed");
        return;
    }
    let timer = unsafe { SetTimer(None, 0, 200, None) };
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        if msg.message == WM_TIMER {
            look_at_waiting();
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = unsafe { KillTimer(None, timer) };
}

fn look_at_waiting() {
    let due: Vec<(isize, Instant)> = WAITING.with(|w| {
        w.borrow()
            .iter()
            .copied()
            .filter(|(_, t)| t.elapsed() >= SETTLE)
            .collect()
    });
    for (key, first) in due {
        if !ON.load(Ordering::Relaxed) {
            for (k, _) in WAITING.with(|w| std::mem::take(&mut *w.borrow_mut())) {
                give_back(k);
            }
            return;
        }
        let hwnd = HWND(key as *mut _);
        let done = match explorer_place_now(key) {
            ExplorerPlace::Folder(c) => {
                let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                log::info!("explorer catch: took over {:?}", c.folder);
                if let Ok(h) = HANDLER.lock()
                    && let Some(f) = h.as_ref()
                {
                    f(c);
                }
                true
            }
            ExplorerPlace::Elsewhere => {
                give_back(key);
                true
            }
            ExplorerPlace::NotReady => {
                let over = first.elapsed() >= GIVE_UP;
                if over {
                    give_back(key);
                }
                over
            }
        };
        if done {
            WAITING.with(|w| w.borrow_mut().retain(|(k, _)| *k != key));
        }
    }
}

/// Command-line representation for a caught Explorer location.
pub fn args_for(c: &Caught) -> Vec<std::ffi::OsString> {
    let Some(folder) = c.folder.as_ref() else {
        return Vec::new();
    };
    match &c.selected {
        Some(item) if item.parent() == Some(folder.as_path()) => {
            let mut a = std::ffi::OsString::from("/select,");
            a.push(item.as_os_str());
            vec![a]
        }
        _ => vec![folder.clone().into_os_string()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_for_selected_or_folder() {
        let c = |f: Option<&str>, s: Option<&str>| Caught {
            folder: f.map(PathBuf::from),
            selected: s.map(PathBuf::from),
        };
        assert_eq!(
            args_for(&c(Some(r"C:\Downloads"), Some(r"C:\Downloads\a.zip"))),
            vec![std::ffi::OsString::from(r"/select,C:\Downloads\a.zip")]
        );
        assert_eq!(
            args_for(&c(Some(r"C:\Downloads"), None)),
            vec![std::ffi::OsString::from(r"C:\Downloads")]
        );
        assert_eq!(
            args_for(&c(Some(r"C:\Downloads"), Some(r"D:\x\a.zip"))),
            vec![std::ffi::OsString::from(r"C:\Downloads")]
        );
        assert!(args_for(&c(None, None)).is_empty());
    }

    #[test]
    fn maps_bare_explorer_virtual_clsids() {
        assert_eq!(
            virtual_shell_place("::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}"),
            Some(VirtualCatch::DefaultHome)
        );
        assert_eq!(
            virtual_shell_place("shell:::{20d04fe0-3aea-1069-a2d8-08002b30309d}"),
            Some(VirtualCatch::DefaultHome)
        );
        assert_eq!(
            virtual_shell_place("::{679f85cb-0220-4080-b29b-5540cc05aab6}"),
            Some(VirtualCatch::DefaultHome)
        );
        assert_eq!(
            virtual_shell_place("::{645FF040-5081-101B-9F08-00AA002F954E}"),
            Some(VirtualCatch::Path("shell:RecycleBinFolder"))
        );
        assert_eq!(
            virtual_shell_place("::{26EE0668-A00A-44D7-9371-BEB064C98683}"),
            None
        );
    }
}
