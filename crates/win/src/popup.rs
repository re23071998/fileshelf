//! Thin Win32 helpers for floating, click-through drag preview popup windows.

use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_EXCLUDED_FROM_PEEK,
    DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{ClientToScreen, MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, GWL_EXSTYLE, GWL_STYLE, GWLP_WNDPROC, GetClientRect,
    GetCursorPos, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, IsIconic, IsWindowVisible,
    MINMAXINFO, PostMessageW, SW_HIDE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_GETMINMAXINFO,
    WM_MOUSEACTIVATE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_WINDOWPOSCHANGING, WNDPROC,
    WS_BORDER, WS_CAPTION, WS_DLGFRAME, WS_EX_APPWINDOW, WS_EX_DLGMODALFRAME, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_EX_WINDOWEDGE, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

/// `rf-gpui`'s internal message (`WM_USER + 11`) that asks the window to re-read client bounds
/// and DPI scale outside any active task borrow.
const WM_GPUI_REPLAY_BOUNDS: u32 = 0x0400 + 11;

/// `(hwnd, previous WndProc)` for every subclassed drag popup.
static PREV: Mutex<Vec<(isize, isize)>> = Mutex::new(Vec::new());

fn prev_proc(h: isize) -> Option<isize> {
    PREV.lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .find(|(k, _)| *k == h)
        .map(|(_, p)| *p)
}

unsafe extern "system" fn drag_popup_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        // Prevent DefWindowProcW from clamping small popup windows to SM_CXMINTRACK / SM_CYMIN.
        WM_WINDOWPOSCHANGING => return LRESULT(0),
        // Client area == whole window (GPUI's own WM_NCCALCSIZE strips an ~8px resize frame on 3 sides).
        WM_NCCALCSIZE => return LRESULT(0),
        // Allow sizes below SM_CXMINTRACK / SM_CYMINTRACK.
        WM_GETMINMAXINFO if lp.0 != 0 => {
            let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            info.ptMinTrackSize.x = 1;
            info.ptMinTrackSize.y = 1;
            return LRESULT(0);
        }
        WM_MOUSEACTIVATE => return LRESULT(3), // MA_NOACTIVATE
        WM_NCHITTEST => return LRESULT(-1),    // HTTRANSPARENT
        _ => {}
    }
    let key = hwnd.0 as isize;
    let Some(prev) = prev_proc(key) else {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    };
    if msg == WM_NCDESTROY {
        PREV.lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(k, _)| *k != key);
    }
    unsafe {
        let proc: WNDPROC = std::mem::transmute(prev);
        CallWindowProcW(proc, hwnd, msg, wp, lp)
    }
}

