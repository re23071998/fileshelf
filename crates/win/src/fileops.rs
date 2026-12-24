//! Windows shell file operations (`IFileOperation`) with progress tracking, pause/cancel,
//! elevation retries, and Windows 11 edge-case handling.
//! All operations are blocking — invoke from a worker thread.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ABORT, ERROR_CANCELLED, HWND};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, GetDiskFreeSpaceExW, GetFullPathNameW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, MOVE_FILE_FLAGS, MoveFileExW,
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
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, GetShellWindow, IsWindow,
};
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

/// High-level category for a mid-batch file operation error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileOpErrorKind {
    AccessDenied,
    PathTooLong,
    ReadOnlyOrSystem,
    DestinationUnavailable,
    Other,
}

/// Details about a single failing item during a tracked file operation.
#[derive(Debug, Clone)]
pub struct FileOpError {
    pub op: Op,
    pub kind: FileOpErrorKind,
    pub path: Option<PathBuf>,
    pub detail: String,
    pub hresult: i32,
    pub remaining: usize,
}

/// User decision returned from the mid-batch file operation error dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOpErrorAction {
    TryAgain,
    Skip,
    SkipAll,
    Cancel,
}

/// Returned when the user cancels a native UAC elevation prompt or shell confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserCancelled;

impl std::fmt::Display for UserCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The operation was cancelled.")
    }
}

impl std::error::Error for UserCancelled {}

/// A single item in a resolved multi-destination transfer plan (supporting nested folder merges).
#[derive(Debug, Clone)]
pub struct TransferItem {
    pub source: PathBuf,
    pub dest_dir: PathBuf,
    pub new_name: Option<String>,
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
    supervise_cancellable(op, life, None, job)
}

