//! Windows shell file operations (`IFileOperation`) with progress tracking, pause/cancel,
//! elevation retries, and Windows 11 edge-case handling.
//! All operations are blocking — invoke from a worker thread.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ABORT, ERROR_CANCELLED, HWND};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    GetFullPathNameW, MOVE_FILE_FLAGS, MoveFileExW,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_ACCESS_DENIED_DEST, COPYENGINE_E_ACCESS_DENIED_SRC,
    COPYENGINE_E_SHARING_VIOLATION_DEST, COPYENGINE_E_SHARING_VIOLATION_SRC,
    COPYENGINE_E_USER_CANCELLED, FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_NOERRORUI, FOF_RENAMEONCOLLISION, FOF_SILENT, FOFX_ADDUNDORECORD,
    FOFX_RECYCLEONDELETE, FOFX_SHOWELEVATIONPROMPT, FileOperation, IFileOperation,
    IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, IsWindow};
use windows::core::PCWSTR;
use windows_core::{HRESULT, Ref, implement};

use crate::shell::{ensure_com, notify_updated};
use crate::wide::{long_path, shell_name, wide};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    Copy,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Rename,
    PermanentDelete,
    RecycleDelete,
    Copy,
    Move,
}

impl Op {
    pub fn what(self) -> &'static str {
        match self {
            Op::Rename => "Renaming",
            Op::PermanentDelete => "Deleting items permanently",
            Op::RecycleDelete => "Moving to the Recycle Bin",
            Op::Copy => "Copying",
            Op::Move => "Moving",
        }
    }
}

/// Returned when a shell-only operation is requested while no Windows shell window is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoShellEngine {
    pub op: Op,
}

impl std::fmt::Display for NoShellEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} requires the Windows shell (Explorer), and no shell is running. Nothing was changed.",
            self.op.what()
        )
    }
}

impl std::error::Error for NoShellEngine {}

/// Returned when `IFileOperation` fails to signal life within `START_LIMIT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineStalled {
    pub op: Op,
    pub waited: Duration,
}

impl std::fmt::Display for EngineStalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The Windows file engine did not start within {} s ({}).",
            self.waited.as_secs(),
            self.op.what()
        )
    }
}

impl std::error::Error for EngineStalled {}

/// Returned when an item is held open by another process.
#[derive(Debug)]
pub struct InUse;

impl std::fmt::Display for InUse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the item is open in another program")
    }
}

impl std::error::Error for InUse {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    Delete,
    Move,
}

#[derive(Debug, Clone)]
pub struct HeldSkipped {
    pub held: Held,
    pub left: Vec<PathBuf>,
}

impl std::fmt::Display for HeldSkipped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let verb = if self.held == Held::Delete {
            "deleted"
        } else {
            "moved"
        };
        write!(
            f,
            "{} item(s) skipped because another program has them open; the rest were {verb}",
            self.left.len()
        )
    }
}

impl std::error::Error for HeldSkipped {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRoom {
    Retry,
    Anyway,
    Cancel,
}

/// Returned when a folder is asked to be copied/moved into itself or one of its own subfolders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntoOwnFolder {
    pub folder: PathBuf,
}

impl std::fmt::Display for IntoOwnFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The destination folder is a subfolder of the source folder ({}). Nothing was changed.",
            self.folder.display()
        )
    }
}

impl std::error::Error for IntoOwnFolder {}

// -----------------------------------------------------------------------------
// Dialog owner & shell presence watchdog
// -----------------------------------------------------------------------------

static DIALOG_OWNER: AtomicIsize = AtomicIsize::new(0);

/// Remember the active app window handle so UAC / access-denied / conflict dialogs
/// appear in front of the app instead of behind it.
pub fn set_dialog_owner(hwnd: isize) {
    DIALOG_OWNER.store(hwnd, Ordering::Relaxed);
}

pub fn shell_present() -> bool {
    !unsafe { GetShellWindow() }.0.is_null()
}

const START_LIMIT: Duration = Duration::from_secs(60);

struct Life {
    started: AtomicBool,
    born: Instant,
    beat_ms: AtomicU64,
}

impl Life {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: AtomicBool::new(false),
            born: Instant::now(),
            beat_ms: AtomicU64::new(0),
        })
    }

    fn beat(&self) {
        let ms = self.born.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.beat_ms.store(ms, Ordering::Relaxed);
    }

    fn signal(&self) {
        self.beat();
        self.started.store(true, Ordering::Release);
    }

    fn stalled(&self) -> bool {
        if self.started.load(Ordering::Acquire) {
            return false;
        }
        let last = self.beat_ms.load(Ordering::Relaxed);
        let now = self.born.elapsed().as_millis().min(u64::MAX as u128) as u64;
        Duration::from_millis(now.saturating_sub(last)) >= START_LIMIT
    }
}