/// Configure a popup `HWND` as a frameless, always-on-top, click-through, non-activating tool
/// window whose client area equals the full window rect, resized immediately to `(w, h)` with
/// DWM rounding and shadow disabled. Does NOT add `WS_EX_LAYERED` so DirectComposition
/// (`WS_EX_NOREDIRECTIONBITMAP`) keeps native per-pixel alpha transparency.
/// Returns `false` if subclassing failed.
pub fn make_drag_popup(hwnd: isize, w: i32, h: i32) -> bool {
    if hwnd == 0 {
        return false;
    }
    let h_wnd = HWND(hwnd as *mut core::ffi::c_void);
    let w = w.max(1);
    let h = h.max(1);
    unsafe {
        // 1. Install WndProc subclass first (once per HWND).
        if prev_proc(hwnd).is_none() {
            let old = SetWindowLongPtrW(h_wnd, GWLP_WNDPROC, drag_popup_proc as *const () as isize);
            if old == 0 {
                log::warn!("make_drag_popup: SetWindowLongPtrW(GWLP_WNDPROC) failed for {hwnd:#x}");
                return false;
            }
            PREV.lock()
                .unwrap_or_else(|p| p.into_inner())
                .push((hwnd, old));
        }

        // 2. Strip caption/resize frame styles and set WS_POPUP (keeping WS_CLIPSIBLINGS).
        let style = GetWindowLongPtrW(h_wnd, GWL_STYLE);
        let strip = (WS_CAPTION.0
            | WS_THICKFRAME.0
            | WS_BORDER.0
            | WS_DLGFRAME.0
            | WS_SYSMENU.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0) as isize;
        let new_style = (style & !strip) | (WS_POPUP.0 as isize);
        SetWindowLongPtrW(h_wnd, GWL_STYLE, new_style);

        // 3. Extended styles: click-through + topmost tool window without activating.
        // Do NOT add WS_EX_LAYERED and preserve WS_EX_NOREDIRECTIONBITMAP for DirectComposition.
        let ex = GetWindowLongPtrW(h_wnd, GWL_EXSTYLE);
        let clear_ex = (WS_EX_APPWINDOW.0 | WS_EX_WINDOWEDGE.0 | WS_EX_DLGMODALFRAME.0) as isize;
        let add_ex = (WS_EX_TRANSPARENT.0
            | WS_EX_TOPMOST.0
            | WS_EX_TOOLWINDOW.0
            | WS_EX_NOACTIVATE.0) as isize;
        SetWindowLongPtrW(h_wnd, GWL_EXSTYLE, (ex & !clear_ex) | add_ex);

        // 4. Disable DWM rounding, border, peek, and non-client shadow (ignore errors on Win10).
        let set_dwm = |attr, value: u32| {
            if let Err(e) = DwmSetWindowAttribute(
                h_wnd,
                attr,
                (&raw const value).cast(),
                std::mem::size_of::<u32>() as u32,
            ) {
                log::debug!("make_drag_popup: DwmSetWindowAttribute({attr:?}) failed: {e}");
            }
        };
        set_dwm(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND.0 as u32);
        set_dwm(DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE);
        set_dwm(DWMWA_NCRENDERING_POLICY, DWMNCRP_DISABLED.0 as u32);
        set_dwm(DWMWA_EXCLUDED_FROM_PEEK, 1u32);

        // 5. Shed CreateWindowExW's initial SM_CXMINTRACK clamp immediately and trigger
        // WM_NCCALCSIZE (answered by our subclass) so GPUI gets client == full window.
        let _ = SetWindowPos(
            h_wnd,
            None,
            0,
            0,
            w,
            h,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = PostMessageW(Some(h_wnd), WM_GPUI_REPLAY_BOUNDS, WPARAM(0), LPARAM(0));

        // 6. Debug check: verify window rect == client rect.
        let mut wr = RECT::default();
        let mut cr = RECT::default();
        if GetWindowRect(h_wnd, &mut wr).is_ok() && GetClientRect(h_wnd, &mut cr).is_ok() {
            let ww = wr.right - wr.left;
            let wh = wr.bottom - wr.top;
            let cw = cr.right - cr.left;
            let ch = cr.bottom - cr.top;
            if ww != cw || wh != ch {
                log::warn!(
                    "make_drag_popup({hwnd:#x}): rect mismatch window={ww}x{wh} client={cw}x{ch}"
                );
            } else {
                log::debug!("make_drag_popup({hwnd:#x}): window==client=={ww}x{wh}");
            }
        }
    }
    true
}

/// Move and reveal a drag preview popup at physical screen coordinates `(x, y)` with physical
/// size `(w, h)`, posting `WM_GPUI_REPLAY_BOUNDS` so `rf-gpui` updates its viewport outside any
/// active task borrow.
pub fn move_drag_popup(hwnd: isize, x: i32, y: i32, w: i32, h: i32) {
    if hwnd == 0 {
        return;
    }
    let h_wnd = HWND(hwnd as *mut core::ffi::c_void);
    let w = w.max(1);
    let h = h.max(1);
    unsafe {
        let _ = SetWindowPos(
            h_wnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        // Second call handles monitor DPI changes mid-move cleanly.
        let _ = SetWindowPos(
            h_wnd,
            Some(HWND_TOPMOST),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = PostMessageW(Some(h_wnd), WM_GPUI_REPLAY_BOUNDS, WPARAM(0), LPARAM(0));
    }
}

/// Hide a drag preview popup without destroying it.
pub fn hide_drag_popup(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let hwnd = HWND(hwnd as *mut core::ffi::c_void);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Current mouse pointer position in physical screen coordinates.
pub fn cursor_screen_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok()? };
    Some((pt.x, pt.y))
}

/// Effective DPI scale factor at physical screen point `(x, y)`.
pub fn scale_at_screen(x: i32, y: i32) -> f32 {
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() && dpi_x > 0 {
            return (dpi_x as f32 / 96.0).max(0.5);
        }
    }
    1.0
}

/// Live client area of a visible, non-minimized window in physical screen coordinates
/// `(left, top, right, bottom)`.
///
/// Unlike GPUI's `window.window_bounds().get_bounds()` (which returns the *restored* bounds when
/// a window is maximized), this always reflects the actual on-screen client rect matching GPUI's
/// window-local coordinates.
pub fn client_rect_screen(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    let h = HWND(hwnd as *mut core::ffi::c_void);
    unsafe {
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return None;
        }
        let mut cr = RECT::default();
        GetClientRect(h, &mut cr).ok()?;
        let mut tl = POINT {
            x: cr.left,
            y: cr.top,
        };
        let mut br = POINT {
            x: cr.right,
            y: cr.bottom,
        };
        if !ClientToScreen(h, &mut tl).as_bool() || !ClientToScreen(h, &mut br).as_bool() {
            return None;
        }
        if br.x <= tl.x || br.y <= tl.y {
            return None;
        }
        Some((tl.x, tl.y, br.x, br.y))
    }
}
