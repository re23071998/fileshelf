# Porting Spec: Phase 2 — Real File Manager Operations (`fe-win` / `fe-core`)

Target: `D:\Code\file-explorer-re` (`edition = "2024"`, `windows = "0.62"`, Windows 11 24H2 build `26100` only).
Reference: `D:\Code\rustyfiles`.

Port only the Windows 11 plumbing below into `fe-win` (and `fe-core` where pure/cross-module). No full code dumps; every symbol, flag, and edge case below is verified from `rustyfiles`.

---

## 1. File Operations (`IFileOperation`) — `rf-win/src/fileops.rs`

**Public API to port into `fe-win::fileops`:**
- `pub enum Transfer { Copy, Move }`
- `pub fn set_dialog_owner(hwnd: isize)` — sets global `DIALOG_OWNER` for modal UAC / access-denied prompts.
- `pub fn new_op(flags: u32) -> anyhow::Result<IFileOperation>` — `CoCreateInstance(&FileOperation, None, CLSCTX_ALL)`, `SetOperationFlags(FILEOPERATION_FLAGS(flags))`, `SetOwnerWindow(hwnd)` only when `IsWindow(Some(hwnd))`.
- `pub fn shell_copy(sources, dest_dir, flags)`
- `pub fn transfer(kind: Transfer, sources, dest_dir)` / `transfer_tracked(kind, sources, dest_dir, tracker: Arc<Tracker>) -> anyhow::Result<bool>`
- `pub fn delete(paths, permanent)` / `delete_tracked(paths, permanent, tracker: Arc<Tracker>) -> anyhow::Result<bool>`
- `pub fn rename(path, new_name)` / `rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()>` (`MoveFileExW` with flags `0`; `std::fs::rename` silently overwrites on Windows)
- `pub fn new_folder(dir: &Path, name: &str) -> anyhow::Result<PathBuf>` / `new_text_file(dir: &Path, name: &str) -> anyhow::Result<PathBuf>` — `unique_name` (`name`, `name (2)`, …), falls back to `IFileOperation::NewItem` on `PermissionDenied` (e.g., `Program Files`, `Windows`).
- `pub fn new_folder_in_shell(parsing: &str, name: &str) -> anyhow::Result<bool>` — MTP / namespace folders without FS path.
- `pub fn device_named(p: &Path) -> bool` — detects reserved device names (`nul`, `con`, `aux`, `com1`…) via `GetFullPathNameW` `\\.\` prefix.
- `pub fn in_use(hr: HRESULT) -> bool` — checks `0x80070020` (`SHARING_VIOLATION`), `0x80070021` (`LOCK_VIOLATION`), `COPYENGINE_E_SHARING_VIOLATION_SRC`, `COPYENGINE_E_SHARING_VIOLATION_DEST`.
- `pub fn refuse_into_own_folder(sources: &[PathBuf], dest_dir: &Path) -> anyhow::Result<()>` — uses `name_inside` + `lands_inside` (resolves symlinks/junctions/`subst`/8.3 names via `canonicalize` on longest existing ancestor). Returns `IntoOwnFolder`.

**Progress Sink & Tracking:**
- `ByteProgress { done: AtomicU64, total: AtomicU64 }` — stores `total` before `done` (`Relaxed`) so readers never see `done > total`.
- `Tracker`: `bytes: Arc<ByteProgress>`, `on_progress: Box<dyn Fn(u32, u32, Option<String>) + Send + Sync>`, `cancel: Arc<AtomicBool>`, `paused: Arc<AtomicBool>`, `results: Mutex<Vec<(PathBuf, PathBuf)>>` (used for undo records: `(src, created_or_recycle_path)`), `failures: Mutex<Vec<(HRESULT, Option<PathBuf>)>>`, `limit: AtomicU64`, `verify: AtomicU8`, optional blocking callbacks `ask`, `in_use: Option<Box<dyn Fn(&[PathBuf], Held) -> bool + Send + Sync>>`, `no_room: Option<Box<dyn Fn(&Path, u64, u64) -> NoRoom + Send + Sync>>`, `retitle: Option<Box<dyn Fn(String) + Send + Sync>>`.
- `Held { Delete, Move }`, `HeldSkipped { held, left }`, `NoRoom { Retry, Anyway, Cancel }`, `InUse`.
- `#[implement(IFileOperationProgressSink)] struct Sink` attached via `op.Advise(&sink)` / `op.Unadvise(cookie)`:
  - `Sink::check()` signals watchdog `Life`, sleeps in 100 ms loop while `paused && !cancel`, returns `Err(E_ABORT.into())` when cancelled.
  - `PostMoveItem`, `PostCopyItem`, `PostDeleteItem` record `(src, created)` into `results` via `SIGDN_FILESYSPATH` or push `(hr, fs_path(src))` into `failures`.
  - `UpdateProgress(total, done)` caches `(total, done)` and calls `on_progress`.