fn supervise<T: Send + 'static>(
    op: Op,
    life: Arc<Life>,
    job: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<anyhow::Result<T>>(1);
    std::thread::Builder::new()
        .name(format!("fe-fileop-{op:?}"))
        .spawn(move || {
            let _ = tx.send(job());
        })?;
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(res) => return res,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if life.stalled() {
                    return Err(EngineStalled {
                        op,
                        waited: START_LIMIT,
                    }
                    .into());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                anyhow::bail!("file operation worker exited unexpectedly");
            }
        }
    }
}

fn needs_shell(op: Op) -> anyhow::Result<()> {
    if !shell_present() {
        return Err(NoShellEngine { op }.into());
    }
    Ok(())
}

fn item(p: &Path) -> anyhow::Result<IShellItem> {
    let w = shell_name(p);
    let it: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)? };
    Ok(it)
}

/// Create a configured `IFileOperation` instance with the registered dialog owner window.
pub fn new_op(flags: u32) -> anyhow::Result<IFileOperation> {
    ensure_com();
    let op: IFileOperation = unsafe { CoCreateInstance(&FileOperation, None, CLSCTX_ALL)? };
    unsafe { op.SetOperationFlags(FILEOPERATION_FLAGS(flags))? };
    let owner = DIALOG_OWNER.load(Ordering::Relaxed);
    if owner != 0 {
        let hwnd = HWND(owner as *mut _);
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            let _ = unsafe { op.SetOwnerWindow(hwnd) };
        }
    }
    Ok(op)
}

// -----------------------------------------------------------------------------
// Progress tracking & COM sink
// -----------------------------------------------------------------------------

#[derive(Default)]
pub struct ByteProgress {
    done: AtomicU64,
    total: AtomicU64,
}

impl ByteProgress {
    pub fn set(&self, done: u64, total: u64) {
        // Store total before done so readers never observe done > total.
        self.total.store(total, Ordering::Relaxed);
        self.done.store(done.min(total), Ordering::Relaxed);
    }

    pub fn get(&self) -> (u64, u64) {
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        (done.min(total), total)
    }
}

pub struct Tracker {
    pub bytes: Arc<ByteProgress>,
    pub on_progress: Box<dyn Fn(u32, u32, Option<String>) + Send + Sync>,
    pub cancel: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    /// `(source, created_or_recycle_path)` pairs for building undo records.
    pub results: std::sync::Mutex<Vec<(PathBuf, PathBuf)>>,
    pub failures: std::sync::Mutex<Vec<(HRESULT, Option<PathBuf>)>>,
    pub limit: AtomicU64,
    pub verify: AtomicU8,
    #[allow(clippy::type_complexity)]
    pub in_use: Option<Box<dyn Fn(&[PathBuf], Held) -> bool + Send + Sync>>,
    #[allow(clippy::type_complexity)]
    pub no_room: Option<Box<dyn Fn(&Path, u64, u64) -> NoRoom + Send + Sync>>,
    pub retitle: Option<Box<dyn Fn(String) + Send + Sync>>,
}

impl Tracker {
    pub fn new(
        on_progress: Box<dyn Fn(u32, u32, Option<String>) + Send + Sync>,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            bytes: Default::default(),
            on_progress,
            cancel,
            paused: Default::default(),
            results: Default::default(),
            failures: Default::default(),
            limit: Default::default(),
            verify: Default::default(),
            in_use: None,
            no_room: None,
            retitle: None,
        }
    }
}

fn quiet_tracker() -> Arc<Tracker> {
    Arc::new(Tracker::new(
        Box::new(|_, _, _| {}),
        Arc::new(AtomicBool::new(false)),
    ))
}

