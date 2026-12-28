//! Inside the calling app: hand the request to `file-explorer-re.exe` over an overlapped duplex
//! named pipe and wait for the answer while pumping the calling thread's window messages.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, HMODULE, HWND, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, DispatchMessageW, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, PostQuitMessage, QS_ALLINPUT,
    TranslateMessage, WM_QUIT,
};
use windows::core::{HSTRING, PCWSTR};

use crate::proto::{HostMsg, PickerMsg, Request, Response};

/// How long `file-explorer-re.exe` may take to connect to our pipe.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Folder this DLL was loaded from (`file-explorer-re.exe` sits next to it, or is named in
/// `file-explorer-re-exe.txt`).
fn own_dir() -> Option<PathBuf> {
    unsafe {
        let mut m = HMODULE::default();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(own_dir as *const c_void as *const u16),
            &mut m,
        )
        .ok()?;
        let mut buf = vec![0u16; 32768];
        let n = GetModuleFileNameW(Some(m), &mut buf) as usize;
        if n == 0 {
            return None;
        }
        PathBuf::from(String::from_utf16_lossy(&buf[..n]))
            .parent()
            .map(|p| p.to_path_buf())
    }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Waits for `event` while dispatching the calling thread's messages. Returns `false` on timeout
/// or `WM_QUIT`.
fn pump_until(event: HANDLE, timeout: Option<Duration>) -> bool {
    let start = Instant::now();
    loop {
        let left = timeout.map(|t| t.saturating_sub(start.elapsed()));
        if left == Some(Duration::ZERO) {
            return false;
        }
        let ms = left.map_or(u32::MAX, |l| l.as_millis().min(u32::MAX as u128 - 1) as u32);
        let r = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&[event]), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if r == WAIT_OBJECT_0 {
            return true;
        }
        if r.0 == WAIT_OBJECT_0.0 + 1 {
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        PostQuitMessage(msg.wParam.0 as i32);
                        return false;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            continue;
        }
        return false;
    }
}

/// Cancels a pending overlapped operation and waits for the kernel to release `ov` and its buffer
/// before returning from the stack frame that owns them.
fn abandon(pipe: HANDLE, ov: &OVERLAPPED) {
    let mut n = 0u32;
    unsafe {
        let _ = CancelIoEx(pipe, Some(ov));
        let _ = GetOverlappedResult(pipe, ov, &mut n, true);
    }
}

/// Overlapped read/write of exactly `buf.len()` bytes while pumping messages.
fn io(pipe: HANDLE, event: HANDLE, buf: &mut [u8], write: bool) -> bool {
    let mut done = 0usize;
    while done < buf.len() {
        let mut ov = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut n = 0u32;
        let r = unsafe {
            if write {
                WriteFile(pipe, Some(&buf[done..]), Some(&mut n), Some(&mut ov))
            } else {
                ReadFile(pipe, Some(&mut buf[done..]), Some(&mut n), Some(&mut ov))
            }
        };
        match r {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                if !pump_until(event, None) {
                    abandon(pipe, &ov);
                    return false;
                }
                if unsafe { GetOverlappedResult(pipe, &ov, &mut n, false) }.is_err() {
                    return false;
                }
            }
            Err(_) => return false,
        }
        if n == 0 {
            return false;
        }
        done += n as usize;
    }
    true
}

/// 128 unguessable random bits for the pipe name so no other local process can race and forge
/// an answer.
fn unguessable() -> String {
    use std::hash::{BuildHasher, Hasher};
    let half = |salt: u64| {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(salt);
        h.write_u128(Instant::now().elapsed().as_nanos());
        h.finish()
    };
    format!("{:016x}{:016x}", half(1), half(2))
}

/// Executable image path of the client process connected to `pipe`.
fn client_image(pipe: HANDLE) -> Option<PathBuf> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let mut pid = 0u32;
    unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) }.ok()?;
    let h = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            h.0,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(
        &buf[..len as usize],
    )))
}

