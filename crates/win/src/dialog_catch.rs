//! Out-of-process `#32770` Open dialog fallback catcher.
//!
//! Complements `fileshelf_dialog.dll` (HKCU 64-bit COM server) by catching standard Windows
//! File Open dialogs from apps that bypass COM registration: 32-bit (x86) apps, legacy
//! `GetOpenFileNameW` callers, and hardened/CIG processes that block third-party DLL loading.
//!
//! Uses `SetWinEventHook(EVENT_OBJECT_SHOW)` with `SendMessageTimeoutW` hang protection, hides
//! the native `#32770` dialog while Fileshelf's picker runs, keeps a tiny `--recover-dialog`
//! child watching stdin so a crash always un-hides the native dialog, and writes the chosen path
//! back into the hidden dialog's filename box + clicks `IDOK`.

use std::cell::Cell;
use std::ffi::c_void;
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TryRecvError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_QUERY, TokenElevation, TokenIsAppContainer,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, OpenProcess, OpenProcessToken,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Videos, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_CLICK, DispatchMessageW, EVENT_OBJECT_SHOW, FindWindowExW, GW_OWNER, GetClassNameW,
    GetDlgItem, GetMessageW, GetPropW, GetWindow, GetWindowTextW, GetWindowThreadProcessId,
    IDCANCEL, IDOK, IsWindow, IsWindowVisible, MSG, OBJID_WINDOW, PM_NOREMOVE, PM_REMOVE,
    PeekMessageW, PostThreadMessageW, RemovePropW, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    SMTO_ERRORONEXIT, SW_HIDE, SW_SHOWNORMAL, SendMessageTimeoutW, SetPropW, ShowWindowAsync,
    TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_COMMAND,
    WM_GETTEXT, WM_GETTEXTLENGTH, WM_SETTEXT,
};
use windows::core::{GUID, PCWSTR, PWSTR, w};

/// CLI flag for the tiny crash-recovery child process that restores any hidden native dialog
/// if the main Fileshelf process exits unexpectedly.
pub const RECOVER_ARG: &str = "--recover-dialog";

const CHECK: u32 = WM_APP + 3;
const RESTORE_EVENT_TIMEOUT: Duration = Duration::from_secs(2);
const MARK: PCWSTR = w!("Fileshelf.HiddenOpen");
const DIRECT_PROP: PCWSTR = w!("Fileshelf.DirectPicker");

/// Information extracted from a caught native `#32770` File Open dialog.
#[derive(Clone, Debug)]
pub struct CaughtDialog {
    pub host_hwnd: isize,
    pub owner_hwnd: isize,
    pub folder: PathBuf,
    pub filters: Vec<(String, String)>,
    pub app: String,
    pub title: String,
}

/// Reply sent by Fileshelf's picker back to the WinEvent thread handling the hidden `#32770` host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogReply {
    File(PathBuf),
    Cancel,
    Windows,
}

type Handler = Box<dyn Fn(CaughtDialog, SyncSender<DialogReply>) + Send>;

static ON: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static HANDLER: Mutex<Option<Handler>> = Mutex::new(None);

thread_local! {
    static ACTIVE: Cell<(isize, u8)> = const { Cell::new((0, 0)) };
}

/// Enables or disables the out-of-process `#32770` Open dialog fallback catcher.
pub fn set(on: bool, handler: impl Fn(CaughtDialog, SyncSender<DialogReply>) + Send + 'static) {
    ON.store(on, Ordering::Relaxed);
    if !on {
        return;
    }
    if let Ok(mut h) = HANDLER.lock() {
        *h = Some(Box::new(handler));
    }
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("fe-dialog-catch".into())
        .spawn(run_hook_thread);
}

