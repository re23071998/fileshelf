//! Seamless in-app archive browsing (Group 2G):
//! Paths like `C:\x\photos.zip\2024\summer` list the archive's `2024/summer` entries
//! just like a regular folder, without any top banner/bar. Listings are cached per
//! archive mtime; opening a member extracts just that item into a temp folder.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, Local};
use fe_core::{EntryKind, FileEntry, attrs};

const ARCHIVE_SUFFIXES: [&str; 21] = [
    ".zip", ".7z", ".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.zst", ".tzst", ".tar.bz2",
    ".tbz2", ".tbz", ".jar", ".apk", ".nupkg", ".vsix", ".rar", ".cbz", ".cbr", ".cb7", ".cbt",
];

fn lower_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn ends_with_archive_suffix(n: &str) -> bool {
    ARCHIVE_SUFFIXES.iter().any(|s| n.ends_with(s)) || fe_archive::is_numbered_tar_name(n)
}

/// Fast UI-thread check (no disk I/O): whether `p`'s filename looks like a browsable archive.
pub fn is_browsable_by_name(p: &Path) -> bool {
    let n = lower_name(p);
    ends_with_archive_suffix(&n) || n.strip_suffix(".001").is_some_and(ends_with_archive_suffix)
}

/// Archive types that open like folders (single-stream `.gz`/`.xz`/`.zst` open normally).
/// Touches disk only for bare `.001` split archives.
pub fn is_browsable(p: &Path) -> bool {
    let n = lower_name(p);
    ends_with_archive_suffix(&n) || (n.ends_with(".001") && fe_archive::is_supported(p))
}

/// Archives that are executable packages (`.jar`, `.vsix`): double-click / Enter runs them
/// with their associated program instead of browsing inside.
pub fn runs_as_program(p: &Path) -> bool {
    let n = lower_name(p);
    n.ends_with(".jar") || n.ends_with(".vsix")
}

/// Fast UI-thread check (no disk I/O): whether `p`'s filename is an editable archive format
/// (`.zip`, `.7z`, `.tar*`).
pub fn is_editable_by_name(p: &Path) -> bool {
    fe_archive::edit::is_editable(p)
}

/// Fast UI-thread check: whether `p` is strictly inside a browsable archive (any proper
/// ancestor is named like a browsable archive).
pub fn is_inside_archive_by_name(p: &Path) -> bool {
    p.parent()
        .is_some_and(|parent| parent.ancestors().any(is_browsable_by_name))
}

/// Fast UI-thread check: whether any ancestor of `p` is named like a browsable archive.
#[allow(dead_code)]
pub fn is_browsable_path_by_name(p: &Path) -> bool {
    p.ancestors().any(is_browsable_by_name)
}

/// Splits `path` into `(archive_file, inner_relative_path)` when some ancestor is an
/// existing archive file on disk. Returns `None` for plain folders/files.
pub fn split(path: &Path) -> Option<(PathBuf, PathBuf)> {
    // Walk ancestors from shortest (after root) to longest, checking only components whose
    // name looks like an archive (or `.001`).
    let mut prefix = PathBuf::new();
    let mut comps = path.components();
    while let Some(comp) = comps.next() {
        prefix.push(comp.as_os_str());
        let name = lower_name(&prefix);
        if (ends_with_archive_suffix(&name) || name.ends_with(".001"))
            && prefix.is_file()
            && is_browsable(&prefix)
        {
            let inner: PathBuf = comps.collect();
            return Some((prefix, inner));
        }
    }
    None
}

/// Like [`split`], but returns `None` for the archive file itself (requires non-empty inner path).
pub fn split_inside(path: &Path) -> Option<(PathBuf, PathBuf)> {
    split(path).filter(|(_, inner)| !inner.as_os_str().is_empty())
}

/// Cached WinRAR `Rar.exe` lookup (required for creating `.rar` archives).
pub fn winrar() -> Option<PathBuf> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(fe_archive::rar_exe).clone()
}

// ---------- Session passwords (in-memory only, never persisted) ----------

static PASSWORDS: Mutex<Option<HashMap<PathBuf, String>>> = Mutex::new(None);

pub fn set_password(archive: &Path, pw: Option<String>) {
    {
        let mut g = PASSWORDS.lock().unwrap();
        let m = g.get_or_insert_with(HashMap::new);
        match pw {
            Some(p) => {
                m.insert(archive.to_path_buf(), p);
            }
            None => {
                m.remove(archive);
            }
        }
    }
    forget(archive);
}

pub fn options(archive: &Path) -> fe_archive::Options {
    let password = PASSWORDS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|m| m.get(archive).cloned());
    fe_archive::Options {
        password,
        ..Default::default()
    }
}