fn fs_path(item: Ref<IShellItem>) -> Option<PathBuf> {
    let it = item.as_ref()?;
    unsafe {
        let p = it.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

#[implement(IFileOperationProgressSink)]
struct Sink {
    tracker: Arc<Tracker>,
    last: std::sync::Mutex<(u32, u32)>,
    life: Arc<Life>,
}

impl Sink {
    fn check(&self) -> windows_core::Result<()> {
        self.life.signal();
        while self.tracker.paused.load(Ordering::Relaxed)
            && !self.tracker.cancel.load(Ordering::Relaxed)
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        if self.tracker.cancel.load(Ordering::Relaxed) {
            Err(E_ABORT.into())
        } else {
            Ok(())
        }
    }

    fn record(&self, hr: HRESULT, src: Ref<IShellItem>, created: Ref<IShellItem>) {
        if hr.is_err() {
            self.tracker
                .failures
                .lock()
                .unwrap()
                .push((hr, fs_path(src)));
            return;
        }
        if let (Some(a), Some(b)) = (fs_path(src), fs_path(created)) {
            self.tracker.results.lock().unwrap().push((a, b));
        }
    }

    fn item(&self, item: Ref<IShellItem>) {
        if let Some(it) = item.as_ref()
            && let Ok(name) = unsafe { it.GetDisplayName(SIGDN_NORMALDISPLAY) }
        {
            let s = unsafe { name.to_string().unwrap_or_default() };
            unsafe { CoTaskMemFree(Some(name.0 as *const _)) };
            let (t, d) = *self.last.lock().unwrap();
            (self.tracker.on_progress)(t, d, Some(s));
        }
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows_core::Result<()> {
        self.life.signal();
        Ok(())
    }
    fn FinishOperations(&self, _hr: HRESULT) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _f: u32,
        item: Ref<IShellItem>,
        _n: &PCWSTR,
    ) -> windows_core::Result<()> {
        self.item(item);
        self.check()
    }
    fn PostRenameItem(
        &self,
        _f: u32,
        i: Ref<IShellItem>,
        _n: &PCWSTR,
        hr: HRESULT,
        _c: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        if hr.is_err() {
            self.tracker.failures.lock().unwrap().push((hr, fs_path(i)));
        }
        self.check()
    }
    fn PreMoveItem(
        &self,
        _f: u32,
        item: Ref<IShellItem>,
        _d: Ref<IShellItem>,
        _n: &PCWSTR,
    ) -> windows_core::Result<()> {
        self.item(item);
        self.check()
    }
    fn PostMoveItem(
        &self,
        _f: u32,
        i: Ref<IShellItem>,
        _d: Ref<IShellItem>,
        _n: &PCWSTR,
        hr: HRESULT,
        c: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        self.record(hr, i, c);
        self.check()
    }
    fn PreCopyItem(
        &self,
        _f: u32,
        item: Ref<IShellItem>,
        _d: Ref<IShellItem>,
        _n: &PCWSTR,
    ) -> windows_core::Result<()> {
        self.item(item);
        self.check()
    }
    fn PostCopyItem(
        &self,
        _f: u32,
        i: Ref<IShellItem>,
        _d: Ref<IShellItem>,
        _n: &PCWSTR,
        hr: HRESULT,
        c: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        self.record(hr, i, c);
        self.check()
    }
    fn PreDeleteItem(&self, _f: u32, item: Ref<IShellItem>) -> windows_core::Result<()> {
        self.item(item);
        self.check()
    }
    fn PostDeleteItem(
        &self,
        _f: u32,
        i: Ref<IShellItem>,
        hr: HRESULT,
        c: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        self.record(hr, i, c);
        self.check()
    }
    fn PreNewItem(
        &self,
        _f: u32,
        _d: Ref<IShellItem>,
        _n: &PCWSTR,
    ) -> windows_core::Result<()> {
        self.check()
    }
    fn PostNewItem(
        &self,
        _f: u32,
        _d: Ref<IShellItem>,
        _n: &PCWSTR,
        _t: &PCWSTR,
        _a: u32,
        _hr: HRESULT,
        _c: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        self.check()
    }
    fn UpdateProgress(&self, total: u32, done: u32) -> windows_core::Result<()> {
        *self.last.lock().unwrap() = (total, done);
        (self.tracker.on_progress)(total, done, None);
        self.check()
    }
    fn ResetTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
}

fn perform_tracked(
    op: &IFileOperation,
    tracker: Arc<Tracker>,
    life: Arc<Life>,
) -> anyhow::Result<bool> {
    let sink: IFileOperationProgressSink = Sink {
        tracker: tracker.clone(),
        last: std::sync::Mutex::new((0, 0)),
        life,
    }
    .into();
    let cookie = unsafe { op.Advise(&sink)? };
    let r = (|| -> anyhow::Result<bool> {
        unsafe {
            op.PerformOperations()?;
            Ok(!op.GetAnyOperationsAborted()?.as_bool())
        }
    })();
    unsafe {
        let _ = op.Unadvise(cookie);
    }
    if tracker.cancel.load(Ordering::Relaxed) {
        return Ok(false);
    }
    r
}

// -----------------------------------------------------------------------------
// Error classification & quiet-pass retry logic
// -----------------------------------------------------------------------------

pub fn in_use(hr: HRESULT) -> bool {
    const SHARING_VIOLATION: HRESULT = HRESULT(0x80070020_u32 as i32);
    const LOCK_VIOLATION: HRESULT = HRESULT(0x80070021_u32 as i32);
    [
        SHARING_VIOLATION,
        LOCK_VIOLATION,
        COPYENGINE_E_SHARING_VIOLATION_SRC,
        COPYENGINE_E_SHARING_VIOLATION_DEST,
    ]
    .contains(&hr)
}

fn declined(hr: HRESULT) -> bool {
    hr == ERROR_CANCELLED.to_hresult() || hr == COPYENGINE_E_USER_CANCELLED
}

fn needs_rights(hr: HRESULT) -> bool {
    hr == COPYENGINE_E_ACCESS_DENIED_SRC
        || hr == COPYENGINE_E_ACCESS_DENIED_DEST
        || hr == HRESULT(0x80070005_u32 as i32)
        || hr == HRESULT(0x800702E4_u32 as i32)
}

fn final_after_quiet(aborted: bool, failures: &[HRESULT]) -> bool {
    if failures.iter().any(|h| declined(*h)) {
        return true;
    }
    aborted && !failures.iter().any(|h| needs_rights(*h) || in_use(*h))
}

fn quietly(
    mut items: Vec<PathBuf>,
    held: Held,
    retry_extra: u32,
    tracker: Arc<Tracker>,
    run: impl Fn(&[PathBuf], u32, Arc<Tracker>) -> anyhow::Result<bool>,
) -> anyhow::Result<bool> {
    loop {
        tracker.failures.lock().unwrap().clear();
        let r = run(&items, FOF_NOERRORUI.0 as u32, tracker.clone());
        let failures = std::mem::take(&mut *tracker.failures.lock().unwrap());
        if failures.is_empty() || tracker.cancel.load(Ordering::Relaxed) {
            return r;
        }
        let codes: Vec<HRESULT> = failures.iter().map(|(h, _)| *h).collect();
        if final_after_quiet(matches!(&r, Ok(false)), &codes) {
            return r;
        }
        let left: Vec<PathBuf> = items
            .iter()
            .filter(|p| std::fs::symlink_metadata(p).is_ok())
            .cloned()
            .collect();
        if left.is_empty() {
            return r;
        }
        if failures.iter().any(|(h, _)| in_use(*h))
            && let Some(ask) = &tracker.in_use
        {
            if ask(&left, held) {
                items = left;
                continue;
            }
            if tracker.cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            return Err(HeldSkipped { held, left }.into());
        }
        return run(&left, retry_extra, tracker);
    }
}

fn recycle_flags() -> u32 {
    FOF_ALLOWUNDO.0 as u32
        | FOFX_RECYCLEONDELETE.0
        | FOFX_ADDUNDORECORD.0
        | FOF_NOCONFIRMATION.0 as u32
}

// -----------------------------------------------------------------------------
// Public operations
// -----------------------------------------------------------------------------

/// Copy `sources` into `dest_dir` with explicit `FOF_*` flags.
pub fn shell_copy(sources: &[PathBuf], dest_dir: &Path, flags: u32) -> anyhow::Result<()> {
    needs_shell(Op::Copy)?;
    let (sources, dest_dir) = (sources.to_vec(), dest_dir.to_path_buf());
    let life = Life::new();
    let seen = life.clone();
    supervise(Op::Copy, life, move || {
        let op = new_op(flags)?;
        let dest = item(&dest_dir)?;
        for s in &sources {
            let it = item(s)?;
            seen.beat();
            unsafe { op.CopyItem(&it, &dest, PCWSTR::null(), None)? };
        }
        anyhow::ensure!(
            perform_tracked(&op, quiet_tracker(), seen)?,
            "the copy was aborted"
        );
        Ok(())
    })
}

/// Copy or move `sources` into `dest_dir`.
pub fn transfer(kind: Transfer, sources: &[PathBuf], dest_dir: &Path) -> anyhow::Result<bool> {
    refuse_into_own_folder(sources, dest_dir)?;
    let same_dir = sources.iter().all(|s| s.parent() == Some(dest_dir));
    if kind == Transfer::Move && same_dir {
        return Ok(true);
    }
    let mut flags = FOF_ALLOWUNDO.0 as u32 | FOF_NOCONFIRMMKDIR.0 as u32 | FOFX_ADDUNDORECORD.0;
    if same_dir {
        flags |= FOF_RENAMEONCOLLISION.0 as u32;
    }
    transfer_through_engine(kind, sources, dest_dir, flags, quiet_tracker())
}

/// Tracked copy or move with `FOF_SILENT` (app shows its own progress window).
pub fn transfer_tracked(
    kind: Transfer,
    sources: &[PathBuf],
    dest_dir: &Path,
    tracker: Arc<Tracker>,
) -> anyhow::Result<bool> {
    refuse_into_own_folder(sources, dest_dir)?;
    let same_dir = sources.iter().all(|s| s.parent() == Some(dest_dir));
    if kind == Transfer::Move && same_dir {
        return Ok(true);
    }
    let mut flags = FOF_ALLOWUNDO.0 as u32
        | FOF_NOCONFIRMMKDIR.0 as u32
        | FOFX_ADDUNDORECORD.0
        | FOF_SILENT.0 as u32;
    if same_dir {
        flags |= FOF_RENAMEONCOLLISION.0 as u32;
    }
    transfer_through_engine(kind, sources, dest_dir, flags, tracker)
}

/// Tracked copy or move with pre-resolved per-item target names and `FOF_NOCONFIRMATION`
/// so the Windows shell never opens its own replace/merge confirmation dialog after the app's
/// conflict dialog has already resolved collisions.
/// Each entry in `plan` is `(source_path, optional_new_filename)`.
pub fn transfer_tracked_plan(
    kind: Transfer,
    plan: &[(PathBuf, Option<String>)],
    dest_dir: &Path,
    tracker: Arc<Tracker>,
) -> anyhow::Result<bool> {
    let sources: Vec<PathBuf> = plan.iter().map(|(s, _)| s.clone()).collect();
    refuse_into_own_folder(&sources, dest_dir)?;
    let op_kind = if kind == Transfer::Copy {
        Op::Copy
    } else {
        Op::Move
    };
    needs_shell(op_kind)?;

    let flags = FOF_ALLOWUNDO.0 as u32
        | FOF_NOCONFIRMMKDIR.0 as u32
        | FOFX_ADDUNDORECORD.0
        | FOF_SILENT.0 as u32
        | FOF_NOCONFIRMATION.0 as u32;

    let plan = plan.to_vec();
    let dest_dir = dest_dir.to_path_buf();
    let life = Life::new();
    let seen = life.clone();
    supervise(op_kind, life, move || {
        let op = new_op(flags)?;
        let dest = item(&dest_dir)?;
        for (src, new_name) in &plan {
            let it = item(src)?;
            seen.beat();
            let new_name_wide = new_name.as_deref().map(|n| wide(OsStr::new(n)));
            let psz_new = new_name_wide
                .as_ref()
                .map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
            unsafe {
                match kind {
                    Transfer::Copy => op.CopyItem(&it, &dest, psz_new, None)?,
                    Transfer::Move => op.MoveItem(&it, &dest, psz_new, None)?,
                }
            }
        }
        perform_tracked(&op, tracker, seen)
    })
}

fn transfer_through_engine(
    kind: Transfer,
    sources: &[PathBuf],
    dest_dir: &Path,
    flags: u32,
    tracker: Arc<Tracker>,
) -> anyhow::Result<bool> {
    let op_kind = if kind == Transfer::Copy {
        Op::Copy
    } else {
        Op::Move
    };
    needs_shell(op_kind)?;
    let run = move |sources: &[PathBuf], extra: u32, tracker: Arc<Tracker>| {
        let (sources, dest_dir) = (sources.to_vec(), dest_dir.to_path_buf());
        let life = Life::new();
        let seen = life.clone();
        supervise(op_kind, life, move || {
            let op = new_op(flags | extra)?;
            let dest = item(&dest_dir)?;
            for s in &sources {
                let it = item(s)?;
                seen.beat();
                unsafe {
                    match kind {
                        Transfer::Copy => op.CopyItem(&it, &dest, PCWSTR::null(), None)?,
                        Transfer::Move => op.MoveItem(&it, &dest, PCWSTR::null(), None)?,
                    }
                }
            }
            perform_tracked(&op, tracker, seen)
        })
    };
    match kind {
        Transfer::Move if tracker.in_use.is_some() => {
            quietly(sources.to_vec(), Held::Move, 0, tracker, run)
        }
        _ => run(sources, 0, tracker),
    }
}

/// Delete to Recycle Bin (`permanent = false`) or permanently (`permanent = true`).
pub fn delete(paths: &[PathBuf], permanent: bool) -> anyhow::Result<bool> {
    let flags = if permanent { 0 } else { recycle_flags() };
    delete_through_engine(paths, permanent, flags, quiet_tracker())
}

/// Tracked delete with `FOF_SILENT` (app handles its own confirmation and progress window).
pub fn delete_tracked(
    paths: &[PathBuf],
    permanent: bool,
    tracker: Arc<Tracker>,
) -> anyhow::Result<bool> {
    let mut flags = if permanent {
        FOF_NOCONFIRMATION.0 as u32
    } else {
        recycle_flags()
    };
    flags |= FOF_SILENT.0 as u32;
    delete_through_engine(paths, permanent, flags, tracker)
}

fn delete_through_engine(
    paths: &[PathBuf],
    permanent: bool,
    flags: u32,
    tracker: Arc<Tracker>,
) -> anyhow::Result<bool> {
    let rest: Vec<PathBuf>;
    let paths = if permanent && paths.iter().any(|p| device_named(p)) {
        for p in paths.iter().filter(|p| device_named(p)) {
            remove_device_named(p)?;
            if let Some(dir) = p.parent() {
                notify_updated(dir);
            }
        }
        rest = paths
            .iter()
            .filter(|p| !device_named(p))
            .cloned()
            .collect();
        if rest.is_empty() {
            return Ok(true);
        }
        &rest[..]
    } else {
        paths
    };

    let op_kind = if permanent {
        Op::PermanentDelete
    } else {
        Op::RecycleDelete
    };

    if !shell_present() {
        if permanent {
            for p in paths {
                if tracker.cancel.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                remove_device_named(p)?;
            }
            return Ok(true);
        }
        return Err(NoShellEngine { op: op_kind }.into());
    }

    let run = move |paths: &[PathBuf], extra: u32, tracker: Arc<Tracker>| {
        let paths = paths.to_vec();
        let life = Life::new();
        let seen = life.clone();
        supervise(op_kind, life, move || {
            let op = new_op(flags | extra)?;
            for p in &paths {
                unsafe { op.DeleteItem(&item(p)?, None)? };
                seen.beat();
            }
            perform_tracked(&op, tracker, seen)
        })
    };

    let confirm = if permanent {
        FOF_NOCONFIRMATION.0 as u32
    } else {
        0
    };
    let retry = confirm | FOFX_SHOWELEVATIONPROMPT.0;
    if tracker.in_use.is_some() {
        quietly(paths.to_vec(), Held::Delete, retry, tracker, run)
    } else {
        run(paths, 0, tracker)
    }
}

/// Rename a file or folder via `IFileOperation` (with `FOF_SILENT` so focus is never stolen),
/// falling back to `rename_no_replace` if no Windows shell is running.
pub fn rename(path: &Path, new_name: &str) -> anyhow::Result<bool> {
    if !shell_present() {
        let to = path.with_file_name(new_name);
        rename_no_replace(path, &to)?;
        return Ok(true);
    }
    let tracker = quiet_tracker();
    let quiet = {
        let (path, new_name, tracker) = (
            path.to_path_buf(),
            new_name.to_string(),
            tracker.clone(),
        );
        let life = Life::new();
        let seen = life.clone();
        supervise(Op::Rename, life, move || {
            rename_op(&path, &new_name, FOF_NOERRORUI.0 as u32, tracker, seen)
        })
    };
    let failures = tracker.failures.lock().unwrap().clone();
    match quiet {
        Ok(true) if failures.is_empty() => Ok(true),
        Err(e)
            if failures.iter().any(|(h, _)| in_use(*h))
                || e.downcast_ref::<windows::core::Error>()
                    .is_some_and(|w| in_use(w.code())) =>
        {
            Err(InUse.into())
        }
        _ if failures.iter().any(|(h, _)| in_use(*h)) => Err(InUse.into()),
        Ok(false) if failures.is_empty() => Ok(false),
        _ => {
            let (path, new_name) = (path.to_path_buf(), new_name.to_string());
            let life = Life::new();
            let seen = life.clone();
            supervise(Op::Rename, life, move || {
                rename_op(&path, &new_name, 0, quiet_tracker(), seen)
            })
        }
    }
}

fn rename_op(
    path: &Path,
    new_name: &str,
    extra: u32,
    tracker: Arc<Tracker>,
    life: Arc<Life>,
) -> anyhow::Result<bool> {
    let op = new_op(
        FOF_ALLOWUNDO.0 as u32 | FOFX_ADDUNDORECORD.0 | FOF_SILENT.0 as u32 | extra,
    )?;
    let w = wide(OsStr::new(new_name));
    unsafe { op.RenameItem(&item(path)?, PCWSTR(w.as_ptr()), None)? };
    perform_tracked(&op, tracker, life)
}

/// Rename via `MoveFileExW` with flags `0` so it fails instead of silently replacing an existing
/// target (unlike `std::fs::rename` on Windows).
pub fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let (a, b) = (long_path(from), long_path(to));
    unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVE_FILE_FLAGS(0)) }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

