//! Fast (~2s) SMB reachability probe run before listing a network folder.
//!
//! Windows' own SMB timeout on an offline/sleeping server can hang `FindFirstFileExW` for 21s+.
//! Probing TCP ports 445 and 139 in parallel fails fast with a clear error instead.
//!
//! Skips non-SMB redirectors (`\\wsl$`, `\\wsl.localhost`, `\\tsclient`, WebDAV `@`, WinFsp/rclone)
//! and unresolvable names so Windows handles them directly.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
use windows::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows::core::{PCWSTR, PWSTR};

use crate::wide::{from_wide, wide};

const ASK_FOR: Duration = Duration::from_secs(2);
const KEEP_SILENT: Duration = Duration::from_secs(5);
const KEEP_ANSWERED: Duration = Duration::from_secs(60);
const PORTS: [u16; 2] = [445, 139];

static SEEN: Mutex<Option<HashMap<String, (Instant, bool)>>> = Mutex::new(None);

/// Fail fast if `dir` is on an SMB server that does not answer on port 445/139 within 2s.
pub fn check_reachable(dir: &Path) -> Result<()> {
    if let Some(server) = server_of(dir) {
        if !answers(&server) {
            bail!("Network server \\\\{server} did not answer");
        }
    }
    Ok(())
}

/// Extract the SMB server name of a UNC path or mapped SMB drive letter, when it should be probed.
pub fn server_of(p: &Path) -> Option<String> {
    let s = p.to_string_lossy();
    let unc = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        rest.to_string()
    } else if s.starts_with(r"\\?\") || s.starts_with(r"\\.\") {
        drive_target(s.get(4..)?)?
    } else if let Some(rest) = s.strip_prefix(r"\\") {
        rest.to_string()
    } else {
        drive_target(&s)?
    };
    let server = unc.split(['\\', '/']).next()?.to_string();
    worth_asking(&server).then_some(server)
}

fn worth_asking(server: &str) -> bool {
    let low = server.to_ascii_lowercase();
    !(low.is_empty()
        || low.contains('@')
        || matches!(
            low.as_str(),
            "wsl$" | "wsl.localhost" | "tsclient" | "localhost" | "127.0.0.1" | "::1" | "." | "?"
        ))
}

fn drive_target(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() < 2 || b[1] != b':' || !b[0].is_ascii_alphabetic() {
        return None;
    }
    let letter = b[0] as char;
    if !smb_drive(letter) {
        return None;
    }
    let local_str = format!("{letter}:");
    let local = wide(OsStr::new(&local_str));
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let r = unsafe {
        WNetGetConnectionW(
            PCWSTR(local.as_ptr()),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    if r.0 != 0 {
        return None;
    }
    let remote = from_wide(&buf);
    remote.strip_prefix(r"\\").map(str::to_string)
}

fn smb_drive(letter: char) -> bool {
    let name_str = format!("{letter}:");
    let name = wide(OsStr::new(&name_str));
    let mut buf = vec![0u16; 1024];
    let n = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut buf)) } as usize;
    n == 0 || smb_device(&from_wide(&buf[..n.min(buf.len())]))
}

fn smb_device(target: &str) -> bool {
    target
        .to_ascii_lowercase()
        .starts_with(r"\device\lanmanredirector")
}

/// Whether `server` answers on SMB port 445 or 139 within [`ASK_FOR`] (cached briefly).
pub fn answers(server: &str) -> bool {
    answers_by(server, tcp_connect)
}

type ConnectFn = fn(SocketAddr, Duration) -> bool;

fn tcp_connect(addr: SocketAddr, limit: Duration) -> bool {
    TcpStream::connect_timeout(&addr, limit).is_ok()
}

fn answers_by(server: &str, connect: ConnectFn) -> bool {
    let key = server.to_ascii_lowercase();
    if let Ok(guard) = SEEN.lock() {
        if let Some((at, ok)) = guard.as_ref().and_then(|m| m.get(&key).copied()) {
            if at.elapsed() < if ok { KEEP_ANSWERED } else { KEEP_SILENT } {
                return ok;
            }
        }
    }
    let ok = ask(server, connect);
    if let Ok(mut guard) = SEEN.lock() {
        guard
            .get_or_insert_with(HashMap::new)
            .insert(key, (Instant::now(), ok));
    }
    ok
}

fn ask(server: &str, connect: ConnectFn) -> bool {
    let (tx, rx) = std::sync::mpsc::channel();
    let host = server.to_string();
    let started = Instant::now();
    let named = Arc::new(AtomicBool::new(false));
    let named_bg = named.clone();
    std::thread::spawn(move || {
        let addrs: Vec<_> = match (host.as_str(), PORTS[0]).to_socket_addrs() {
            Ok(a) => a.collect(),
            Err(_) => {
                let _ = tx.send(true);
                return;
            }
        };
        named_bg.store(true, Ordering::Relaxed);
        let candidates: Vec<SocketAddr> = PORTS
            .iter()
            .flat_map(|&port| addrs.iter().map(move |a| SocketAddr::new(a.ip(), port)))
            .collect();
        let _ = tx.send(any_answers(
            candidates,
            ASK_FOR.saturating_sub(started.elapsed()),
            connect,
        ));
    });
    rx.recv_timeout(ASK_FOR + Duration::from_millis(200))
        .unwrap_or_else(|_| !named.load(Ordering::Relaxed))
}

fn any_answers(candidates: Vec<SocketAddr>, limit: Duration, connect: ConnectFn) -> bool {
    if candidates.is_empty() || limit.is_zero() {
        return false;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let n = candidates.len();
    for addr in candidates {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(connect(addr, limit));
        });
    }
    drop(tx);
    let until = Instant::now() + limit;
    for _ in 0..n {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(_) => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_unc_servers_and_skips_redirectors() {
        assert_eq!(server_of(Path::new(r"\\nas\media\films")), Some("nas".into()));
        assert_eq!(
            server_of(Path::new(r"\\?\UNC\192.168.1.20\share")),
            Some("192.168.1.20".into())
        );
        assert_eq!(server_of(Path::new(r"\\wsl$\Ubuntu\home")), None);
        assert_eq!(server_of(Path::new(r"\\wsl.localhost\Ubuntu")), None);
        assert_eq!(server_of(Path::new(r"\\tsclient\C")), None);
        assert_eq!(
            server_of(Path::new(r"\\files.example.com@SSL\DavWWWRoot")),
            None
        );
        assert_eq!(server_of(Path::new(r"\\localhost\c$")), None);
        assert_eq!(server_of(Path::new(r"C:\Windows")), None);
    }

    #[test]
    fn detects_only_smb_redirector_devices() {
        assert!(smb_device(
            r"\Device\LanmanRedirector\;Z:0000000000012345\nas\media"
        ));
        assert!(!smb_device(r"\Device\WinFsp.Mup\;X:\Filen\Filen"));
        assert!(!smb_device(r"\Device\HarddiskVolume3"));
        assert!(!smb_drive('C'));
    }

    fn silent(_: SocketAddr, limit: Duration) -> bool {
        std::thread::sleep(limit);
        false
    }

    #[test]
    fn silent_server_fails_fast_and_is_cached() {
        let t = Instant::now();
        assert!(!answers_by("192.0.2.1", silent));
        assert!(t.elapsed() < ASK_FOR + Duration::from_millis(600));
        let t = Instant::now();
        assert!(!answers_by("192.0.2.1", silent));
        assert!(t.elapsed() < Duration::from_millis(50));
    }
}