fn supervise_cancellable<T: Send + 'static>(
    op: Op,
    life: Arc<Life>,
    cancel: Option<Arc<AtomicBool>>,
    job: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<anyhow::Result<T>>(1);
    std::thread::Builder::new()
        .name(format!("fe-fileop-{op:?}"))
        .spawn(move || {
            let _ = tx.send(job());
        })?;
    let mut cancelled_at: Option<Instant> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(res) => return res,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Some(ref c) = cancel
                    && c.load(Ordering::Relaxed)
                {
                    let started = *cancelled_at.get_or_insert_with(Instant::now);
                    if started.elapsed() >= Duration::from_secs(2) {
                        return Err(UserCancelled.into());
                    }
                }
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
    if (flags & FOFX_SHOWELEVATIONPROMPT.0) != 0 || (flags & FOF_NOERRORUI.0 as u32) == 0 {
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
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
    /// Normalized lowercase keys of source paths that succeeded in the current operation.
    pub succeeded: std::sync::Mutex<HashSet<String>>,
    pub failures: std::sync::Mutex<Vec<(HRESULT, Option<PathBuf>)>>,
    pub limit: AtomicU64,
    pub verify: AtomicU8,
    #[allow(clippy::type_complexity)]
    pub in_use: Option<Box<dyn Fn(&[PathBuf], Held) -> bool + Send + Sync>>,
    #[allow(clippy::type_complexity)]
    pub no_room: Option<Box<dyn Fn(&Path, u64, u64) -> NoRoom + Send + Sync>>,
    /// Mid-batch error callback (`Try Again` / `Skip` / `Skip All` / `Cancel`).
    #[allow(clippy::type_complexity)]
    pub on_error: Option<Box<dyn Fn(&FileOpError) -> FileOpErrorAction + Send + Sync>>,
    /// Confirmation callback when items are too large for the Recycle Bin (`true` = permanently delete).
    #[allow(clippy::type_complexity)]
    pub too_large_for_recycle: Option<Box<dyn Fn(&[PathBuf]) -> bool + Send + Sync>>,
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
            succeeded: Default::default(),
            failures: Default::default(),
            limit: Default::default(),
            verify: Default::default(),
            in_use: None,
            no_room: None,
            on_error: None,
            too_large_for_recycle: None,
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
        let src_path = fs_path(src);
        if let Some(ref a) = src_path {
            let key = plain_key(a);
            self.tracker.succeeded.lock().unwrap().insert(key.clone());
            // IFileOperation fires Post*Item with ACCESS_DENIED before UAC and again with
            // S_OK after elevation succeeds — clear the stale pre-elevation failure.
            self.tracker
                .failures
                .lock()
                .unwrap()
                .retain(|(_, p)| p.as_deref().map(plain_key).as_deref() != Some(key.as_str()));
        }
        if let (Some(a), Some(b)) = (src_path, fs_path(created)) {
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
        d: Ref<IShellItem>,
        _n: &PCWSTR,
        _t: &PCWSTR,
        _a: u32,
        hr: HRESULT,
        _c: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        let dir_path = fs_path(d);
        if hr.is_err() {
            self.tracker.failures.lock().unwrap().push((hr, dir_path));
        } else if let Some(ref p) = dir_path {
            let key = plain_key(p);
            self.tracker
                .failures
                .lock()
                .unwrap()
                .retain(|(_, fp)| fp.as_deref().map(plain_key).as_deref() != Some(key.as_str()));
        }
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
    const COPYENGINE_E_CANCELLED: HRESULT = HRESULT(0x80270001_u32 as i32);
    hr == ERROR_CANCELLED.to_hresult()
        || hr == COPYENGINE_E_USER_CANCELLED
        || hr == COPYENGINE_E_CANCELLED
}

fn elevation_required(hr: HRESULT) -> bool {
    const COPYENGINE_E_REQUIRES_ELEVATION: HRESULT = HRESULT(0x80270002_u32 as i32);
    hr == COPYENGINE_E_REQUIRES_ELEVATION || hr == HRESULT(0x800702E4_u32 as i32)
}

fn needs_rights(hr: HRESULT) -> bool {
    elevation_required(hr)
        || hr == COPYENGINE_E_ACCESS_DENIED_SRC
        || hr == COPYENGINE_E_ACCESS_DENIED_DEST
        || hr == HRESULT(0x80070005_u32 as i32)
}

/// Returns `true` when `IFileOperation` failed because an item is too large for the Recycle Bin
/// or the Recycle Bin cannot accept it.
pub fn too_large_for_recycle(hr: HRESULT) -> bool {
    const COPYENGINE_E_RECYCLE_BIN_NOT_FOUND: HRESULT = HRESULT(0x80270035_u32 as i32);
    const COPYENGINE_E_RECYCLE_SIZE_EXCEEDED: HRESULT = HRESULT(0x80270036_u32 as i32);
    const COPYENGINE_E_RECYCLE_FORCE_NUKE: HRESULT = HRESULT(0x80270038_u32 as i32);
    [
        COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
        COPYENGINE_E_RECYCLE_SIZE_EXCEEDED,
        COPYENGINE_E_RECYCLE_FORCE_NUKE,
    ]
    .contains(&hr)
}

/// Returns `true` when an operation failed due to insufficient disk space.
pub fn disk_full(hr: HRESULT) -> bool {
    const COPYENGINE_E_DISK_FULL: HRESULT = HRESULT(0x80270012_u32 as i32);
    const COPYENGINE_E_DISK_FULL_CLEAN: HRESULT = HRESULT(0x80270013_u32 as i32);
    const ERROR_DISK_FULL_HR: HRESULT = HRESULT(0x80070070_u32 as i32);
    const ERROR_HANDLE_DISK_FULL_HR: HRESULT = HRESULT(0x80070027_u32 as i32);
    [
        COPYENGINE_E_DISK_FULL,
        COPYENGINE_E_DISK_FULL_CLEAN,
        ERROR_DISK_FULL_HR,
        ERROR_HANDLE_DISK_FULL_HR,
    ]
    .contains(&hr)
}

/// Classify a Windows `HRESULT` from `IFileOperation` into a user-facing error category and message.
pub fn classify_error(hr: HRESULT, path: Option<&Path>) -> (FileOpErrorKind, String) {
    const COPYENGINE_E_PATH_TOO_DEEP_DEST: HRESULT = HRESULT(0x8027000D_u32 as i32);
    const COPYENGINE_E_PATH_TOO_DEEP_SRC: HRESULT = HRESULT(0x80270016_u32 as i32);
    const ERROR_FILENAME_EXCED_RANGE_HR: HRESULT = HRESULT(0x800700CE_u32 as i32);
    const ERROR_INVALID_NAME_HR: HRESULT = HRESULT(0x8007007B_u32 as i32);

    const ERROR_WRITE_PROTECT_HR: HRESULT = HRESULT(0x80070013_u32 as i32);
    const COPYENGINE_E_DEST_IS_RO_CD: i32 = 0x80270019_u32 as i32;
    const COPYENGINE_E_DEST_IS_R_DVD: i32 = 0x8027001E_u32 as i32;

    const COPYENGINE_E_CANT_REACH_SOURCE: HRESULT = HRESULT(0x80270031_u32 as i32);
    const COPYENGINE_E_NET_DISCONNECT_SRC: HRESULT = HRESULT(0x80270032_u32 as i32);
    const COPYENGINE_E_NET_DISCONNECT_DEST: HRESULT = HRESULT(0x80270033_u32 as i32);
    const ERROR_PATH_NOT_FOUND_HR: HRESULT = HRESULT(0x80070003_u32 as i32);
    const ERROR_INVALID_DRIVE_HR: HRESULT = HRESULT(0x8007000F_u32 as i32);
    const ERROR_NOT_READY_HR: HRESULT = HRESULT(0x80070015_u32 as i32);
    const ERROR_BAD_NETPATH_HR: HRESULT = HRESULT(0x80070035_u32 as i32);
    const ERROR_DEV_NOT_EXIST_HR: HRESULT = HRESULT(0x80070037_u32 as i32);
    const ERROR_UNEXP_NET_ERR_HR: HRESULT = HRESULT(0x8007003B_u32 as i32);
    const ERROR_NETNAME_DELETED_HR: HRESULT = HRESULT(0x80070040_u32 as i32);
    const ERROR_NETWORK_UNREACHABLE_HR: HRESULT = HRESULT(0x800704CF_u32 as i32);

    if [
        COPYENGINE_E_PATH_TOO_DEEP_DEST,
        COPYENGINE_E_PATH_TOO_DEEP_SRC,
        ERROR_FILENAME_EXCED_RANGE_HR,
        ERROR_INVALID_NAME_HR,
    ]
    .contains(&hr)
    {
        return (
            FileOpErrorKind::PathTooLong,
            "The file path is too long or contains characters not supported by the destination."
                .to_string(),
        );
    }

    let is_ro_media = hr == ERROR_WRITE_PROTECT_HR
        || (hr.0 >= COPYENGINE_E_DEST_IS_RO_CD && hr.0 <= COPYENGINE_E_DEST_IS_R_DVD);
    if is_ro_media {
        return (
            FileOpErrorKind::ReadOnlyOrSystem,
            "The destination volume or media is write-protected or read-only.".to_string(),
        );
    }

    if needs_rights(hr) {
        if let Some(p) = path
            && let Ok(meta) = std::fs::symlink_metadata(p)
        {
            let attrs = meta.file_attributes();
            let ro_or_sys = (attrs & FILE_ATTRIBUTE_READONLY.0 != 0)
                || (attrs & FILE_ATTRIBUTE_SYSTEM.0 != 0);
            if ro_or_sys {
                return (
                    FileOpErrorKind::ReadOnlyOrSystem,
                    "This item is marked read-only or is a protected system file.".to_string(),
                );
            }
        }
        return (
            FileOpErrorKind::AccessDenied,
            "Access was denied. You may need administrator permission or the file's permissions may prevent this action."
                .to_string(),
        );
    }

    if [
        COPYENGINE_E_CANT_REACH_SOURCE,
        COPYENGINE_E_NET_DISCONNECT_SRC,
        COPYENGINE_E_NET_DISCONNECT_DEST,
        ERROR_PATH_NOT_FOUND_HR,
        ERROR_INVALID_DRIVE_HR,
        ERROR_NOT_READY_HR,
        ERROR_BAD_NETPATH_HR,
        ERROR_DEV_NOT_EXIST_HR,
        ERROR_UNEXP_NET_ERR_HR,
        ERROR_NETNAME_DELETED_HR,
        ERROR_NETWORK_UNREACHABLE_HR,
    ]
    .contains(&hr)
    {
        return (
            FileOpErrorKind::DestinationUnavailable,
            "The drive or network location is unavailable or has been disconnected.".to_string(),
        );
    }

    // Facility 0x27 is shared between Shell CopyEngine (`ShErrors.h`) and NAP (`winerror.h`),
    // so `FormatMessageW` formats unhandled `0x8027xxxx` codes as bogus NAP packet errors.
    let detail = if ((hr.0 as u32) >> 16) == 0x8027 {
        format!("File operation failed (0x{:08X}).", hr.0 as u32)
    } else {
        let msg = windows_core::Error::from(hr).message();
        if msg.trim().is_empty() {
            format!("Windows error 0x{:08X}", hr.0 as u32)
        } else {
            msg
        }
    };
    (FileOpErrorKind::Other, detail)
}

fn volume_recycle_max_bytes(path: &Path) -> Option<u64> {
    let w = wide(path.as_os_str());
    let mut mount = [0u16; 260];
    unsafe { GetVolumePathNameW(PCWSTR(w.as_ptr()), &mut mount) }.ok()?;
    let mut vol_name = [0u16; 64];
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(mount.as_ptr()), &mut vol_name) }.ok()?;
    let vol_str = crate::wide::from_wide(&vol_name);
    // Format: `\\?\Volume{GUID}\` -> extract `{GUID}`
    let start = vol_str.find('{')?;
    let end = vol_str.find('}')?;
    let guid = &vol_str[start..=end];
    let subkey = format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}"
    );
    let key = windows_registry::CURRENT_USER.open(&subkey).ok()?;
    if key.get_u32("NukeOnDelete").ok() == Some(1) {
        return Some(0);
    }
    let max_mb = key.get_u32("MaxCapacity").ok()?;
    Some((max_mb as u64).saturating_mul(1024 * 1024))
}