/// Create a unique folder (`name`, `name (2)`, …), falling back to `IFileOperation::NewItem`
/// on `PermissionDenied` so UAC elevation works in protected directories like `Program Files`.
pub fn new_folder(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    let p = unique_name(dir, name, "");
    match std::fs::create_dir(&p) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            new_item_by_shell(&p, true)?
        }
        r => r?,
    }
    Ok(p)
}

/// Create a batch of relative directory paths under `dir`, falling back to `IFileOperation::NewItem`
/// on `PermissionDenied` for UAC-protected locations.
///
/// Returns the highest-level **newly created** directories (so Undo deletes only what this call
/// created and never touches pre-existing parent folders) along with the top-level folders in `dir`
/// to select in the UI.
pub fn new_folders(
    dir: &Path,
    rel_paths: &[PathBuf],
) -> anyhow::Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    let mut created_roots: Vec<PathBuf> = Vec::new();
    let mut top_level: Vec<PathBuf> = Vec::new();

    for rel in rel_paths {
        let mut cur = dir.to_path_buf();
        let mut branch_created_root: Option<PathBuf> = None;
        let mut first_in_dir: Option<PathBuf> = None;

        for comp in rel.components() {
            cur.push(comp);
            if first_in_dir.is_none() {
                first_in_dir = Some(cur.clone());
            }
            if cur.exists() {
                if !cur.is_dir() {
                    anyhow::bail!("A file already exists at {}", cur.display());
                }
                continue;
            }
            match std::fs::create_dir(&cur) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    new_item_by_shell(&cur, true)?;
                }
                Err(e) => return Err(e.into()),
            }
            if branch_created_root.is_none() {
                branch_created_root = Some(cur.clone());
            }
        }

        if let Some(root) = branch_created_root {
            if !created_roots.iter().any(|existing| root.starts_with(existing)) {
                created_roots.push(root);
            }
        }
        if let Some(top) = first_in_dir {
            if !top_level.iter().any(|existing| existing == &top) {
                top_level.push(top);
            }
        }
    }

    Ok((created_roots, top_level))
}