/// Returns `Some(true)` if the supplied password was wrong, `Some(false)` if a password is required.
pub fn password_problem(e: &anyhow::Error) -> Option<bool> {
    e.chain()
        .find_map(|c| c.downcast_ref::<fe_archive::PasswordError>())
        .map(|p| matches!(p, fe_archive::PasswordError::Wrong))
}

/// Checks whether `archive` requires a password that we do not currently have cached.
pub fn needs_password_now(archive: &Path) -> bool {
    if options(archive).password.is_some() {
        return false;
    }
    fe_archive::needs_password(archive).unwrap_or(false)
}

// ---------- Cached archive listings (bounded LRU + entry budget) ----------

type Listing = Arc<Vec<fe_archive::ArchiveEntry>>;

const MAX_CACHED_ARCHIVES: usize = 8;
const MAX_CACHED_ENTRIES: usize = 250_000;

struct CachedListing {
    mtime: i64,
    last_used: u64,
    entries: Listing,
}

static LISTINGS: Mutex<Option<HashMap<PathBuf, CachedListing>>> = Mutex::new(None);
static LISTING_TICK: AtomicU64 = AtomicU64::new(1);

fn mtime_ms(p: &Path) -> i64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn forget(archive: &Path) {
    if let Some(c) = LISTINGS.lock().unwrap().as_mut() {
        c.remove(archive);
    }
}

fn listing(archive: &Path) -> anyhow::Result<Listing> {
    let m = mtime_ms(archive);
    {
        let mut g = LISTINGS.lock().unwrap();
        if let Some(entry) = g.as_mut().and_then(|c| c.get_mut(archive)) {
            if entry.mtime == m {
                entry.last_used = LISTING_TICK.fetch_add(1, Ordering::Relaxed);
                return Ok(entry.entries.clone());
            }
        }
    }
    let mut raw = fe_archive::list_with(archive, &options(archive))?;
    // Pre-normalize slashes once so browsing subfolders avoids per-entry String allocations.
    for e in &mut raw {
        if e.path.contains('\\') {
            e.path = e.path.replace('\\', "/");
        }
    }
    let l: Listing = Arc::new(raw);
    let mut g = LISTINGS.lock().unwrap();
    let c = g.get_or_insert_with(HashMap::new);
    let tick = LISTING_TICK.fetch_add(1, Ordering::Relaxed);
    c.insert(
        archive.to_path_buf(),
        CachedListing {
            mtime: m,
            last_used: tick,
            entries: l.clone(),
        },
    );
    // Evict least-recently-used archives until within archive count and entry-count budgets.
    while c.len() > 1
        && (c.len() > MAX_CACHED_ARCHIVES
            || c.values().map(|v| v.entries.len()).sum::<usize>() > MAX_CACHED_ENTRIES)
    {
        if let Some(oldest_key) = c
            .iter()
            .filter(|(k, _)| k.as_path() != archive)
            .min_by_key(|(_, v)| v.last_used)
            .map(|(k, _)| k.clone())
        {
            c.remove(&oldest_key);
        } else {
            break;
        }
    }
    Ok(l)
}

fn member_prefix(inner: &Path) -> String {
    let path = inner.to_string_lossy().replace('\\', "/");
    let mut prefix = path.trim_matches('/').to_string();
    if !prefix.is_empty() {
        prefix.push('/');
    }
    prefix
}

fn format_modified(ms: i64) -> String {
    if ms <= 0 {
        return "—".to_string();
    }
    DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "—".to_string())
}

/// Lists the direct children of `inner` inside `archive` as `FileEntry` items,
/// including implied parent directories.
pub fn list_inside(archive: &Path, inner: &Path) -> anyhow::Result<Vec<FileEntry>> {
    let entries = listing(archive)?;
    let prefix = member_prefix(inner);
    let base_dir = if inner.as_os_str().is_empty() {
        archive.to_path_buf()
    } else {
        archive.join(inner)
    };

    let mut out: BTreeMap<String, FileEntry> = BTreeMap::new();
    for e in entries.iter() {
        let Some(rest) = e
            .path
            .trim_matches('/')
            .strip_prefix(&prefix)
            .filter(|r| !r.is_empty())
        else {
            continue;
        };
        match rest.split_once('/') {
            Some((dir, _)) => {
                out.entry(dir.to_lowercase()).or_insert_with(|| {
                    FileEntry::new(dir.to_string(), base_dir.join(dir), EntryKind::Directory)
                        .modified_ms_set(e.modified_ms)
                        .modified_label(format_modified(e.modified_ms))
                        .attrs_set(attrs::DIRECTORY)
                });
            }
            None => {
                let kind = if e.is_dir {
                    EntryKind::Directory
                } else {
                    EntryKind::File
                };
                let mut entry_attrs = if e.is_dir {
                    attrs::DIRECTORY
                } else {
                    attrs::READONLY
                };
                if e.encrypted {
                    entry_attrs |= attrs::ENCRYPTED;
                }
                let mut fe = FileEntry::new(rest.to_string(), base_dir.join(rest), kind)
                    .modified_ms_set(e.modified_ms)
                    .modified_label(format_modified(e.modified_ms))
                    .attrs_set(entry_attrs);
                if !e.is_dir {
                    fe = fe.size_bytes(Some(e.size));
                }
                out.insert(rest.to_lowercase(), fe);
            }
        }
    }
    Ok(out.into_values().collect())
}