/// Entry point for `fileshelf.exe --recover-dialog <parent_pid>`.
/// Sleeps on stdin and restores the last marked `#32770` window if the parent exits unexpectedly.
pub fn recover_main(token: usize) -> i32 {
    // Immediately touch the Win32 message queue so Windows clears the IDC_APPSTARTING
    // background-loading cursor for this GUI-subsystem helper process.
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    if token == 0 {
        return 0;
    }
    let mut pipe = std::io::stdin().lock();
    let mut bytes = [0u8; std::mem::size_of::<usize>()];
    let mut last: usize = 0;
    while pipe.read_exact(&mut bytes).is_ok() {
        last = usize::from_ne_bytes(bytes);
    }
    if last != 0 {
        unsafe {
            restore(HWND(last as *mut c_void), HANDLE(token as *mut c_void));
        }
    }
    0
}

unsafe fn class_is(h: HWND, expected: &str) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    if n <= 0 {
        return false;
    }
    buf[..n as usize]
        .iter()
        .copied()
        .eq(expected.encode_utf16())
}

unsafe fn message(h: HWND, msg: u32, wp: usize, lp: isize) -> Option<usize> {
    let mut value: usize = 0;
    let res = unsafe {
        SendMessageTimeoutW(
            h,
            msg,
            WPARAM(wp),
            LPARAM(lp),
            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
            80,
            Some(&mut value),
        )
    };
    (res.0 != 0).then_some(value)
}

unsafe fn label(h: HWND) -> Option<String> {
    let mut buf = [0u16; 1024];
    let cached = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
    let n = if cached > 0 {
        cached
    } else {
        unsafe { message(h, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize)? }
    };
    if n >= buf.len().saturating_sub(1) {
        return None;
    }
    String::from_utf16(&buf[..n]).ok()
}

fn open_button(label: &str) -> bool {
    matches!(
        label.replace('&', "").trim(),
        "Open"
            | "Открыть"
            | "Öffnen"
            | "Ouvrir"
            | "Abrir"
            | "Aç"
            | "Otevřít"
            | "開く"
            | "開く(O)"
            | "打开"
            | "打开(O)"
            | "開啟"
            | "開啟(O)"
            | "열기"
            | "열기(O)"
    )
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let ptr = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).ok()?;
        let s = ptr.to_string().ok();
        CoTaskMemFree(Some(ptr.0 as *const c_void));
        s.filter(|p| !p.is_empty()).map(PathBuf::from)
    }
}

/// Resolves a bare known-folder or profile display name from the Explorer breadcrumb bar
/// (e.g. `"Downloads"` or `"re"` when Chromium/Vivaldi opens at `%USERPROFILE%`).
pub fn named_folder(label: &str) -> Option<PathBuf> {
    if label.is_empty() || label.contains(['\\', '/', ':']) {
        return None;
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from)
        && profile
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(label))
    {
        return Some(profile);
    }
    [
        ("Desktop", FOLDERID_Desktop),
        ("Downloads", FOLDERID_Downloads),
        ("Documents", FOLDERID_Documents),
        ("Pictures", FOLDERID_Pictures),
        ("Music", FOLDERID_Music),
        ("Videos", FOLDERID_Videos),
    ]
    .iter()
    .find(|(name, _)| name.eq_ignore_ascii_case(label))
    .and_then(|(_, id)| known_folder(id))
}

fn directory(address: &str) -> Option<PathBuf> {
    let p = address.split_once(": ").map_or(address, |(_, s)| s).trim();
    if p.as_bytes().get(1) == Some(&b':') {
        return Path::new(p).is_absolute().then(|| PathBuf::from(p));
    }
    named_folder(p).filter(|path| {
        path.is_absolute()
            && matches!(
                path.components().next(),
                Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
            )
    })
}

fn parse_filter(label: &str) -> Option<(String, String)> {
    let spec = label
        .rsplit_once('(')
        .and_then(|(_, s)| s.strip_suffix(')'))
        .unwrap_or(label);
    let spec = if label.eq_ignore_ascii_case("All files") {
        "*.*"
    } else {
        spec
    };
    if label.contains(['|', '\0'])
        || !spec
            .split(';')
            .all(|m| m.trim() == "*" || m.trim().starts_with("*."))
    {
        return None;
    }
    Some((label.to_string(), spec.to_string()))
}