/// Snapshot the subdirectory structure of `sources` into deduplicated relative leaf paths
/// rooted at each source directory's own name (e.g. `ProjectA\src\core`).
///
/// Reparse points (junctions / symlinks) are skipped to prevent loops, and total expanded
/// leaf paths are capped at [`fe_core::MAX_EXPANDED_FOLDERS`].
pub fn snapshot_folder_structure(sources: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    fn walk(
        abs_dir: &Path,
        rel_dir: &Path,
        out: &mut Vec<PathBuf>,
        limit: usize,
    ) -> anyhow::Result<()> {
        let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
        let Ok(entries) = std::fs::read_dir(abs_dir) else {
            if out.len() >= limit {
                anyhow::bail!("Too many folders (maximum {limit} paths).");
            }
            out.push(rel_dir.to_path_buf());
            return Ok(());
        };

        for entry in entries.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                continue;
            }
            if !meta.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            subdirs.push((name, entry.path()));
        }

        subdirs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

        if subdirs.is_empty() {
            if out.len() >= limit {
                anyhow::bail!("Too many folders (maximum {limit} paths).");
            }
            out.push(rel_dir.to_path_buf());
        } else {
            for (name, child_abs) in subdirs {
                let mut child_rel = rel_dir.to_path_buf();
                child_rel.push(&name);
                walk(&child_abs, &child_rel, out, limit)?;
            }
        }
        Ok(())
    }

    let mut out = Vec::new();
    for src in sources {
        if !src.is_dir() {
            continue;
        }
        let Some(root_name) = src.file_name() else {
            continue;
        };
        let rel = PathBuf::from(root_name);
        walk(src, &rel, &mut out, fe_core::MAX_EXPANDED_FOLDERS)?;
    }

    Ok(out)
}