**Win32 / COM Flags & `windows = "0.62"` features:**
- Flags: `FOF_ALLOWUNDO`, `FOF_NOCONFIRMATION`, `FOF_NOCONFIRMMKDIR`, `FOF_NOERRORUI`, `FOF_RENAMEONCOLLISION`, `FOF_SILENT`, `FOFX_ADDUNDORECORD`, `FOFX_RECYCLEONDELETE`, `FOFX_SHOWELEVATIONPROMPT`.
- Error HRESULTs: `COPYENGINE_E_ACCESS_DENIED_SRC`, `COPYENGINE_E_ACCESS_DENIED_DEST`, `COPYENGINE_E_USER_CANCELLED`, `ERROR_CANCELLED`, `0x80070005` (`E_ACCESSDENIED`), `0x800702E4` (`ERROR_ELEVATION_REQUIRED`), `E_ABORT`.
- Features: `Win32_UI_Shell`, `Win32_System_Com`, `Win32_Storage_FileSystem`, `Win32_Foundation`.

**Windows 11 Edge Cases / Gotchas:**
- **Issue 187**: Without `SetOwnerWindow(DIALOG_OWNER)`, `#32770` "Destination Folder Access Denied" / UAC prompts open *behind* the app and appear hung.
- **No shell window**: Without Explorer/shell window (`shell_present() == false`), `IFileOperation`'s progress window hangs indefinitely. Fall back directly to `rename_no_replace` / `fastdelete`; return `NoShellEngine` for recycle/shell-namespace items.
- **Same-dir move / copy**: Move within same parent is a no-op (`Ok(true)`). Copy within same parent adds `FOF_RENAMEONCOLLISION`.
- **Issue 2832**: When user declines Recycle Bin's "permanently delete?" prompt (`ERROR_CANCELLED` / `COPYENGINE_E_USER_CANCELLED`), do **not** retry with `FOF_NOCONFIRMATION`.
- **Issue 3622**: An aborted quiet pass (`Ok(false)`) is **not** a user cancel when `failures` contains `needs_rights` (`COPYENGINE_E_ACCESS_DENIED_SRC/DEST`, `0x80070005`, `0x800702E4`) or `in_use`; must proceed to retry pass with `FOFX_SHOWELEVATIONPROMPT`.
- **Issue 1498**: Permanent delete uses `FOF_NOCONFIRMATION` on both the initial tracked pass and the elevation retry pass so the user isn't prompted twice (app shows its own confirmation).
- **Issue 2875**: `recycle_flags()` includes `FOF_NOCONFIRMATION` because the app handles recycle confirmation.
- **Issue 1123**: `rename_op` and tracked operations add `FOF_SILENT` so the transient shell progress window never steals keyboard focus during Tab-to-next-rename or Enter-after-rename.
- **Issue 221**: `item(p)` falls back to `shellfolder::bind` when `SHCreateItemFromParsingName` fails for virtual namespace names (MTP/phones).
- **Issue 195**: Creating a folder/file inside admin-only dirs (`Program Files`, `Windows`) retries via `IFileOperation::NewItem` so the shell shows its elevation prompt.
- **Issue 322**: `IFileOperation` has no native pause; blocking inside `Sink::check()` holds the worker thread for Pause.
- **Issue 3283**: Always call `refuse_into_own_folder` before starting either engine to prevent infinite recursive copy loops (including through junctions/`subst`/8.3 paths).
- **Device-named files**: Permanent delete removes via `\\?\` `long_path`.

---

## 2. Clipboard (`CF_HDROP`, `Preferred DropEffect`, CIDA) — `rf-win/src/clipboard.rs`

**Public API to port into `fe-win::clipboard`:**
- `pub fn clear(owner: HWND)`
- `pub fn sequence() -> u32` — `GetClipboardSequenceNumber()`.
- `pub fn set_files(owner, paths, kind: Transfer)`
- `pub fn get_files(owner) -> Option<(Vec<PathBuf>, Transfer)>`
- `pub fn has_files() -> bool`, `pub fn can_paste() -> bool`, `pub fn has_picture_or_text() -> bool`
- `pub enum Content { Png(Vec<u8>), Rgba { w, h, rgba }, Text(String) }`
- `pub fn get_content(owner) -> Option<Content>`
- `pub fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)>`
- `pub fn set_image(owner, w: u32, h: u32, rgba: &[u8], png: Option<&[u8]>)`

**Formats & Mechanics:**
- `CF_HDROP`: `DROPFILES { fWide: true }` + double-NUL UTF-16 path list.
- `"Preferred DropEffect"`: `DROPEFFECT_COPY (1) | DROPEFFECT_LINK (4)` for Copy; `DROPEFFECT_MOVE (2)` for Move.
- `"Shell IDList Array"` (CIDA): `u32` count, `n + 1` offsets, parent absolute PIDL via `ILRemoveLastID`, then each item's `ILFindLastID` (enables Explorer "Paste shortcut").
- `get_files`: reads `DragQueryFileW` + `"Preferred DropEffect"` (`& DROPEFFECT_MOVE != 0`).
- `open(owner)`: retries `OpenClipboard` up to 10 times with 15 ms sleep; RAII `Guard` calls `CloseClipboard`.
- `dib_to_rgba`: supports 24-bit and 32-bit, top-down and bottom-up, `compression` 0 or 3; if all alpha bytes in a 32-bit DIB are 0, forces them to 255.
- `set_image`: writes bottom-up `BITMAPINFOHEADER` (`biHeight > 0`) for `CF_DIB` compatibility + `"PNG"`.

**Win32 Features:**
- `Win32_System_DataExchange`, `Win32_System_Memory`, `Win32_System_Ole`, `Win32_UI_Shell`, `Win32_Graphics_Gdi`.

**Windows 11 Edge Cases / Gotchas:**
- **Issue 151**: `get_content` must check `CF_UNICODETEXT` **before** `"PNG"` / `CF_DIBV5` / `CF_DIB`, because Word/Excel attach an image copy alongside copied text.
- Always run clipboard ops on a dedicated STA thread (`sta::run_clipboard`, **issue 2712**).

---

## 3. Properties & Open With — `rf-win/src/props.rs`, `rf-win/src/openwith.rs`, `rf-win/src/shell.rs`

> **Important correction:** `rf-win/src/props.rs` is **not** the Windows Properties dialog—it is the `IPropertyStore` metadata reader/writer. The shell Properties dialog itself lives in `rf-win/src/shell.rs:303`.

**Properties Dialog (`rf-win/src/shell.rs`):**
- `pub fn properties(path: &Path)` — calls `exec(path, Some("properties"), None)` (`ShellExecuteExW` with `lpVerb = "properties"`).

**Property Store Metadata (`rf-win/src/props.rs`):**
- `pub fn media_props(path: &Path) -> Vec<(&'static str, String)>` — `SHGetPropertyStoreFromParsingName` with `GPS_BESTEFFORT | GPS_OPENSLOWITEM` (avoids hydrating OneDrive cloud placeholders), formats via `PSFormatForDisplayAlloc` + `CoTaskMemFree`, merges `PKEY_Video_FrameWidth` × `PKEY_Video_FrameHeight`.
- `pub struct Editable { pub title, pub subject, pub tags, pub comment, pub authors }`
- `pub fn editable(path: &Path) -> Option<Editable>` — `GPS_READWRITE` + `IPropertyStoreCapabilities::IsPropertyWritable`.
- `pub fn set_editable(path: &Path, old: &Editable, new: &Editable)` — `InitPropVariantFromStringAsVector` + `PSCoerceToCanonicalValue` + `store.SetValue` + `store.Commit`.
- Features: `Win32_Storage_EnhancedStorage`, `Win32_UI_Shell_PropertiesSystem`, `Win32_System_Com_StructuredStorage`, `Win32_System_Com`.

**Open With (`rf-win/src/openwith.rs` + `rf-win/src/shell.rs`):**
- Enumerates apps directly via `SHAssocEnumHandlers` (avoids classic `WM_INITMENUPOPUP` stalls, fixing **issues 2115, 2756, 2713**).
- `pub struct App { pub name, pub icon_location, pub icon_index, pub icon: Option<ShellIcon> }`
- `pub fn handlers(ext: &str) -> Vec<App>` — queries `ASSOC_FILTER_RECOMMENDED` then `ASSOC_FILTER_NONE`, deduplicates by name.
- `pub fn ext_for_items(items: &[PathBuf]) -> Option<String>`
- `pub fn invoke(ext: &str, name: &str, items: &[PathBuf])` — re-enumerates on calling shell STA thread, gets `IDataObject` via `ctxmenu::data_object_for`, calls `IAssocHandler::Invoke`.
- Native dialog (`rf-win/src/shell.rs` lines 279–292, 765–773): `SHOpenWithDialog` with `OPENASINFO` flags `OAIF_ALLOW_REGISTRATION | OAIF_EXEC | OAIF_REGISTER_EXT` (`OAIF_REGISTER_EXT` keeps the "Always" checkbox visible; **issue 1289**).

**Edge Cases / Gotchas:**
- **Issue 1198**: Package icon strings `@{FullName?ms-resource://.../Files/Assets/...}` need explicit parsing to avoid the colored backplate.
- `SHParseDisplayName` rejects forward slashes—normalize paths to backslashes.

---

## 4. STA Threads, Context Menus & Dark Menu Theme — `sta.rs`, `ctxmenu.rs`, `menu_theme.rs`

**Dedicated OLE STA Threads (`rf-win/src/sta.rs`):**
- Each worker calls `OleInitialize(None)`, registers a hidden `WS_EX_TOOLWINDOW | WS_POPUP` owner window (rename class from `"rustyfiles.ShellOwner"` to `"file_explorer_re.ShellOwner"`), and drains closures via `WM_RUN = WM_APP + 1`.
- Lanes:
  - `run(f)` (`fe-shell-sta`)
  - `run_drag(f)` (`fe-drag-sta`)
  - `run_preview(f)` (`fe-preview-sta`, **issue 471**)
  - `run_clipboard(f)` (`fe-clipboard-sta`, **issue 2712**)
  - `run_menu(f)` (`fe-menu-sta`, **issues 2115 & 2713** — tracks `busy_since`; if stuck `> MENU_STUCK_AFTER (3s)`, abandons/leaks the hung shell-extension thread and spawns a fresh one).
- `call(limit, f)` / `call_first(limit, f)` — synchronous bounded wait; executes inline if already on `ON_SHELL_THREAD`.
- `MENU_HOOK` (`thread_local! RefCell<Option<Box<dyn Fn(u32, WPARAM, LPARAM) -> Option<LRESULT>>>>`) routes `WM_INITMENUPOPUP`, `WM_DRAWITEM`, `WM_MEASUREITEM`, `WM_MENUCHAR` to `IContextMenu2`/`IContextMenu3`.

**Context Menus (`rf-win/src/ctxmenu.rs`):**
- `pub enum MenuOutcome { Dismissed, Rename, Invoked(String), Custom(u32), OpenLocation(PathBuf), NewFolder }`
- `pub struct ExtraItem { pub id: u32, pub label: String, pub enabled: bool }`
- `pub fn data_object_for(items: &[PathBuf]) -> anyhow::Result<IDataObject>`
- `pub fn menu_for_items(owner: HWND, items: &[PathBuf], ...)`
  - Same-folder selections use `sf.GetUIObjectOf(owner, &children, None)`.
  - **`C:\Users\<name>` gotcha (issue 801)**: Profile folder parses into the "user files" namespace rather than a child of `C:\Users`, failing with `E_INVALIDARG`; fall back to `menu_for_one` via `SHBindToParent`.
  - **Multi-folder selections (issue 743)**: `menu_across_folders` builds `DEFCONTEXTMENU` with `SHGetDesktopFolder()`, full PIDLs, and `punkAssociationInfo` from the first item's `IQueryAssociations` via `SHCreateDefaultContextMenu` (preserves type-specific verbs like PDF merge/Rotate while passing all items).
  - **Folder background site (issue 837)**: `#[implement(IServiceProvider, IFolderView, Agile = false)] struct BackgroundSite` attached via `IObjectWithSite::SetSite` (cleared on drop by `AttachedSite`) so cascading background verbs (`SubCommands`, `ExtendedSubCommandsKey`, "Give access to") populate submenus.

**Dark Mode Menu Theme (`rf-win/src/menu_theme.rs`):**
- Undocumented `uxtheme.dll` ordinals (Windows 10 1903+ / build `>= 18362`, **issue 211**):
  - Ordinal `135`: `SetPreferredAppMode(mode: i32) -> i32` (`FORCE_DARK = 2`, `FORCE_LIGHT = 3`).
  - Ordinal `136`: `FlushMenuThemes()`.
- Public API: `set_wanted(dark: Option<bool>)`, `apply()`.

---

## 5. OLE Drag & Drop (`SHDoDragDrop`) — `rf-win/src/dnd.rs`

**Public API to port into `fe-win::dnd`:**
- `pub fn data_object(items: &[PathBuf]) -> anyhow::Result<IDataObject>`
- `pub fn drag_out(owner: HWND, ui_thread: u32, items: &[PathBuf]) -> anyhow::Result<DROPEFFECT>`
- `pub fn drag_out_copy_only(owner: HWND, ui_thread: u32, items: &[PathBuf]) -> anyhow::Result<DROPEFFECT>`
- `pub fn drag_out_deferred(owner: HWND, ui_thread: u32, ready: JoinHandle<anyhow::Result<Vec<PathBuf>>>)`
- `pub fn drag_asked()` — call on UI thread when press crosses drag threshold (diagnostics for dropped drags).
- `pub fn our_drag_running() -> bool`, `pub fn sweep_drag_images()`, `pub fn hide_drag_images() -> usize`
- `pub fn set_plain_drag(kind: u8)` (`0` = Explorer default, `1` = always Move, `2` = always Copy; Ctrl/Shift still override).
- `pub fn default_transfer(sources, dest_dir, ctrl, shift) -> Transfer`
- `pub fn is_invalid_drop(sources, dest_dir) -> bool` / `is_invalid_drop_as(sources, dest_dir, kind: Transfer) -> bool` (allows Copy into same folder as duplicate, forbids self/subfolder).
- `pub fn mark_copy_only(items, for_how_long: Duration)` (`DRAG_LIMIT = 600s`, `AFTER_DRAG = 5s`).

**Critical Windows 11 Edge Cases / Fixes:**
- **Perf fix (issue 674)**: `data_object()` binds parent `IShellFolder` once and calls `sf.ParseDisplayName` on relative child names instead of `SHParseDisplayName` per full path (~1.5 ms × 20k = 30s freeze). Falls back to full path parse when needed.
- **Deferred archive drag (issue 2365)**: `#[implement(IDataObject)] struct DeferredDrop` starts `SHDoDragDrop` immediately while background extraction runs:
  - `GetData(CF_HDROP)` joins the extraction handle only when the drop target requests paths; serves `Preferred DropEffect = DROPEFFECT_COPY`.
  - `EnumFormatEtc(DATADIR_GET)` returns `SHCreateStdEnumFmtEtc(&[CF_HDROP, preferred_fmt])` **without** joining extraction, otherwise browsers/mail/Office reject the drag before drop.
- **Cross-thread drag input (issue 1067)**: Must run on `sta::run_drag`, check `GetAsyncKeyState` for button still down, attach `AttachThreadInput(GetCurrentThreadId(), ui_thread, true)` around `SHDoDragDrop`, and immediately call `buttons_into_key_state()` (`GetKeyboardState`/`SetKeyboardState` for `VK_LBUTTON`, `VK_RBUTTON`, `VK_CONTROL`, `VK_SHIFT`, `VK_MENU`) because `AttachThreadInput` resets the thread's logical key state (otherwise ~1 in 5 drags immediately drops at origin).
- **Swapped mouse buttons (issue 1159)**: `physical_button(vk, GetSystemMetrics(SM_SWAPBUTTON) != 0)` flips `VK_LBUTTON` ↔ `VK_RBUTTON` when calling `GetAsyncKeyState`.
- **Ghost `SysDragImage` windows (issue 80)**: After `SHDoDragDrop` returns (and `AttachThreadInput` detaches — **issue 2714**), enumerate top-level windows belonging to `GetCurrentProcessId()` with class `"SysDragImage"` and call `ShowWindow(hwnd, SW_HIDE)`. Re-run on a background timer at `600 ms`, `1400 ms`, `3000 ms` (guarded by drag serial), plus call `sweep_drag_images()` on window click/activation.

---

## 6. Archive Support — `rf-archive/Cargo.toml` & `rf-archive/src/lib.rs`

**Supported Formats (`formats()`):**
- **ZIP family**: `.zip`, `.jar`, `.apk`, `.nupkg`, `.vsix`, `.cbz` — list, extract, create (deflate/store), add, delete; ZipCrypto + AES read, AES-256 write.
- **7z family**: `.7z`, `.cb7` — list, extract, create (LZMA2/copy), add, delete; AES-256 + header encryption.
- **TAR family**: `.tar`, `.tar.gz`/`.tgz`, `.tar.zst`/`.tzst`, `.tar.xz`/`.txz`, `.tar.bz2`/`.tbz2`/`.tbz`, `.cbt` — list, extract, edit; `Format` enum supports creating `Zip`, `SevenZ`, `TarZst`, `Tar`, `TarGz`.
- **Single-file streams**: `.gz`, `.xz`, `.zst`, `.bz2` — list, extract.
- **RAR**: `.rar`, `.cbr`, `.partN.rar`, `.r00`/`.r01`… — list, extract via `rarchive` (RAR 1.5–5; passwords on RAR 3–5).
- **ISO / UDF**: `.iso` — ISO 9660 + Rock Ridge + Joliet, UDF 1.02–2.01; list, extract.
- **Split volumes**: `.001` (detected via `volume::split_number` + magic-byte sniffing `sniff_kind` for misnamed `.cbz`/`.cbr`/`.cb7` or split sets).
- **Browser-numbered tar names (issue 1973)**: `numbered_tar_kind` handles `name.tar (2).gz` etc.

**Public Types & Re-exports:**
- `Cancelled`, `PasswordError { Required, Wrong }`
- `Options { password, only, max_bytes, taken }`
- `Taken { KeepBoth, As(String), Replace, Skip }`
- `Clash { name, size, modified_ms, there }`
- `Place { Folder, Named, Smart }`
- `CompressOptions { password, dict_size, volume_size }`
- `ArchiveEntry { path, size, packed, is_dir, modified_ms, encrypted }`
- `Progress { done_bytes, total_bytes, current }`, `ExtractStats { files, dirs, bytes, renamed, skipped }`, `CompressStats { path, files, dirs, bytes, archive_bytes }`
- `pub fn formats() -> &'static [&'static str]`, `is_supported(path)`, `is_numbered_tar_name(name)`, `smart_extract_dir(archive)`, `single_root(entries)`
- Re-exports: `edit::{EditStats, add, create_dir, delete, is_editable, rename}`, `volume::volume_set`, `winrar::{compress_rar, rar_exe}`.

**Cargo Dependencies (`rf-archive/Cargo.toml`):**
- `anyhow`, `chrono`, `crc32fast`, `tar`
- `flate2` (`zlib-rs`), `zstd` (`zstdmt`), `bzip2 = "0.6"`
- `zip` (`deflate-flate2-zlib-rs`, `deflate64`, `aes-crypto`)
- `sevenz-rust2` (`compress`, `aes256`), `lzma-rust2` (`std`, `xz`, `encoder`)
- `rarchive = "0.1"`
- `hadris-iso`, `hadris-fs`, `hadris-io`, `hadris-udf`, `hadris-storage`
- `windows` features: `Win32_System_Time`, `Win32_Globalization`, `Win32_System_Registry`, `Win32_Foundation`, `Win32_Storage_FileSystem`.

**Security & Policy Rules:**
- **Zip-slip & symlink-parent escape**: Abort on `..` / absolute paths; `unlinked()` renames any intermediate directory in `dest` that is a symlink/junction (`file_type().is_symlink()`) to `sub (2)` while still allowing OneDrive cloud reparse points to merge normally.
- **Illegal Windows characters**: Replace with `_`.
- **Zip bombs**: Enforce `Options::max_bytes`, `LIST_DECODE_MAX = 1 << 30`, `LIST_TAR_MAX = 2_000_000`.
- **Collisions**: Default is auto-rename `name (2).ext` (never overwrite unless `Taken::Replace`). Handle `split_name` char-boundary safety for Unicode lowercasing (e.g., Turkish `İ`).
- **Localization note**: `rf-archive` currently contains Turkish error/fallback strings (e.g., `"Arşiv"`, `"Güvensiz arşiv girdisi"`); replace with English / i18n keys during port.