/// Compares two paths after canonicalizing junctions/symlinks (e.g. Scoop's `current\` junction).
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    let plain = |p: &std::path::Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string()
    };
    plain(a).eq_ignore_ascii_case(&plain(b))
}

/// Asks `fileshelf.exe` to run the picker dialog, dispatching any live control/filter events
/// through `on_event` on the calling STA thread until a final `Response` arrives.
/// Returns `None` if `fileshelf.exe` cannot be reached or fails.
pub fn pick(
    req: &Request,
    owner: HWND,
    mut on_event: impl FnMut(PickerMsg) -> HostMsg,
) -> Option<Response> {
    static N: AtomicU32 = AtomicU32::new(0);
    let name = format!(
        r"\\.\pipe\fileshelf-pick-{}-{}-{}",
        unsafe { GetCurrentProcessId() },
        N.fetch_add(1, Ordering::Relaxed),
        unguessable()
    );
    let dir = own_dir()?;
    let exe = Some(dir.join("fileshelf.exe"))
        .filter(|p| p.exists())
        .or_else(|| {
            std::fs::read_to_string(dir.join("fileshelf-exe.txt"))
                .ok()
                .map(|s| PathBuf::from(s.trim()))
                .filter(|p| p.exists())
        });
    let Some(exe) = exe else {
        crate::log(&format!(
            "pick: no fileshelf.exe found from {}",
            dir.display()
        ));
        return None;
    };
    unsafe {
        let pipe = Handle(CreateNamedPipeW(
            &HSTRING::from(name.as_str()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            64 << 10,
            64 << 10,
            0,
            None,
        ));
        if pipe.0.is_invalid() {
            return None;
        }
        let event = Handle(CreateEventW(None, true, false, None).ok()?);
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if let Err(e) = std::process::Command::new(&exe)
            .args(["--pick", &name])
            .spawn()
        {
            crate::log(&format!("pick: can't start {}: {e}", exe.display()));
            return None;
        }

        let mut ov = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        match ConnectNamedPipe(pipe.0, Some(&mut ov)) {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                if !pump_until(event.0, Some(CONNECT_TIMEOUT)) {
                    crate::log("pick: fileshelf didn't connect");
                    abandon(pipe.0, &ov);
                    return None;
                }
            }
            Err(_) => return None,
        }
        let _ = owner;
        match client_image(pipe.0) {
            Some(img) if same_file(&img, &exe) => {}
            other => {
                crate::log(&format!(
                    "pick: pipe client is not fileshelf ({other:?}); falling back to Windows dialog"
                ));
                return None;
            }
        }
        let mut out = Vec::new();
        crate::proto::write_msg(&mut out, req).ok()?;
        if !io(pipe.0, event.0, &mut out, true) {
            return None;
        }
        loop {
            let mut len = [0u8; 4];
            if !io(pipe.0, event.0, &mut len, false) {
                crate::log("pick: answer didn't arrive (pipe closed)");
                return None;
            }
            let mut body = vec![0u8; u32::from_le_bytes(len).min(16 << 20) as usize];
            if !io(pipe.0, event.0, &mut body, false) {
                return None;
            }
            let msg: PickerMsg = serde_json::from_slice(&body)
                .or_else(|_| serde_json::from_slice::<Response>(&body).map(PickerMsg::Done))
                .ok()?;
            match msg {
                PickerMsg::Done(resp) => {
                    crate::log(&format!("pick: answer of {} bytes", body.len()));
                    return Some(resp);
                }
                ev => {
                    let reply = on_event(ev);
                    let mut reply_buf = Vec::new();
                    crate::proto::write_msg(&mut reply_buf, &reply).ok()?;
                    if !io(pipe.0, event.0, &mut reply_buf, true) {
                        return None;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_file_normalizes_extended_prefix() {
        assert!(super::same_file(
            std::path::Path::new(r"C:\Windows\notepad.exe"),
            std::path::Path::new(r"\\?\c:\windows\NOTEPAD.EXE")
        ));
    }
}
