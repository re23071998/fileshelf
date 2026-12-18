use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel as channel;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// Active directory watcher; dropping this stops the watcher and its debounce thread.
pub struct DirWatch {
    _watcher: RecommendedWatcher,
    stop: Arc<AtomicBool>,
}

impl Drop for DirWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Watch `dir` for non-recursive changes and invoke `on_change` after a quiet `debounce`
/// window (capped at `debounce * 5` so continuous writes still trigger refreshes).
pub fn watch_dir(
    dir: &Path,
    debounce: Duration,
    on_change: impl Fn() + Send + 'static,
) -> Result<DirWatch> {
    let (tx, rx) = channel::unbounded::<()>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        match res {
            Ok(ev) if matches!(ev.kind, EventKind::Access(_)) => {}
            Ok(_) | Err(_) => {
                let _ = tx.try_send(());
            }
        }
    })?;

    // `notify` opens directories without `\\?\`, silently failing past MAX_PATH.
    let watch_path: PathBuf = if dir.as_os_str().len() >= 240 {
        let raw = dir.to_string_lossy().replace('/', "\\");
        if raw.starts_with(r"\\?\") {
            PathBuf::from(raw)
        } else if let Some(rest) = raw.strip_prefix(r"\\") {
            PathBuf::from(format!(r"\\?\UNC\{rest}"))
        } else {
            PathBuf::from(format!(r"\\?\{raw}"))
        }
    } else {
        dir.to_path_buf()
    };

    watcher.watch(&watch_path, RecursiveMode::NonRecursive)?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let max_wait = debounce.saturating_mul(5);

    thread::Builder::new()
        .name("fe-dir-watch".to_string())
        .spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(()) => {
                        let first = Instant::now();
                        loop {
                            let elapsed = first.elapsed();
                            if elapsed >= max_wait {
                                break;
                            }
                            let wait = debounce.min(max_wait - elapsed);
                            match rx.recv_timeout(wait) {
                                Ok(()) => continue,
                                Err(channel::RecvTimeoutError::Timeout) => break,
                                Err(channel::RecvTimeoutError::Disconnected) => return,
                            }
                        }
                        if !stop_flag.load(Ordering::Relaxed) {
                            on_change();
                        }
                    }
                    Err(channel::RecvTimeoutError::Timeout) => continue,
                    Err(channel::RecvTimeoutError::Disconnected) => break,
                }
            }
        })?;

    Ok(DirWatch {
        _watcher: watcher,
        stop,
    })
}