fn item_exceeds_bytes(path: &Path, limit: u64) -> bool {
    fn walk(p: &Path, limit: u64, acc: &mut u64, depth: usize) -> bool {
        let Ok(meta) = std::fs::symlink_metadata(p) else {
            return false;
        };
        if !meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            *acc = acc.saturating_add(meta.len());
            return *acc > limit;
        }
        if depth >= 16 {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(p) else {
            return false;
        };
        for entry in entries.flatten() {
            if walk(&entry.path(), limit, acc, depth + 1) {
                return true;
            }
        }
        false
    }
    let mut acc = 0u64;
    walk(path, limit, &mut acc, 0)
}

/// Returns `true` if `path`'s size exceeds the Recycle Bin's configured capacity for its volume.
pub fn exceeds_recycle_bin_capacity(path: &Path) -> bool {
    let Some(limit) = volume_recycle_max_bytes(path) else {
        return false;
    };
    item_exceeds_bytes(path, limit)
}

fn free_space_for(path: &Path) -> u64 {
    let w = wide(path.as_os_str());
    let mut free_available = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(w.as_ptr()),
            Some(&mut free_available),
            None,
            None,
        )
    };
    if ok.is_ok() { free_available } else { 0 }
}

fn estimate_size_bytes(paths: &[PathBuf]) -> u64 {
    fn walk(p: &Path, depth: usize) -> u64 {
        let Ok(meta) = std::fs::symlink_metadata(p) else {
            return 0;
        };
        if !meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return meta.len();
        }
        if depth >= 16 {
            return 0;
        }
        let Ok(entries) = std::fs::read_dir(p) else {
            return 0;
        };
        entries
            .flatten()
            .map(|e| walk(&e.path(), depth + 1))
            .sum()
    }
    paths.iter().map(|p| walk(p, 0)).sum()
}