unsafe fn desktop_app_and_name(pid: u32) -> Option<String> {
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let mut token = HANDLE::default();
    let token_ok = unsafe { OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token).is_ok() };
    let mut exe_name = String::new();
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
    } {
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        if let Some(name) = Path::new(&full).file_name().and_then(|n| n.to_str()) {
            exe_name = name.to_string();
        }
    }
    unsafe {
        let _ = CloseHandle(proc_handle);
    }
    if !token_ok {
        return None;
    }
    let allowed = [TokenElevation, TokenIsAppContainer].iter().all(|&kind| {
        let mut value = 0u32;
        let mut size = 0u32;
        unsafe {
            GetTokenInformation(
                token,
                kind,
                Some(&mut value as *mut u32 as *mut c_void),
                4,
                &mut size,
            )
            .is_ok()
                && value == 0
        }
    });
    unsafe {
        let _ = CloseHandle(token);
    }
    allowed.then_some(exe_name)
}

#[derive(PartialEq, Eq)]
struct Dialog {
    pid: u32,
    thread: u32,
    owner: HWND,
    name: HWND,
    ok: HWND,
    path: PathBuf,
    filter: (String, String),
    app: String,
    title: String,
}

unsafe fn identify(h: HWND, initial: bool) -> Option<Dialog> {
    if unsafe { !class_is(h, "#32770") }
        || (initial && !unsafe { IsWindowVisible(h).as_bool() })
        || !unsafe { IsWindowEnabled(h).as_bool() }
    {
        return None;
    }
    let owner = unsafe { GetWindow(h, GW_OWNER) }.unwrap_or_default();
    if !owner.is_invalid() && !unsafe { GetPropW(owner, DIRECT_PROP) }.0.is_null() {
        return None;
    }
    let ok = unsafe { GetDlgItem(Some(h), IDOK.0) }.ok()?;
    let cancel = unsafe { GetDlgItem(Some(h), IDCANCEL.0) }.ok()?;
    let combo = unsafe { GetDlgItem(Some(h), 0x47c) }.ok()?;
    let types = unsafe { GetDlgItem(Some(h), 0x470) }.ok()?;
    if unsafe {
        !class_is(ok, "Button")
            || !class_is(combo, "ComboBoxEx32")
            || !class_is(types, "ComboBox")
            || !class_is(cancel, "Button")
    } {
        return None;
    }
    let mut pid = 0u32;
    let thread = unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return None;
    }
    let app = unsafe { desktop_app_and_name(pid)? };
    if !open_button(&unsafe { label(ok)? }) {
        return None;
    }
    let child = |parent: HWND, cls: PCWSTR| -> Option<HWND> {
        unsafe { FindWindowExW(Some(parent), None, cls, PCWSTR::null()) }
            .ok()
            .filter(|w| !w.is_invalid())
    };
    let inner = child(combo, w!("ComboBox"))?;
    let name = child(inner, w!("Edit"))?;
    if !unsafe { IsWindowEnabled(name).as_bool() }
        || (initial && !unsafe { IsWindowVisible(name).as_bool() })
        || unsafe { message(name, WM_GETTEXTLENGTH, 0, 0)? } != 0
    {
        return None;
    }
    let mut crumb = h;
    for cls in [
        w!("WorkerW"),
        w!("ReBarWindow32"),
        w!("Address Band Root"),
        w!("msctls_progress32"),
        w!("Breadcrumb Parent"),
        w!("ToolbarWindow32"),
    ] {
        crumb = child(crumb, cls)?;
    }
    let path = directory(&unsafe { label(crumb)? })?;
    let filter = parse_filter(&unsafe { label(types)? })?;
    let title = unsafe { label(h) }.unwrap_or_default();
    Some(Dialog {
        pid,
        thread,
        owner,
        name,
        ok,
        path,
        filter,
        app,
        title,
    })
}

unsafe fn restore(h: HWND, token: HANDLE) {
    if unsafe { GetPropW(h, MARK) } != token {
        return;
    }
    unsafe {
        let _ = ShowWindowAsync(h, SW_SHOWNORMAL);
        let _ = RemovePropW(h, MARK);
    }
}

#[derive(Default)]
struct Restored(Vec<(isize, Instant)>);

impl Restored {
    fn remember(&mut self, h: HWND) {
        self.remember_at(h.0 as isize, Instant::now());
    }

