//! Dedicated OLE Single-Threaded Apartment (STA) worker lanes with hidden message-pumping owner
//! windows. Shell calls, clipboard access, OLE drags, preview handlers, and menu sessions each run
//! on isolated STA lanes so a slow or hung third-party shell extension cannot block unrelated work
//! or the GPUI UI thread.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PostMessageW,
    RegisterClassW, TranslateMessage, WM_APP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::w;

type Job = Box<dyn FnOnce(HWND) + Send>;

struct ShellThread {
    hwnd: isize,
    queue: Mutex<VecDeque<Job>>,
    busy_since: Mutex<Option<Instant>>,
}

thread_local! {
    static ON_SHELL_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Optional window-message hook installed while an `IContextMenu2`/`IContextMenu3` session runs.
    #[allow(clippy::type_complexity)]
    pub(crate) static MENU_HOOK: std::cell::RefCell<Option<Box<dyn Fn(u32, WPARAM, LPARAM) -> Option<LRESULT>>>> =
        const { std::cell::RefCell::new(None) };
}

static THREAD: OnceLock<ShellThread> = OnceLock::new();
static DRAG_THREAD: OnceLock<ShellThread> = OnceLock::new();
static PREVIEW_THREAD: OnceLock<ShellThread> = OnceLock::new();
static CLIPBOARD_THREAD: OnceLock<ShellThread> = OnceLock::new();
static MENU_THREADS: Mutex<Vec<&'static ShellThread>> = Mutex::new(Vec::new());