#[cfg(test)]
fn final_after_quiet(aborted: bool, failures: &[HRESULT]) -> bool {
    if failures.iter().any(|h| declined(*h)) {
        return true;
    }
    aborted
        && !failures.iter().any(|h| {
            needs_rights(*h) || in_use(*h) || too_large_for_recycle(*h) || disk_full(*h)
        })
}

/// Run a batch operation with `FOF_NOERRORUI` so Windows Explorer never shows its native error
/// or recycle-too-large dialogs. When `needs_rights` fires (e.g., `C:\Program Files`), runs one
/// elevation pass with `FOFX_SHOWELEVATIONPROMPT` (and without `FOF_NOERRORUI`, which otherwise
/// suppresses UAC on Windows) while keeping `FOF_SILENT` for our own progress window.
#[allow(clippy::too_many_arguments)]
fn run_batch_quietly<T: Clone>(
    mut items: Vec<T>,
    op: Op,
    held: Option<Held>,
    dest_hint: Option<&Path>,
    tracker: Arc<Tracker>,
    key: impl Fn(&T) -> &Path,
    run: impl Fn(&[T], u32, Arc<Tracker>) -> anyhow::Result<bool>,
) -> anyhow::Result<bool> {
    let mut tried_elevation = false;
    let mut elev_pass = false;
    let mut skip_all = false;

    loop {
        if items.is_empty() {
            return Ok(true);
        }
        tracker.failures.lock().unwrap().clear();
        let extra = if elev_pass {
            elev_pass = false;
            FOFX_SHOWELEVATIONPROMPT.0
        } else {
            FOF_NOERRORUI.0 as u32
        };
        let r = run(&items, extra, tracker.clone());
        let failures = std::mem::take(&mut *tracker.failures.lock().unwrap());
        if tracker.cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if failures.is_empty() {
            return r;
        }
        if failures.iter().any(|(h, _)| declined(*h)) {
            return Ok(false);
        }

        // Remove items that already succeeded in this or an earlier pass.
        {
            let succeeded = tracker.succeeded.lock().unwrap();
            items.retain(|it| !succeeded.contains(&plain_key(key(it))));
        }
        if items.is_empty() {
            return Ok(true);
        }

        // 1. File Too Large for Recycle Bin -> prompt to permanently delete.
        if op == Op::RecycleDelete && failures.iter().any(|(h, _)| too_large_for_recycle(*h)) {
            let failed_keys: HashSet<String> = failures
                .iter()
                .filter(|(h, _)| too_large_for_recycle(*h))
                .filter_map(|(_, p)| p.as_ref().map(|p| plain_key(p)))
                .collect();
            let too_large_paths: Vec<PathBuf> = if failed_keys.is_empty() {
                items.iter().map(|it| key(it).to_path_buf()).collect()
            } else {
                let matched: Vec<PathBuf> = items
                    .iter()
                    .filter(|it| failed_keys.contains(&plain_key(key(it))))
                    .map(|it| key(it).to_path_buf())
                    .collect();
                if matched.is_empty() {
                    items.iter().map(|it| key(it).to_path_buf()).collect()
                } else {
                    matched
                }
            };
            let drop_keys: HashSet<String> =
                too_large_paths.iter().map(|p| plain_key(p)).collect();

            if let Some(ask) = &tracker.too_large_for_recycle {
                if ask(&too_large_paths) {
                    let perm_flags = FOF_NOCONFIRMATION.0 as u32 | FOF_SILENT.0 as u32;
                    let perm_ok = delete_through_engine(
                        &too_large_paths,
                        true,
                        perm_flags,
                        tracker.clone(),
                    )?;
                    if !perm_ok || tracker.cancel.load(Ordering::Relaxed) {
                        return Ok(false);
                    }
                }
                items.retain(|it| !drop_keys.contains(&plain_key(key(it))));
                if items.is_empty() {
                    return Ok(true);
                }
                continue;
            }
            anyhow::bail!(
                "One or more items are too large for the Recycle Bin and could not be recycled."
            );
        }

        // 2. File in use -> prompt Try Again / Skip.
        if failures.iter().any(|(h, _)| in_use(*h))
            && let (Some(held_kind), Some(ask)) = (held, &tracker.in_use)
        {
            let locked: Vec<PathBuf> = items.iter().map(|it| key(it).to_path_buf()).collect();
            if ask(&locked, held_kind) {
                continue;
            }
            if tracker.cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            return Err(HeldSkipped {
                held: held_kind,
                left: locked,
            }
            .into());
        }

        // 3. Disk full -> prompt Try Again / Continue Anyway / Cancel.
        if failures.iter().any(|(h, _)| disk_full(*h))
            && let (Some(dest), Some(ask)) = (dest_hint, &tracker.no_room)
        {
            let rem_paths: Vec<PathBuf> = items.iter().map(|it| key(it).to_path_buf()).collect();
            let needed = estimate_size_bytes(&rem_paths);
            let free = free_space_for(dest);
            match ask(dest, needed, free) {
                NoRoom::Retry | NoRoom::Anyway => continue,
                NoRoom::Cancel => {
                    tracker.cancel.store(true, Ordering::Relaxed);
                    return Ok(false);
                }
            }
        }

        // 4. Access Denied / Elevation Required -> try native OS UAC elevation once without
        //    FOF_NOERRORUI (which suppresses Windows' elevation prompt for Program Files / Windows).
        if !tried_elevation && failures.iter().any(|(h, _)| needs_rights(*h)) {
            tried_elevation = true;
            elev_pass = true;
            continue;
        }

        // 5. Mid-batch File Operation Error -> route to in-app dialog (`Try Again` / `Skip` / `Skip All` / `Cancel`).
        let (first_hr, first_path) = failures[0].clone();
        let display_path = first_path
            .clone()
            .or_else(|| items.first().map(|it| key(it).to_path_buf()));
        let (kind, detail) = classify_error(first_hr, display_path.as_deref());

        if skip_all {
            let failed_keys: HashSet<String> = failures
                .iter()
                .filter_map(|(_, p)| p.as_ref().map(|p| plain_key(p)))
                .collect();
            let before = items.len();
            if !failed_keys.is_empty() {
                items.retain(|it| !failed_keys.contains(&plain_key(key(it))));
            }
            if items.len() == before && !items.is_empty() {
                items.remove(0);
            }
            continue;
        }

        if let Some(ask) = &tracker.on_error {
            let err = FileOpError {
                op,
                kind,
                path: display_path.clone(),
                detail: detail.clone(),
                hresult: first_hr.0,
                remaining: items.len(),
            };
            match ask(&err) {
                FileOpErrorAction::TryAgain => continue,
                FileOpErrorAction::Skip => {
                    let drop_key = display_path.as_deref().map(plain_key);
                    let before = items.len();
                    if let Some(dk) = drop_key {
                        items.retain(|it| plain_key(key(it)) != dk);
                    }
                    if items.len() == before && !items.is_empty() {
                        items.remove(0);
                    }
                    continue;
                }
                FileOpErrorAction::SkipAll => {
                    skip_all = true;
                    let failed_keys: HashSet<String> = failures
                        .iter()
                        .filter_map(|(_, p)| p.as_ref().map(|p| plain_key(p)))
                        .collect();
                    let before = items.len();
                    if !failed_keys.is_empty() {
                        items.retain(|it| !failed_keys.contains(&plain_key(key(it))));
                    }
                    if items.len() == before && !items.is_empty() {
                        items.remove(0);
                    }
                    continue;
                }
                FileOpErrorAction::Cancel => {
                    tracker.cancel.store(true, Ordering::Relaxed);
                    return Ok(false);
                }
            }
        }

        if let Some(p) = display_path {
            anyhow::bail!("{}: {}", p.display(), detail);
        }
        anyhow::bail!("{detail}");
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
    let items: Vec<TransferItem> = plan
        .iter()
        .map(|(source, new_name)| TransferItem {
            source: source.clone(),
            dest_dir: dest_dir.to_path_buf(),
            new_name: new_name.clone(),
        })
        .collect();
    transfer_tracked_items(kind, &items, &[], tracker)
}

/// Tracked copy or move for a resolved list of per-item `(source, dest_dir, optional_new_name)`
/// operations (supporting nested folder merge plans). Runs with `FOF_NOERRORUI` and routes
/// mid-batch errors, in-use locks, and low disk space to `tracker` callbacks.
///
/// For `Transfer::Move`, any directories listed in `cleanup_empty_dirs` are removed deepest-first
/// once empty after the transfer finishes.
pub fn transfer_tracked_items(
    kind: Transfer,
    items: &[TransferItem],
    cleanup_empty_dirs: &[PathBuf],
    tracker: Arc<Tracker>,
) -> anyhow::Result<bool> {
    if items.is_empty() && cleanup_empty_dirs.is_empty() {
        return Ok(true);
    }
    for it in items {
        refuse_into_own_folder(std::slice::from_ref(&it.source), &it.dest_dir)?;
    }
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

    let run = move |batch: &[TransferItem], extra: u32, tracker: Arc<Tracker>| {
        let batch = batch.to_vec();
        let life = Life::new();
        let seen = life.clone();
        let cancel = tracker.cancel.clone();
        supervise_cancellable(op_kind, life, Some(cancel), move || {
            let op = new_op(flags | extra)?;
            let mut dest_cache: HashMap<PathBuf, IShellItem> = HashMap::new();
            for entry in &batch {
                let it = item(&entry.source)?;
                let dest = match dest_cache.get(&entry.dest_dir) {
                    Some(cached) => cached.clone(),
                    None => {
                        let created = item(&entry.dest_dir)?;
                        dest_cache.insert(entry.dest_dir.clone(), created.clone());
                        created
                    }
                };
                seen.beat();
                let new_name_wide = entry.new_name.as_deref().map(|n| wide(OsStr::new(n)));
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
    };

    let dest_hint = items.first().map(|it| it.dest_dir.as_path());
    let held = (kind == Transfer::Move).then_some(Held::Move);
    let ok = if items.is_empty() {
        true
    } else {
        run_batch_quietly(
            items.to_vec(),
            op_kind,
            held,
            dest_hint,
            tracker.clone(),
            |it| it.source.as_path(),
            run,
        )?
    };

    if ok && kind == Transfer::Move && !tracker.cancel.load(Ordering::Relaxed) {
        let mut dirs = cleanup_empty_dirs.to_vec();
        dirs.sort_by(|a, b| b.components().count().cmp(&a.components().count()));
        for dir in dirs {
            let _ = std::fs::remove_dir(&dir);
        }
    }

    Ok(ok)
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
    let dest_hint = dest_dir.to_path_buf();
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
    let held = (kind == Transfer::Move).then_some(Held::Move);
    run_batch_quietly(
        sources.to_vec(),
        op_kind,
        held,
        Some(&dest_hint),
        tracker,
        |p| p.as_path(),
        run,
    )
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

    // Pre-flight Recycle Bin capacity check: `FOF_NOCONFIRMATION` causes Windows' `IFileOperation`
    // to silently permanently delete items that exceed the Recycle Bin's MaxCapacity instead of
    // returning `COPYENGINE_E_RECYCLE_SIZE_EXCEEDED`. Check volume capacity upfront and route
    // oversized items to our in-app confirmation dialog.
    let recycle_normal: Vec<PathBuf>;
    let paths = if !permanent {
        let mut oversized = Vec::new();
        let mut normal = Vec::new();
        for p in paths {
            if exceeds_recycle_bin_capacity(p) {
                oversized.push(p.clone());
            } else {
                normal.push(p.clone());
            }
        }
        if !oversized.is_empty() {
            if let Some(ask) = &tracker.too_large_for_recycle {
                if ask(&oversized) {
                    let perm_flags = FOF_NOCONFIRMATION.0 as u32 | FOF_SILENT.0 as u32;
                    let perm_ok =
                        delete_through_engine(&oversized, true, perm_flags, tracker.clone())?;
                    if !perm_ok || tracker.cancel.load(Ordering::Relaxed) {
                        return Ok(false);
                    }
                }
                if normal.is_empty() {
                    return Ok(true);
                }
                recycle_normal = normal;
                &recycle_normal[..]
            } else {
                anyhow::bail!(
                    "One or more items are too large for the Recycle Bin and were not permanently deleted."
                );
            }
        } else {
            paths
        }
    } else {
        paths
    };

    let run = move |paths: &[PathBuf], extra: u32, tracker: Arc<Tracker>| {
        let paths = paths.to_vec();
        let life = Life::new();
        let seen = life.clone();
        let cancel = tracker.cancel.clone();
        supervise_cancellable(op_kind, life, Some(cancel), move || {
            let op = new_op(flags | extra)?;
            for p in &paths {
                unsafe { op.DeleteItem(&item(p)?, None)? };
                seen.beat();
            }
            perform_tracked(&op, tracker, seen)
        })
    };

    run_batch_quietly(
        paths.to_vec(),
        op_kind,
        Some(Held::Delete),
        None,
        tracker,
        |p| p.as_path(),
        run,
    )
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
        _ if failures.iter().any(|(h, _)| declined(*h)) => Ok(false),
        _ if failures.iter().any(|(h, _)| needs_rights(*h)) => {
            let elev_tracker = quiet_tracker();
            let (path_c, new_name_c, tracker_c) = (
                path.to_path_buf(),
                new_name.to_string(),
                elev_tracker.clone(),
            );
            let life = Life::new();
            let seen = life.clone();
            let res = supervise(Op::Rename, life, move || {
                rename_op(
                    &path_c,
                    &new_name_c,
                    FOFX_SHOWELEVATIONPROMPT.0,
                    tracker_c,
                    seen,
                )
            });
            let elev_failures = elev_tracker.failures.lock().unwrap().clone();
            if elev_failures.iter().any(|(h, _)| declined(*h)) {
                return Ok(false);
            }
            if let Some((hr, p)) = elev_failures.first() {
                let (_, detail) = classify_error(*hr, p.as_deref().or(Some(path)));
                anyhow::bail!("{detail}");
            }
            res
        }
        _ => {
            if let Some((hr, p)) = failures.first() {
                let (_, detail) = classify_error(*hr, p.as_deref().or(Some(path)));
                anyhow::bail!("{detail}");
            }
            quiet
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

/// Reject path traversal (`..`, rooted/drive-prefixed paths), path separators, NUL bytes,
/// trailing dots/spaces, and Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`).
fn validate_single_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['\\', '/', '\0'])
        || name.ends_with(['.', ' '])
    {
        anyhow::bail!("Invalid item name: {name}");
    }
    let mut comps = Path::new(name).components();
    if !matches!((comps.next(), comps.next()), (Some(std::path::Component::Normal(_)), None)) {
        anyhow::bail!("Invalid item name: {name}");
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let is_reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    );
    if is_reserved {
        anyhow::bail!("Reserved Windows device name is not allowed: {name}");
    }
    Ok(())
}

/// Create a unique folder (`name`, `name (2)`, …), falling back to `IFileOperation::NewItem`
/// on `PermissionDenied` so UAC elevation works in protected directories like `Program Files`.
pub fn new_folder(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    validate_single_name(name)?;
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
            let std::path::Component::Normal(seg) = comp else {
                anyhow::bail!("Invalid folder path segment in {}", rel.display());
            };
            validate_single_name(&seg.to_string_lossy())?;
            cur.push(seg);
            if first_in_dir.is_none() {
                first_in_dir = Some(cur.clone());
            }
            if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
                    anyhow::bail!(
                        "Refusing to traverse symlink or junction at {}",
                        cur.display()
                    );
                }
                if !meta.is_dir() {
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

/// Create an empty file with an explicit filename (e.g. `notes.md`), falling back to
/// `IFileOperation::NewItem` on `PermissionDenied` so UAC elevation works in protected folders.
pub fn new_file(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    validate_single_name(name)?;
    let p = dir.join(name);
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

/// Create a unique empty file (`name.txt`, `name (2).txt`, …), falling back to `IFileOperation::NewItem`
/// on `PermissionDenied`.
pub fn new_text_file(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    validate_single_name(name)?;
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

fn run_new_item_pass(
    dir: &Path,
    name: &[u16],
    attrs: u32,
    extra: u32,
) -> anyhow::Result<(bool, Vec<(HRESULT, Option<PathBuf>)>)> {
    let dir = dir.to_path_buf();
    let name = name.to_vec();
    let life = Life::new();
    let seen = life.clone();
    let tracker = quiet_tracker();
    let tracker_run = tracker.clone();
    let ok = supervise(Op::Copy, life, move || {
        let op = new_op(FOF_NOCONFIRMMKDIR.0 as u32 | FOF_SILENT.0 as u32 | extra)?;
        unsafe {
            op.NewItem(&item(&dir)?, attrs, PCWSTR(name.as_ptr()), PCWSTR::null(), None)?;
        }
        perform_tracked(&op, tracker_run, seen)
    })?;
    let failures = tracker.failures.lock().unwrap().clone();
    Ok((ok, failures))
}

fn new_item_by_shell(p: &Path, folder: bool) -> anyhow::Result<()> {
    needs_shell(Op::Copy)?;
    let dir = p
        .parent()
        .ok_or_else(|| anyhow::anyhow!("no parent folder"))?
        .to_path_buf();
    let name = wide(p.file_name().unwrap_or_default());
    let target = p.to_path_buf();
    let attrs = if folder {
        FILE_ATTRIBUTE_DIRECTORY.0
    } else {
        FILE_ATTRIBUTE_NORMAL.0
    };
    let (mut ok, mut failures) = run_new_item_pass(&dir, &name, attrs, FOF_NOERRORUI.0 as u32)?;
    if !failures.iter().any(|(h, _)| declined(*h))
        && failures.iter().any(|(h, _)| needs_rights(*h))
    {
        let (elev_ok, elev_failures) =
            run_new_item_pass(&dir, &name, attrs, FOFX_SHOWELEVATIONPROMPT.0)?;
        ok = elev_ok;
        failures = elev_failures;
    }
    if std::fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir() == folder) {
        return Ok(());
    }
    if failures.iter().any(|(h, _)| declined(*h)) || (!ok && failures.is_empty()) {
        return Err(UserCancelled.into());
    }
    if let Some((hr, fail_path)) = failures.first() {
        let (_, detail) = classify_error(*hr, fail_path.as_deref().or(Some(&target)));
        anyhow::bail!("{detail}");
    }
    anyhow::bail!("The new item could not be created.");
}

/// Create a folder inside a virtual shell namespace (e.g., MTP devices).
pub fn new_folder_in_shell(parsing: &str, name: &str) -> anyhow::Result<bool> {
    needs_shell(Op::Copy)?;
    let dir = PathBuf::from(parsing);
    let name = wide(OsStr::new(name));
    let (mut ok, mut failures) = run_new_item_pass(
        &dir,
        &name,
        FILE_ATTRIBUTE_DIRECTORY.0,
        FOF_NOERRORUI.0 as u32,
    )?;
    if !failures.iter().any(|(h, _)| declined(*h))
        && failures.iter().any(|(h, _)| needs_rights(*h))
    {
        let (elev_ok, elev_failures) = run_new_item_pass(
            &dir,
            &name,
            FILE_ATTRIBUTE_DIRECTORY.0,
            FOFX_SHOWELEVATIONPROMPT.0,
        )?;
        ok = elev_ok;
        failures = elev_failures;
    }
    if failures.iter().any(|(h, _)| declined(*h)) {
        return Ok(false);
    }
    if let Some((hr, fail_path)) = failures.first() {
        let (_, detail) = classify_error(*hr, fail_path.as_deref());
        anyhow::bail!("{detail}");
    }
    Ok(ok)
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
    let meta = std::fs::symlink_metadata(&p)?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        // Never recurse into a directory junction or symlink target.
        if meta.is_dir() {
            std::fs::remove_dir(&p)
        } else {
            std::fs::remove_file(&p)
        }
    } else if meta.is_dir() {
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

    #[test]
    fn classify_error_maps_known_hresults() {
        let (kind, _) = classify_error(HRESULT(0x8027000D_u32 as i32), None);
        assert_eq!(kind, FileOpErrorKind::PathTooLong);

        let (kind, _) = classify_error(HRESULT(0x800700CE_u32 as i32), None);
        assert_eq!(kind, FileOpErrorKind::PathTooLong);

        let (kind, _) = classify_error(HRESULT(0x80070013_u32 as i32), None);
        assert_eq!(kind, FileOpErrorKind::ReadOnlyOrSystem);

        let (kind, _) = classify_error(COPYENGINE_E_ACCESS_DENIED_DEST, None);
        assert_eq!(kind, FileOpErrorKind::AccessDenied);

        let (kind, _) = classify_error(HRESULT(0x80270033_u32 as i32), None);
        assert_eq!(kind, FileOpErrorKind::DestinationUnavailable);

        assert!(too_large_for_recycle(HRESULT(0x80270036_u32 as i32)));
        assert!(too_large_for_recycle(HRESULT(0x80270038_u32 as i32)));
        assert!(!too_large_for_recycle(COPYENGINE_E_ACCESS_DENIED_SRC));

        assert!(disk_full(HRESULT(0x80270012_u32 as i32)));
        assert!(disk_full(HRESULT(0x80070070_u32 as i32)));
        assert!(!disk_full(COPYENGINE_E_ACCESS_DENIED_SRC));
    }
}