/// Create a unique empty file (`name.txt`, `name (2).txt`, …), falling back to `IFileOperation::NewItem`
/// on `PermissionDenied`.
pub fn new_text_file(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    let p = unique_name(dir, name, ".txt");
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)
    {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            new_item_by_shell(&p, false)?
        }
        r => drop(r?),
    }
    Ok(p)
}

fn new_item_by_shell(p: &Path, folder: bool) -> anyhow::Result<()> {
    needs_shell(Op::Copy)?;
    let dir = p
        .parent()
        .ok_or_else(|| anyhow::anyhow!("no parent folder"))?
        .to_path_buf();
    let name = wide(p.file_name().unwrap_or_default());
    let target = p.to_path_buf();
    let life = Life::new();
    let seen = life.clone();
    supervise(Op::Copy, life, move || {
        let op = new_op(FOF_NOCONFIRMMKDIR.0 as u32)?;
        let attrs = if folder {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        unsafe {
            op.NewItem(&item(&dir)?, attrs.0, PCWSTR(name.as_ptr()), PCWSTR::null(), None)?;
        }
        anyhow::ensure!(
            perform_tracked(&op, quiet_tracker(), seen)?,
            "creating the new item was cancelled"
        );
        anyhow::ensure!(target.exists(), "the new item was not created");
        Ok(())
    })
}

/// Create a folder inside a virtual shell namespace (e.g., MTP devices).
pub fn new_folder_in_shell(parsing: &str, name: &str) -> anyhow::Result<bool> {
    needs_shell(Op::Copy)?;
    let dir = PathBuf::from(parsing);
    let name = wide(OsStr::new(name));
    let life = Life::new();
    let seen = life.clone();
    supervise(Op::Copy, life, move || {
        let op = new_op(FOF_NOCONFIRMMKDIR.0 as u32)?;
        unsafe {
            op.NewItem(
                &item(&dir)?,
                FILE_ATTRIBUTE_DIRECTORY.0,
                PCWSTR(name.as_ptr()),
                PCWSTR::null(),
                None,
            )?;
        }
        perform_tracked(&op, quiet_tracker(), seen)
    })
}

pub fn unique_name(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}{ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

// -----------------------------------------------------------------------------
// Device names & self-containment checks
// -----------------------------------------------------------------------------

/// Detect reserved Windows device names (`nul`, `con`, `aux`, `com1`…) via `GetFullPathNameW`.
pub fn device_named(p: &Path) -> bool {
    let w = wide(p.as_os_str());
    let dev: Vec<u16> = r"\\.\".encode_utf16().collect();
    let verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    if !p.is_absolute() || w.starts_with(&dev) || w.starts_with(&verbatim) {
        return false;
    }
    let mut full = [0u16; 16];
    let n = unsafe { GetFullPathNameW(PCWSTR(w.as_ptr()), Some(&mut full), None) } as usize;
    n > 0 && n < full.len() && full.starts_with(&dev)
}

fn remove_device_named(p: &Path) -> std::io::Result<()> {
    let mut w = long_path(p);
    w.pop(); // trailing NUL
    let p = PathBuf::from(std::ffi::OsString::from_wide(&w));
    if std::fs::symlink_metadata(&p)?.is_dir() {
        std::fs::remove_dir_all(&p)
    } else {
        std::fs::remove_file(&p)
    }
}

fn plain_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
    };
    s.trim_end_matches('\\').to_lowercase()
}

