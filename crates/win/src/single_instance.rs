//! Single-instance plumbing: the first process owns a named mutex and serves an inbound named
//! pipe; subsequent launches forward their arguments (paths, `--select`, `--pick`) and exit.

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_PIPE_BUSY, GENERIC_WRITE, GetLastError, HANDLE,
    WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_INBOUND, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    CreateMutexW, INFINITE, OpenMutexW, ReleaseMutex, SYNCHRONIZATION_SYNCHRONIZE,
    WaitForSingleObject,
};
use windows::core::PCWSTR;

use crate::wide::wide;

/// The Windows session ID for this process (0 if unavailable).
pub fn session_id() -> u32 {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    let mut id = 0u32;
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) }.is_ok() {
        id
    } else {
        0
    }
}

pub(crate) fn names_for(app: &str) -> (String, String) {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    let dir = std::env::var_os("FE_CONFIG_DIR");
    let suffix = match dir {
        Some(dir) if !dir.is_empty() => {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            dir.to_string_lossy().to_lowercase().hash(&mut h);
            format!("-{:08x}", h.finish() as u32)
        }
        _ if cfg!(debug_assertions) => "-dev".into(),
        _ => String::new(),
    };
    (
        format!("Local\\{app}-{user}{suffix}"),
        format!(r"\\.\pipe\{app}-{user}{suffix}"),
    )
}

pub enum Role {
    /// We are the primary instance. Keep the guard alive for the process lifetime.
    Primary(InstanceGuard),
    /// Another instance is running and received our forwarded message.
    Forwarded,
}

pub struct InstanceGuard(pub(crate) HANDLE);
unsafe impl Send for InstanceGuard {}
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct Presence(HANDLE);
impl Drop for Presence {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn presence_name(what: &str) -> Vec<u16> {
    let name = format!("{}-here", names_for(what).0);
    wide(std::ffi::OsStr::new(&name))
}

pub fn announce(what: &str) -> Option<Presence> {
    let w = presence_name(what);
    unsafe {
        let h = CreateMutexW(None, true, PCWSTR(w.as_ptr())).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let got = WaitForSingleObject(h, 1000);
            if got != WAIT_OBJECT_0 && got != WAIT_ABANDONED {
                let _ = CloseHandle(h);
                return None;
            }
        }
        Some(Presence(h))
    }
}

pub fn is_announced(what: &str) -> bool {
    let w = presence_name(what);
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(w.as_ptr())) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

pub fn wait_until_gone(what: &str) -> bool {
    let w = presence_name(what);
    unsafe {
        let Ok(h) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(w.as_ptr())) else {
            return false;
        };
        let got = WaitForSingleObject(h, INFINITE);
        if got == WAIT_OBJECT_0 || got == WAIT_ABANDONED {
            let _ = ReleaseMutex(h);
        }
        let _ = CloseHandle(h);
        true
    }
}

/// True when `app`'s mutex exists but cannot be opened because the primary runs elevated.
pub fn runs_elevated_elsewhere(app: &str) -> bool {
    let (mutex_name, _) = names_for(app);
    let w = wide(std::ffi::OsStr::new(&mutex_name));
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(w.as_ptr())) {
            Ok(h) => {
                let _ = CloseHandle(h);
                false
            }
            Err(e) => e.code() == windows::Win32::Foundation::ERROR_ACCESS_DENIED.to_hresult(),
        }
    }
}

/// True when another copy of this executable in the current session runs elevated while we do not.
pub fn elevated_copy_runs() -> bool {
    !elevation_of(None).unwrap_or(false) && same_program_runs_elevated()
}

fn elevation_of(pid: Option<u32>) -> Option<bool> {
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let process = match pid {
            None => GetCurrentProcess(),
            Some(p) => OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p).ok()?,
        };
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok();
        if pid.is_some() {
            let _ = CloseHandle(process);
        }
        if !opened {
            return None;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut e as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        ok.ok().map(|_| e.TokenIsElevated != 0)
    }
}

