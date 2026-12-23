//! Small top-level Win32 window helpers for ownership, z-order, and foreground handoff
//! (used by the Open/Save picker dialog and single-instance window activation).

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST,
};

pub fn set_topmost(hwnd: isize, on: bool) -> windows::core::Result<()> {
    let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe {
        SetWindowPos(
            HWND(hwnd as *mut _),
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    }
}

pub fn is_topmost(hwnd: isize) -> bool {
    let ex = unsafe { GetWindowLongPtrW(HWND(hwnd as *mut _), GWL_EXSTYLE) };
    ex as u32 & WS_EX_TOPMOST.0 != 0
}

pub fn owner_of(hwnd: isize) -> isize {
    use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow};
    unsafe { GetWindow(HWND(hwnd as *mut _), GW_OWNER) }
        .map(|h| h.0 as isize)
        .unwrap_or(0)
}

/// Makes `owner` the Win32 owner of `hwnd` so the dialog stays above it and minimizes with it.
pub fn set_owner(hwnd: isize, owner: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_HWNDPARENT, SetWindowLongPtrW};
    unsafe {
        SetWindowLongPtrW(HWND(hwnd as *mut _), GWLP_HWNDPARENT, owner);
    }
}

/// Whether `hwnd` or any window up its owner chain is always-on-top.
pub fn owner_chain_topmost(hwnd: isize) -> bool {
    let mut h = hwnd;
    for _ in 0..16 {
        if h == 0 {
            return false;
        }
        if is_topmost(h) {
            return true;
        }
        h = owner_of(h);
    }
    false
}

/// Places `hwnd` above its owner without stealing activation. Call from a background thread when
/// the owner belongs to another process.
pub fn raise_above_owner(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::HWND_TOP;
    let owner = owner_of(hwnd);
    let after = if owner != 0 && owner_chain_topmost(owner) {
        HWND_TOPMOST
    } else {
        HWND_TOP
    };
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as *mut _),
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Re-enables a window that was disabled for a modal dialog.
pub fn enable(hwnd: isize) {
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    unsafe {
        let _ = EnableWindow(HWND(hwnd as *mut _), true);
    }
}

/// Hands foreground back to `owner`'s top-level window before closing a modal picker dialog.
/// `AllowSetForegroundWindow` and `EnableWindow` run synchronously; `SetForegroundWindow` runs
/// off the calling thread so it never re-enters GPUI's WndProc while `App` is mutably borrowed.
pub fn hand_foreground(owner: isize) -> (isize, bool) {
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, GA_ROOT, GetAncestor, GetWindowThreadProcessId,
        SetForegroundWindow,
    };
    let top_raw = unsafe {
        let h = HWND(owner as *mut _);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let _ = EnableWindow(h, true);
        let root = GetAncestor(h, GA_ROOT);
        let top = if root.is_invalid() { h } else { root };
        if top != h {
            let _ = EnableWindow(top, true);
        }
        top.0 as isize
    };
    std::thread::spawn(move || unsafe {
        let _ = SetForegroundWindow(HWND(top_raw as *mut _));
    });
    (top_raw, true)
}

/// Brings `hwnd` to the front and gives it keyboard focus (falling back to `AttachThreadInput`
/// and topmost bounce if Windows' foreground lock resists).
pub fn bring_to_front(hwnd: isize) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, SW_RESTORE, SW_SHOW,
        SWP_SHOWWINDOW, SetForegroundWindow, ShowWindow, IsIconic,
    };
    unsafe {
        let h = HWND(hwnd as *mut _);
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        } else {
            let _ = ShowWindow(h, SW_SHOW);
        }
        if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
            return;
        }
        let front = GetForegroundWindow();
        let theirs = GetWindowThreadProcessId(front, None);
        let mine = GetCurrentThreadId();
        let attached =
            theirs != 0 && theirs != mine && AttachThreadInput(mine, theirs, true).as_bool();
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attached {
            let _ = AttachThreadInput(mine, theirs, false);
        }
        if GetForegroundWindow() != h {
            use windows::Win32::UI::Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
                SendInput, VK_MENU,
            };
            let key = |flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_MENU,
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            };
            let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            let _ = SetForegroundWindow(h);
            let _ = BringWindowToTop(h);
        }
        if GetForegroundWindow() != h {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
            let was_topmost = is_topmost(hwnd);
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            if !was_topmost {
                let _ = SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            }
        }
    }
}