    fn remember_at(&mut self, h: isize, now: Instant) {
        self.0.retain(|(w, _)| *w != h);
        self.0.push((h, now + RESTORE_EVENT_TIMEOUT));
    }

    fn consume(&mut self, h: HWND) -> bool {
        self.consume_at(h.0 as isize, Instant::now())
    }

    fn consume_at(&mut self, h: isize, now: Instant) -> bool {
        self.0.retain(|(_, expires)| *expires > now);
        if let Some(i) = self.0.iter().position(|(w, _)| *w == h) {
            self.0.remove(i);
            true
        } else {
            false
        }
    }
}

struct Hidden(HWND, HANDLE);

impl Drop for Hidden {
    fn drop(&mut self) {
        ACTIVE.set((0, 0));
        unsafe {
            restore(self.0, self.1);
        }
    }
}

fn ensure_recover_child(reader: &mut Option<Child>) -> Option<&mut std::process::ChildStdin> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if reader.is_none() {
        let exe = std::env::current_exe().ok()?;
        let pid = unsafe { GetCurrentProcessId() };
        let child = Command::new(exe)
            .arg(RECOVER_ARG)
            .arg(pid.to_string())
            .stdin(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .ok()?;
        *reader = Some(child);
    }
    reader.as_mut().and_then(|c| c.stdin.as_mut())
}

unsafe fn present(h: HWND, reader: &mut Option<Child>, restored: &mut Restored) {
    let Some(dialog) = (unsafe { identify(h, true) }) else {
        return;
    };
    let token = HANDLE(unsafe { GetCurrentProcessId() } as usize as *mut c_void);
    if !unsafe { GetPropW(h, MARK) }.0.is_null() {
        return;
    }
    let Some(pipe) = ensure_recover_child(reader) else {
        return;
    };
    if pipe.write_all(&(h.0 as usize).to_ne_bytes()).is_err()
        || unsafe { SetPropW(h, MARK, Some(token)) }.is_err()
    {
        return;
    }
    let _hidden = Hidden(h, token);
    ACTIVE.set((h.0 as isize, 0));
    restored.remember(h);

    // Host initialization can re-show the native window on the first idle cycle.
    let start = Instant::now();
    while unsafe { IsWindowVisible(h).as_bool() } {
        if start.elapsed().as_millis() >= 350
            || unsafe { GetPropW(h, MARK) } != token
            || !unsafe { ShowWindowAsync(h, SW_HIDE).as_bool() }
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if unsafe { GetPropW(h, MARK) } != token {
        return;
    }

    let (reply_tx, reply_rx) = mpsc::sync_channel::<DialogReply>(1);
    let caught = CaughtDialog {
        host_hwnd: h.0 as isize,
        owner_hwnd: dialog.owner.0 as isize,
        folder: dialog.path.clone(),
        filters: vec![dialog.filter.clone()],
        app: dialog.app.clone(),
        title: dialog.title.clone(),
    };
    let dispatched = if let Ok(guard) = HANDLER.lock() {
        if let Some(handler) = guard.as_ref() {
            handler(caught, reply_tx);
            true
        } else {
            false
        }
    } else {
        false
    };
    if !dispatched {
        return;
    }

    // Pump messages while waiting for Fileshelf's picker so `shown` can re-hide idle re-shows.
    let result = loop {
        match reply_rx.try_recv() {
            Ok(reply) => break reply,
            Err(TryRecvError::Disconnected) => break DialogReply::Cancel,
            Err(TryRecvError::Empty) => {}
        }
        if !unsafe { IsWindow(Some(h)).as_bool() } || unsafe { GetPropW(h, MARK) } != token {
            return;
        }
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(12));
    };

    if result == DialogReply::Windows
        || unsafe { GetPropW(h, MARK) } != token
        || unsafe { identify(h, false) }.as_ref() != Some(&dialog)
    {
        return;
    }

    match result {
        DialogReply::File(path) => {
            let value: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let ok_now = unsafe { GetDlgItem(Some(h), IDOK.0) }.ok();
            let ok_thread = unsafe { GetWindowThreadProcessId(dialog.ok, None) };
            if unsafe { message(dialog.name, WM_SETTEXT, 0, value.as_ptr() as isize) } == Some(1)
                && unsafe { label(dialog.name) }.as_deref() == path.to_str()
                && ok_now == Some(dialog.ok)
                && ok_thread == dialog.thread
            {
                let _ = unsafe { message(dialog.ok, BM_CLICK, 0, 0) };
            }
        }
        DialogReply::Cancel => {
            let _ = unsafe { message(h, WM_COMMAND, IDCANCEL.0 as usize, 0) };
        }
        DialogReply::Windows => {}
    }
}