/// Pure name-based check for whether `inner` is `outer` or lies inside it.
pub fn name_inside(inner: &Path, outer: &Path) -> bool {
    let (i, o) = (plain_key(inner), plain_key(outer));
    i == o || i.strip_prefix(&o).is_some_and(|rest| rest.starts_with('\\'))
}

fn resolved(p: &Path) -> PathBuf {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(real) = std::fs::canonicalize(&cur) {
            return tail.iter().rev().fold(real, |acc, n| acc.join(n));
        }
        match (
            cur.file_name().map(|n| n.to_os_string()),
            cur.parent().map(|d| d.to_path_buf()),
        ) {
            (Some(n), Some(d)) if !d.as_os_str().is_empty() => {
                tail.push(n);
                cur = d;
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// Check whether `dest_dir` is `src` or inside it, resolving symlinks/junctions/`subst`/8.3 names.
pub fn lands_inside(dest_dir: &Path, src: &Path) -> bool {
    if name_inside(dest_dir, src) {
        return true;
    }
    match std::fs::symlink_metadata(src) {
        Ok(m)
            if m.is_dir()
                && (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0 =>
        {
            name_inside(&resolved(dest_dir), &resolved(src))
        }
        _ => false,
    }
}

/// Refuse copying or moving any source folder into itself or one of its own subfolders.
pub fn refuse_into_own_folder(sources: &[PathBuf], dest_dir: &Path) -> anyhow::Result<()> {
    for s in sources {
        let is_dir = std::fs::symlink_metadata(s)
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if is_dir && lands_inside(dest_dir, s) {
            return Err(IntoOwnFolder { folder: s.clone() }.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_inside_handles_case_slashes_and_prefixes() {
        let p = Path::new;
        assert!(name_inside(p(r"C:\a"), p(r"C:\a")));
        assert!(name_inside(p(r"C:\a\b\c"), p(r"C:\a")));
        assert!(!name_inside(p(r"C:\ab"), p(r"C:\a")));
        assert!(!name_inside(p(r"C:\a"), p(r"C:\a\b")));
        assert!(name_inside(p(r"c:\A\b"), p(r"C:\a")));
        assert!(name_inside(p(r"C:\a\b"), p(r"C:\a\")));
        assert!(name_inside(p("C:/a/b"), p(r"C:\a")));
        assert!(name_inside(p(r"\\?\C:\a\b"), p(r"C:\a")));
        assert!(name_inside(p(r"\\?\UNC\nas\share\a\b"), p(r"\\NAS\share\a")));
        assert!(!name_inside(p(r"D:\a\b"), p(r"C:\a")));
    }

    #[test]
    fn refuse_into_own_folder_blocks_subfolders_and_allows_files() {
        let base = std::env::temp_dir().join(format!("fe-intoself-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("a").join("sub")).unwrap();
        std::fs::create_dir_all(base.join("other")).unwrap();
        std::fs::write(base.join("a").join("f.txt"), "x").unwrap();
        let a = base.join("a");

        assert!(lands_inside(&a.join("sub").join("..").join("sub"), &a));
        assert!(lands_inside(&a.join("sub").join("new").join("deeper"), &a));
        assert!(!lands_inside(&base.join("other"), &a));
        assert!(!lands_inside(&base, &a));

        let err = refuse_into_own_folder(&[a.clone()], &a.join("sub")).unwrap_err();
        assert!(err.downcast_ref::<IntoOwnFolder>().is_some());
        assert!(refuse_into_own_folder(&[a.join("f.txt")], &a).is_ok());
        assert!(refuse_into_own_folder(&[a.clone()], &base.join("other")).is_ok());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn final_after_quiet_distinguishes_user_cancel_from_elevation_or_in_use() {
        let denied_src = HRESULT(0x80270021_u32 as i32);
        assert!(!final_after_quiet(true, &[denied_src]));
        assert!(!final_after_quiet(true, &[HRESULT(0x80070005_u32 as i32)]));
        assert!(!final_after_quiet(true, &[HRESULT(0x80070020_u32 as i32)]));
        assert!(final_after_quiet(true, &[COPYENGINE_E_USER_CANCELLED]));
        assert!(final_after_quiet(false, &[ERROR_CANCELLED.to_hresult()]));
        assert!(final_after_quiet(true, &[HRESULT(0x80004005_u32 as i32)]));
    }

    #[test]
    fn recycle_flags_suppress_duplicate_confirmation() {
        assert_ne!(recycle_flags() & FOF_NOCONFIRMATION.0 as u32, 0);
        assert_ne!(recycle_flags() & FOF_ALLOWUNDO.0 as u32, 0);
    }

    #[test]
    fn device_named_detects_nul_and_ignores_normal_paths() {
        assert!(device_named(Path::new(r"C:\temp\nul")));
        assert!(!device_named(Path::new(r"C:\temp\normal.txt")));
        assert!(!device_named(Path::new(r"\\?\C:\temp\nul")));
    }

    #[test]
    fn byte_progress_never_reports_done_above_total() {
        let bp = ByteProgress::default();
        bp.set(150, 100);
        assert_eq!(bp.get(), (100, 100));
        bp.set(40, 100);
        assert_eq!(bp.get(), (40, 100));
    }

    #[test]
    fn unique_name_increments_suffix() {
        let base = std::env::temp_dir().join(format!("fe-unique-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let p1 = unique_name(&base, "New folder", "");
        assert_eq!(p1, base.join("New folder"));
        std::fs::create_dir(&p1).unwrap();

        let p2 = unique_name(&base, "New folder", "");
        assert_eq!(p2, base.join("New folder (2)"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