fn same_program_runs_elevated() -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let Ok(me) = std::env::current_exe() else {
        return false;
    };
    let Some(my_name) = me.file_name().map(|n| n.to_string_lossy().to_lowercase()) else {
        return false;
    };
    let image_of = |pid: u32| -> Option<std::path::PathBuf> {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                h,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(h);
            ok.then(|| std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        }
    };
    unsafe {
        let mine = GetCurrentProcessId();
        let mut session = 0u32;
        let _ = ProcessIdToSessionId(mine, &mut session);
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return false;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more && !found {
            let n = e
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(e.szExeFile.len());
            let pid = e.th32ProcessID;
            if pid != mine && String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase() == my_name
            {
                let mut s = u32::MAX;
                let same_session = ProcessIdToSessionId(pid, &mut s).is_ok() && s == session;
                let same_file = image_of(pid).is_some_and(|p| {
                    p.to_string_lossy()
                        .eq_ignore_ascii_case(&me.to_string_lossy())
                });
                found = same_session && same_file && elevation_of(Some(pid)).unwrap_or(true);
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// `"file-explorer-re"`, or `"file-explorer-re-<NAME>"` when `FE_INSTANCE` is set.
pub fn instance_name() -> String {
    match std::env::var("FE_INSTANCE") {
        Ok(n) if !n.is_empty() => format!("file-explorer-re-{n}"),
        _ => "file-explorer-re".to_string(),
    }
}

/// Acquires primary role or forwards `message` to the running primary instance.
pub fn acquire(message: &str) -> Role {
    acquire_app(&instance_name(), message)
}

pub fn acquire_app(app: &str, message: &str) -> Role {
    let (mutex_name, pipe_name) = names_for(app);
    let w = wide(std::ffi::OsStr::new(&mutex_name));
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(w.as_ptr())) };
    let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    match handle {
        Ok(h) if !exists => Role::Primary(InstanceGuard(h)),
        Ok(h) => {
            for _ in 0..40 {
                if send(&pipe_name, message) {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    return Role::Forwarded;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Role::Primary(InstanceGuard(h))
        }
        Err(_) => Role::Primary(InstanceGuard(HANDLE::default())),
    }
}

pub fn send_to(app: &str, message: &str) -> bool {
    send(&names_for(app).1, message)
}

const BUSY_WAIT_MS: u32 = 200;
const BUSY_TRIES: u32 = 5;

fn send(pipe: &str, message: &str) -> bool {
    let w = wide(std::ffi::OsStr::new(pipe));
    unsafe {
        let mut tries = 0;
        let h = loop {
            match CreateFileW(
                PCWSTR(w.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) {
                Ok(h) => break h,
                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() && tries < BUSY_TRIES => {
                    tries += 1;
                    let _ = WaitNamedPipeW(PCWSTR(w.as_ptr()), BUSY_WAIT_MS);
                }
                Err(_) => return false,
            }
        };
        let mut bytes = message.as_bytes().to_vec();
        bytes.push(b'\n');
        let ok = WriteFile(h, Some(&bytes), None, None).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

/// Serves the single-instance pipe on a background thread; each received line invokes `on_message`.
pub fn serve(on_message: impl Fn(String) + Send + Sync + 'static) {
    serve_app(&instance_name(), on_message)
}

pub fn serve_app(app: &str, on_message: impl Fn(String) + Send + Sync + 'static) {
    let on_message = std::sync::Arc::new(on_message);
    let (_, pipe_name) = names_for(app);
    std::thread::Builder::new()
        .name("fe-instance-pipe".into())
        .spawn(move || {
            let w = wide(std::ffi::OsStr::new(&pipe_name));
            let make = |first: bool| unsafe {
                let access = if first {
                    PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE
                } else {
                    PIPE_ACCESS_INBOUND
                };
                CreateNamedPipeW(
                    PCWSTR(w.as_ptr()),
                    access,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    0,
                    64 * 1024,
                    0,
                    None,
                )
            };
            let mut listening = make(true);
            for _ in 0..30 {
                if !listening.is_invalid() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                listening = make(true);
            }
            loop {
                let pipe = listening;
                if pipe.is_invalid() {
                    log::warn!("single instance pipe failed");
                    return;
                }
                unsafe {
                    let _ = ConnectNamedPipe(pipe, None);
                }
                listening = make(false);
                let raw = pipe.0 as isize;
                let cb = on_message.clone();
                std::thread::spawn(move || unsafe {
                    let pipe = HANDLE(raw as *mut _);
                    let mut buf = vec![0u8; 16 * 1024];
                    let mut total = Vec::new();
                    loop {
                        let mut n = 0u32;
                        if ReadFile(pipe, Some(&mut buf), Some(&mut n), None).is_err() || n == 0 {
                            break;
                        }
                        total.extend_from_slice(&buf[..n as usize]);
                        if total.len() > 64 * 1024 {
                            break;
                        }
                    }
                    let _ = DisconnectNamedPipe(pipe);
                    let _ = CloseHandle(pipe);
                    for line in String::from_utf8_lossy(&total).lines() {
                        cb(line.to_string());
                    }
                });
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_reaches_serving_app() {
        let app = format!("fe-test-{}", std::process::id());
        assert!(!send_to(&app, "nope"));
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        serve_app(&app, move |m| {
            let _ = tx.lock().unwrap().send(m);
        });
        let t = std::time::Instant::now();
        while !send_to(&app, "hello") {
            assert!(t.elapsed().as_secs() < 3, "pipe never came up");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap(),
            "hello"
        );
    }

    #[test]
    fn presence_announce_and_wait() {
        let what = format!("fe-test-here-{}", std::process::id());
        assert!(!is_announced(&what));
        assert!(!wait_until_gone(&what));
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (up, is_up) = std::sync::mpsc::channel::<()>();
        let owner = {
            let what = what.clone();
            std::thread::spawn(move || {
                let here = announce(&what).expect("announced");
                up.send(()).unwrap();
                wait.recv().unwrap();
                drop(here);
            })
        };
        is_up.recv().unwrap();
        assert!(is_announced(&what));
        let waiter = {
            let what = what.clone();
            std::thread::spawn(move || wait_until_gone(&what))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        go.send(()).unwrap();
        owner.join().unwrap();
        assert!(waiter.join().unwrap());
        assert!(!is_announced(&what));
    }
}