unsafe extern "system" fn shown(
    _: HWINEVENTHOOK,
    _: u32,
    h: HWND,
    obj: i32,
    id: i32,
    _: u32,
    _: u32,
) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    if obj == OBJID_WINDOW.0 && id == 0 && !h.is_invalid() && unsafe { class_is(h, "#32770") } {
        let (active, n) = ACTIVE.get();
        if active == h.0 as isize {
            let token = HANDLE(unsafe { GetCurrentProcessId() } as usize as *mut c_void);
            if n < 3
                && unsafe { IsWindowVisible(h).as_bool() }
                && unsafe { GetPropW(h, MARK) } == token
            {
                ACTIVE.set((active, n + 1));
                unsafe {
                    let _ = ShowWindowAsync(h, SW_HIDE);
                }
            }
            return;
        }
        unsafe {
            let _ = PostThreadMessageW(
                GetCurrentThreadId(),
                CHECK,
                WPARAM(h.0 as usize),
                LPARAM(0),
            );
        }
    }
}

fn run_hook_thread() {
    let hook = unsafe {
        SetWinEventHook(
            EVENT_OBJECT_SHOW,
            EVENT_OBJECT_SHOW,
            None,
            Some(shown),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if hook.is_invalid() {
        return;
    }

    let mut reader: Option<Child> = None;
    let mut restored = Restored::default();
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() } {
        if msg.hwnd.is_invalid() && msg.message == CHECK {
            if ON.load(Ordering::Relaxed) {
                let h = HWND(msg.wParam.0 as *mut c_void);
                if !restored.consume(h) {
                    unsafe {
                        present(h, &mut reader, &mut restored);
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

    unsafe {
        let _ = UnhookWinEvent(hook);
    }
    if let Some(mut child) = reader {
        drop(child.stdin.take());
        let _ = child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_profile_breadcrumb_is_a_local_folder() {
        let profile = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        let label = profile.file_name().unwrap().to_string_lossy();
        assert_eq!(directory(&format!("Address: {label}")), Some(profile));
        assert_eq!(
            directory("Address: Downloads"),
            directory("Address: DOWNLOADS")
        );
        for invalid in [
            "Address: Home",
            "Address: This PC",
            "Address: ..",
            "Address: D:foo",
            r"Address: Desktop\child",
            r"Address: \\server\share",
            "Address: ",
        ] {
            assert_eq!(directory(invalid), None);
        }
    }

    #[test]
    fn excludes_save_folder_and_unknown_filters() {
        assert!(open_button("&Open"));
        for label in ["Save", "Select Folder", "&Save", "OK", "Save and open"] {
            assert!(!open_button(label));
        }
        assert_eq!(directory(r"Address: D:\Work"), Some(PathBuf::from(r"D:\Work")));
        assert_eq!(
            parse_filter("Images (*.png;*.jpg)"),
            Some(("Images (*.png;*.jpg)".to_string(), "*.png;*.jpg".to_string()))
        );
        assert_eq!(parse_filter("Special files"), None);
    }

    #[test]
    fn restored_show_suppression_is_one_shot_and_expires() {
        let now = Instant::now();
        let mut restored = Restored::default();
        restored.remember_at(1, now);
        assert!(restored.consume_at(1, now + Duration::from_millis(1)));
        assert!(!restored.consume_at(1, now + Duration::from_millis(2)));
        restored.remember_at(2, now);
        assert!(!restored.consume_at(2, now + RESTORE_EVENT_TIMEOUT));
    }
}