// ---------- Temp extraction for opening/copying items from archives ----------

fn temp_root() -> PathBuf {
    std::env::temp_dir().join("fileshelf-archive")
}

const TEMP_MAX_BYTES: u64 = 2 << 30;

fn folder_bytes(path: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for e in rd.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            total = total.saturating_add(folder_bytes(&e.path()));
        } else if kind.is_file() {
            if let Ok(m) = e.metadata() {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

fn clean_temp_async() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let last = LAST.load(Ordering::Relaxed);
    if now.saturating_sub(last) < 60_000
        || LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    std::thread::spawn(move || {
        let root = temp_root();
        let Ok(rd) = std::fs::read_dir(&root) else {
            return;
        };
        let old = std::time::Duration::from_secs(2 * 24 * 3600);
        let mut folders: Vec<(std::time::SystemTime, PathBuf, u64)> = Vec::new();
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if !m.is_dir() {
                continue;
            }
            let made = m
                .created()
                .or_else(|_| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if made.elapsed().is_ok_and(|a| a > old) {
                let _ = std::fs::remove_dir_all(e.path());
            } else {
                let bytes = folder_bytes(&e.path());
                folders.push((made, e.path(), bytes));
            }
        }
        folders.sort_by_key(|(t, _, _)| *t);
        let mut total: u64 = folders.iter().map(|(_, _, b)| *b).sum();
        for (_, path, bytes) in folders {
            if total <= TEMP_MAX_BYTES {
                break;
            }
            if std::fs::remove_dir_all(&path).is_ok() {
                total = total.saturating_sub(bytes);
            }
        }
    });
}

fn archive_temp_key(archive: &Path, mtime: i64) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in archive.to_string_lossy().to_lowercase().as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    for b in mtime.to_le_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Extracts `inner` from `archive` into a deterministic temp directory keyed by
/// `(archive_path, mtime)`, reusing an already-extracted file to avoid redundant SSD writes.
pub fn extract_member_to_temp(archive: &Path, inner: &Path) -> anyhow::Result<PathBuf> {
    clean_temp_async();
    let stem = archive
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    let key = archive_temp_key(archive, mtime_ms(archive));
    let dir = temp_root().join(format!("{stem}-{key:016x}"));
    let out = dir.join(inner);
    if out.is_file() {
        return Ok(out);
    }

    let mut opts = options(archive);
    opts.only = vec![inner.to_string_lossy().replace('\\', "/")];
    fe_archive::extract_with(archive, &dir, &opts, &mut |_| {}, &|| false)?;
    if !out.exists() {
        anyhow::bail!("Item not found in archive: {}", inner.display());
    }
    Ok(out)
}

/// Extracts multiple `inners` from `archive` into a temp directory for deferred drag-out
/// (`fe_win::dnd::drag_out_deferred`) and returns the extracted paths.
pub fn extract_members_to_temp(archive: &Path, inners: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    clean_temp_async();
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    let stem = archive
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let n = SERIAL.fetch_add(1, Ordering::Relaxed);
    let dir = temp_root().join(format!("{stem}-drag-{stamp:x}{n}"));

    let mut opts = options(archive);
    opts.only = inners
        .iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    if let Err(e) = fe_archive::extract_with(archive, &dir, &opts, &mut |_| {}, &|| false) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    let out: Vec<PathBuf> = inners
        .iter()
        .map(|inner| dir.join(inner))
        .filter(|p| p.exists())
        .collect();
    if out.is_empty() {
        let _ = std::fs::remove_dir_all(&dir);
        anyhow::bail!("No items were extracted from archive");
    }
    Ok(out)
}

/// Extracts selected `inners` from `archive` directly into `dest_dir` (flattening parent prefix
/// of the current inner directory so dropped items land directly inside `dest_dir`).
pub fn extract_members_to_dir(
    archive: &Path,
    inners: &[PathBuf],
    dest_dir: &Path,
) -> anyhow::Result<Vec<PathBuf>> {
    let extracted = extract_members_to_temp(archive, inners)?;
    let mut created = Vec::with_capacity(extracted.len());
    for src in extracted {
        if let Some(name) = src.file_name() {
            let dst = dest_dir.join(name);
            fe_win::fileops::transfer(fe_win::Transfer::Copy, std::slice::from_ref(&src), dest_dir)?;
            created.push(dst);
        }
    }
    Ok(created)
}