const MENU_STUCK_AFTER: Duration = Duration::from_secs(3);
const WM_RUN: u32 = WM_APP + 1;

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_RUN {
        drain(hwnd);
        return LRESULT(0);
    }
    let hooked = MENU_HOOK.with(|h| h.borrow().as_ref().and_then(|f| f(msg, wp, lp)));
    if let Some(r) = hooked {
        return r;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn drain(hwnd: HWND) {
    let fixed = [
        THREAD.get(),
        DRAG_THREAD.get(),
        PREVIEW_THREAD.get(),
        CLIPBOARD_THREAD.get(),
    ]
    .into_iter()
    .flatten()
    .find(|t| t.hwnd == hwnd.0 as isize);

    let Some(t) = fixed.or_else(|| {
        MENU_THREADS
            .lock()
            .iter()
            .copied()
            .find(|t| t.hwnd == hwnd.0 as isize)
    }) else {
        return;
    };

    loop {
        let job = t.queue.lock().pop_front();
        match job {
            Some(j) => {
                *t.busy_since.lock() = Some(Instant::now());
                j(hwnd);
                *t.busy_since.lock() = None;
            }
            None => break,
        }
    }
}

fn start(name: &str, shell_thread: bool) -> ShellThread {
    let (tx, rx) = std::sync::mpsc::channel::<isize>();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || unsafe {
            ON_SHELL_THREAD.with(|c| c.set(shell_thread));
            let _ = OleInitialize(None);
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class = w!("file_explorer_re.ShellOwner");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap_or_default();
            let _ = tx.send(hwnd.0 as isize);
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .expect("spawn STA shell thread");
    let hwnd = rx.recv().unwrap_or(0);
    ShellThread {
        hwnd,
        queue: Mutex::new(VecDeque::new()),
        busy_since: Mutex::new(None),
    }
}

/// Run `f` on the primary shell STA thread (`fe-shell-sta`).
pub fn run(f: impl FnOnce(HWND) + Send + 'static) {
    post(THREAD.get_or_init(|| start("fe-shell-sta", true)), Box::new(f));
}

/// Run `f` on the dedicated drag STA thread (`fe-drag-sta`).
pub fn run_drag(f: impl FnOnce(HWND) + Send + 'static) {
    post(
        DRAG_THREAD.get_or_init(|| start("fe-drag-sta", false)),
        Box::new(f),
    );
}

/// Run `f` on the dedicated preview STA thread (`fe-preview-sta`).
pub fn run_preview(f: impl FnOnce(HWND) + Send + 'static) {
    post(
        PREVIEW_THREAD.get_or_init(|| start("fe-preview-sta", false)),
        Box::new(f),
    );
}

/// Run `f` on the dedicated clipboard STA thread (`fe-clipboard-sta`).
pub fn run_clipboard(f: impl FnOnce(HWND) + Send + 'static) {
    post(
        CLIPBOARD_THREAD.get_or_init(|| start("fe-clipboard-sta", false)),
        Box::new(f),
    );
}

/// Run `f` on the menu STA thread (`fe-menu-sta`). If the current menu thread has been busy with
/// one job for longer than `MENU_STUCK_AFTER` (3 s), abandon it and spawn a fresh menu STA thread.
pub fn run_menu(f: impl FnOnce(HWND) + Send + 'static) {
    let t = {
        let mut threads = MENU_THREADS.lock();
        match threads.last().copied() {
            Some(t) if !is_stuck(*t.busy_since.lock(), Instant::now(), MENU_STUCK_AFTER) => t,
            last => {
                if last.is_some() {
                    log::warn!(
                        "menus: STA thread busy for over {} s; spawning fresh menu STA thread",
                        MENU_STUCK_AFTER.as_secs()
                    );
                }
                let fresh: &'static ShellThread = Box::leak(Box::new(start("fe-menu-sta", true)));
                threads.push(fresh);
                fresh
            }
        }
    };
    post(t, Box::new(f));
}

fn is_stuck(since: Option<Instant>, now: Instant, limit: Duration) -> bool {
    since.is_some_and(|s| now.saturating_duration_since(s) > limit)
}

fn post(t: &ShellThread, job: Job) {
    post_at(t, job, false);
}

fn post_at(t: &ShellThread, job: Job, first: bool) {
    if first {
        t.queue.lock().push_front(job);
    } else {
        t.queue.lock().push_back(job);
    }
    unsafe {
        let _ = PostMessageW(Some(HWND(t.hwnd as *mut _)), WM_RUN, WPARAM(0), LPARAM(0));
    }
}

/// Synchronously run `f` on the shell STA thread with a bounded wait `limit`.
/// Runs inline if already executing on a shell STA thread.
pub fn call<R: Send + 'static>(
    limit: Duration,
    f: impl FnOnce() -> R + Send + 'static,
) -> Option<R> {
    if ON_SHELL_THREAD.with(|c| c.get()) {
        return Some(f());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    run(move |_| {
        let _ = tx.send(f());
    });
    rx.recv_timeout(limit).ok()
}

/// Urgent [`call`]: pushes `f` to the front of the shell STA queue ahead of waiting background work.
pub fn call_first<R: Send + 'static>(
    limit: Duration,
    f: impl FnOnce() -> R + Send + 'static,
) -> Option<R> {
    if ON_SHELL_THREAD.with(|c| c.get()) {
        return Some(f());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    post_at(
        THREAD.get_or_init(|| start("fe-shell-sta", true)),
        Box::new(move |_| {
            let _ = tx.send(f());
        }),
        true,
    );
    rx.recv_timeout(limit).ok()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[test]
    fn call_returns_value_and_reenters_inline() {
        assert_eq!(super::call(Duration::from_secs(5), || 6 * 7), Some(42));
        let nested = super::call(Duration::from_secs(5), || {
            super::call(Duration::from_secs(5), || "inner")
        });
        assert_eq!(nested, Some(Some("inner")));
    }

    #[test]
    fn clipboard_lane_is_isolated_from_shell_lane() {
        let (tx, rx) = std::sync::mpsc::channel();
        super::run_clipboard(move |owner| {
            let _ = tx.send(!owner.0.is_null());
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
    }

    #[test]
    fn stuck_detection_threshold() {
        let now = std::time::Instant::now();
        assert!(!super::is_stuck(None, now, super::MENU_STUCK_AFTER));
        assert!(!super::is_stuck(
            Some(now),
            now + Duration::from_secs(1),
            super::MENU_STUCK_AFTER
        ));
        assert!(super::is_stuck(
            Some(now),
            now + Duration::from_secs(4),
            super::MENU_STUCK_AFTER
        ));
    }
}