/// Returns the `HMONITOR` handle (as `isize`) containing `hwnd`, if valid.
pub fn monitor_of_window(hwnd: isize) -> Option<isize> {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    if hwnd == 0 {
        return None;
    }
    let m = unsafe { MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONEAREST) };
    (!m.is_invalid()).then_some(m.0 as isize)
}

/// Applies the executable's embedded application icon (resource ID 1) to `hwnd` so the
/// taskbar, Alt+Tab switcher, and window chrome show the app icon instead of the default icon.
pub fn apply_app_icon(hwnd: isize) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, LoadImageW,
        PostMessageW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
    };
    use windows::core::PCWSTR;
    if hwnd == 0 {
        return;
    }
    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            return;
        };
        let target = Some(HWND(hwnd as *mut _));
        let res_id = PCWSTR(1 as *const u16);
        let flags = LR_DEFAULTCOLOR | LR_SHARED;

        let big_w = GetSystemMetrics(SM_CXICON);
        let big_h = GetSystemMetrics(SM_CYICON);
        if let Ok(icon) = LoadImageW(Some(hmod.into()), res_id, IMAGE_ICON, big_w, big_h, flags) {
            let _ = PostMessageW(
                target,
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(icon.0 as isize),
            );
        }

        let sm_w = GetSystemMetrics(SM_CXSMICON);
        let sm_h = GetSystemMetrics(SM_CYSMICON);
        if let Ok(icon) = LoadImageW(Some(hmod.into()), res_id, IMAGE_ICON, sm_w, sm_h, flags) {
            let _ = PostMessageW(
                target,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(icon.0 as isize),
            );
        }
    }
}

/// Colors the native Windows titlebar caption and text via DWM (`DWMWA_USE_IMMERSIVE_DARK_MODE`,
/// `DWMWA_CAPTION_COLOR`, `DWMWA_TEXT_COLOR`) to match the application's theme.
///
/// Colors are `(r, g, b)` bytes; `DWMWA_CAPTION_COLOR` and `DWMWA_TEXT_COLOR` require Windows 11
/// (build 22000+) and are safely ignored on older builds.
pub fn apply_titlebar_colors(hwnd: isize, bg_rgb: (u8, u8, u8), fg_rgb: (u8, u8, u8), dark: bool) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DwmSetWindowAttribute,
    };
    if hwnd == 0 {
        return;
    }
    let to_colorref =
        |(r, g, b): (u8, u8, u8)| -> u32 { (r as u32) | ((g as u32) << 8) | ((b as u32) << 16) };
    let h_wnd = HWND(hwnd as *mut _);
    unsafe {
        let dark_val: u32 = u32::from(dark);
        let _ = DwmSetWindowAttribute(
            h_wnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark_val).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let caption_color = to_colorref(bg_rgb);
        let _ = DwmSetWindowAttribute(
            h_wnd,
            DWMWA_CAPTION_COLOR,
            (&raw const caption_color).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        let text_color = to_colorref(fg_rgb);
        let _ = DwmSetWindowAttribute(
            h_wnd,
            DWMWA_TEXT_COLOR,
            (&raw const text_color).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Resizes `hwnd` so its client area matches `(width_logical, height_logical)` in logical pixels
/// at the window's current DPI, accounting for native titlebar and border chrome.
pub fn set_client_size(hwnd: isize, width_logical: f32, height_logical: f32) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, SWP_NOZORDER, WINDOW_EX_STYLE, WINDOW_STYLE,
    };
    if hwnd == 0 {
        return;
    }
    let h_wnd = HWND(hwnd as *mut _);
    unsafe {
        let dpi = GetDpiForWindow(h_wnd);
        let dpi = if dpi == 0 { 96 } else { dpi };
        let scale = dpi as f32 / 96.0;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: (width_logical * scale).round() as i32,
            bottom: (height_logical * scale).round() as i32,
        };
        let style = WINDOW_STYLE(GetWindowLongPtrW(h_wnd, GWL_STYLE) as u32);
        let ex_style = WINDOW_EX_STYLE(GetWindowLongPtrW(h_wnd, GWL_EXSTYLE) as u32);
        if AdjustWindowRectExForDpi(&mut rect, style, false, ex_style, dpi).is_ok() {
            let _ = SetWindowPos(
                h_wnd,
                None,
                0,
                0,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}
