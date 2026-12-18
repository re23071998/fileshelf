# Porting Spec: `rustyfiles` → `file-explorer-re` (Phase 1 & Phase 2)

Target: Windows 11 24H2 / IoT Enterprise LTSC (build `26100`).
Source repo: `D:\Code\rustyfiles` → destination crates: `fe-core` (`crates/core`), `fe-win` (`crates/win`), `fe-app` (`crates/app`).

> **Note on `fe-core` dev perf**: Add `[profile.dev.package.fe-core] opt-level = 2` (already present in `D:\Code\file-explorer-re\Cargo.toml`) so natural sort on 100k-entry folders stays fast in debug builds.

---

## 1. Fast Windows Directory Enumeration & Metadata

### Source files & symbols
- `rf-core/src/entry.rs`
  - `attrs` constants (`READONLY`, `HIDDEN`, `SYSTEM`, `DIRECTORY`, `ARCHIVE`, `REPARSE_POINT`, `COMPRESSED`, `OFFLINE`, `ENCRYPTED`, `RECALL_ON_OPEN`, `RECALL_ON_DATA_ACCESS`).
  - `EntryKind { Dir, File }`, `Entry` (stores `name: Arc<str>`, lower-case shared `ext: Arc<str>`, `size`, `modified_ms`, `created_ms`, `attrs`, `label: Option<Arc<str>>`, `link: bool`, `cloud: bool`). Parent path is stored once on the listing to keep 100k-item folders compact.
  - `Entry::shown()`, `is_dir()`, `is_hidden()`, `is_system()`, `is_symlink()`, `is_cloud_placeholder()`, `stem_len()` (computed from original `name`, not lower-cased `ext`, to avoid UTF-8 byte-length drift).
- `rf-win/src/listing.rs`
  - `ListError`, `list_dir(dir, batch_size, cancelled, on_batch)`, `list_dir_here(...)`, `has_subfolder(dir)` (uses `FindExSearchLimitToDirectories`, stops at first subfolder), `stat_entry(dir, name)`, `to_entry(&WIN32_FIND_DATAW)`, `find_failure(code, drive_root)`, `is_drive_root(dir)`, `is_cloud_tag(tag)`, `is_link_tag(tag)`.
  - Uses `FindFirstFileExW` with `FindExInfoBasic` + `FindExSearchNameMatch` + `FIND_FIRST_EX_LARGE_FETCH`, then `FindNextFileW` + `FindClose`.
  - Streams batches (`batch.len() >= batch_size`) to `on_batch` and polls `cancelled()` between batches so callers keep the UI thread responsive.
  - **Reparse points & cloud placeholders**: inspects `WIN32_FIND_DATAW.dwReserved0`:
    - `is_link_tag`: `IO_REPARSE_TAG_MOUNT_POINT` (`0xA000_0003`) | `IO_REPARSE_TAG_SYMLINK` (`0xA000_000C`) → `Entry::link`.
    - `is_cloud_tag`: `tag & !0x0000_F000 == 0x9000_001A` (`IO_REPARSE_TAG_CLOUD` and all 16 provider subtypes) → `Entry::cloud`. Needed because some providers omit `OFFLINE`/`RECALL_*` bits (issue 1719).
  - **Denied legacy junctions** (e.g. `C:\ProgramData\Application Data`): on `ERROR_ACCESS_DENIED`, calls `std::fs::read_link` → `joined_target` → retries `list_dir_here(&target, ...)` while keeping the displayed path as the link (issue 2047).
  - **Network & blank disc edge cases**: skips `desktop.ini` lookup when `localized::is_network(dir)`; gates SMB paths via `netprobe::answers` (2s fail-fast vs 21s+ SMB timeout); `find_failure` maps errors `1` (`ERROR_INVALID_FUNCTION`) and `1005` (`ERROR_UNRECOGNIZED_VOLUME`) on drive roots to `Ok(0)` (empty blank disc, issue 1834).
- `rf-win/src/wide.rs`
  - `wide()`, `shell_name()`, `from_wide()`, `long_path()` (converts `/` → `\`, prepends `\\?\` or `\\?\UNC\`).
- `rf-win/src/localized.rs`
  - `folder_label(dir, attrs)`, `label_if_known(dir)` (cache-only, safe during render), `is_known(dir)`, `warm(dirs)`, `is_network(p)`, `expand_env(s)`.
  - Reads `[.ShellClassInfo] LocalizedResourceName=` only when `DIRECTORY` and `(READONLY | SYSTEM)` are set; resolves `@...` via `SHLoadIndirectString`; cached in two `Mutex<HashMap<...>>` (capped at 4096 entries).
- `rf-win/src/syncroots.rs`
  - `SyncRoot`, `list()` — reads `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager` (no package identity or WinRT required).

### Dependencies & `windows` features
- `fe-core`: `anyhow`, `thiserror`, `chrono` (for `format::filetime_to_unix_ms`).
- `fe-win`: `windows-core`, `windows-registry`, `encoding_rs` (optional, for legacy ANSI `desktop.ini`).
- `windows` features: `Win32_Foundation`, `Win32_Storage_FileSystem`, `Win32_UI_Shell` (`SHLoadIndirectString`).

---

## 2. Natural Sorting & Filtering

### Source files & symbols
- `rf-core/src/sort.rs`
  - `SortKey { Name, Modified, Created, Size, Type, Tag, Path, Sync }`, `SortDir { Asc, Desc }`, `SortSpec`, `SortThen` (`MAX_THEN = 3`).
  - `natural_cmp(a, b)`, `natural_cmp_with(collate, a, b)`, `natural_ascii(a, b)`, `cmp_digits(x, y)`, `set_char_collator(fn(char, char) -> Ordering)`, `set_turkish_collation(bool)`.
  - **Perf tricks**:
    - `SortSpec::sort_indices(&entries, &mut idx: &mut [u32])` sorts indices instead of moving `Entry`.
    - Allocation-free ASCII fast path (`natural_ascii`).
    - `cmp_digits` strips leading zeros and compares lengths then bytes (no integer overflow on long digit runs).
    - **Total-order guard**: `OTHER = 0x10000`; platform collator is called *only* when both characters have weight `>= OTHER`, preventing non-transitive cycles that make `sort_unstable_by` panic (issue 1071).
- `rf-core/src/sortkeys.rs`
  - `NO_RANK = u32::MAX`, `ATTR_PINNED = 0x0008_0000`, `SYNC_ONLINE_ONLY`..`SYNC_NONE`.
  - `sync_rank(&Entry)`, `tag_rank(tags, order_of)`, `path_cmp(a, b)`, `rank_paths(folders)` (sorts distinct lower-cased folder keys once, returns `u32` rank per entry), `patch_ranked(...)` (`O(n + k log n)` incremental watcher update).
  - **Gotcha**: `ATTR_PINNED` without `Entry::cloud == true` must return `SYNC_NONE` (disconnected historical sync folders leave the pinned bit behind, issue 3437).
- `rf-win/src/collate.rs`
  - `compare_chars(a, b)`, `compare_strs(a, b)`, `sort_key(locale, c)` using `LCMapStringEx(..., LCMAP_SORTKEY, ...)`.
  - Caches NLS sort keys per character in `thread_local! RefCell<HashMap<char, Rc<[u8]>>>`.
- `rf-core/src/entry.rs` + `rf-core/src/namefilter.rs`
  - `Filter { show_hidden, show_system, dot_hidden, query, patterns, folders_only }`, `Filter::accepts(&Entry)` (always retains `.lnk` even when `patterns` / `folders_only` filter files, issue 1298).
  - `Query` parsed & case-folded once per thread (`thread_local! LAST`); supports `re:` regex combined with `;`, `*`/`?` wildcards (`glob_ascii` fast path for ASCII), and plain substring.
  - `NameFilter` (`has_ext_word`, `parse`, `ext_ok`) for `ext:pdf,docx` / `-ext:lnk` tokens with ASCII fast path and NFC + lowercase fallback for non-ASCII.

### Dependencies & `windows` features
- `fe-core`: `serde`, `regex`, `unicode-normalization`.
- `windows` features: `Win32_Foundation`, `Win32_Globalization` (`LCMapStringEx`, `LCMAP_SORTKEY`).

---

## 3. Drives, Known Folders, & Recycle Bin

### Source files & symbols
- `rf-win/src/drives.rs`
  - `DriveKind { Fixed, Removable, Network, Optical, RamDisk, Unknown }`, `Drive { root, letter, label, kind, total, free, fs, external, no_media }`.
  - `list_drives()`, `visible_drives()`, `list_drives_except(skip)`, `drive_mask()` (`GetLogicalDrives()`), `letter_present(letter)`, `policy_hidden()` (reads `HKCU`/`HKLM\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer\NoDrives`).
  - `mapped_drives()` (`WNetGetConnectionW`), `share_label(share)`, `mapped_label(share)` / `set_mapped_label(share, label)` (`HKCU\...\Explorer\MountPoints2\##server#share\_LabelFromReg`).
  - `external_bus(letter)` (USB=`7`, 1394=`4`, SD=`12`, MMC=`13`), `seek_penalty(path)` (`IOCTL_STORAGE_QUERY_PROPERTY` / `StorageDeviceSeekPenaltyProperty`), `space_of(root)`, `label_and_fs_of(root)`, `slow_to_read(path)`.
  - **Stall avoidance**: queries `volume_of` per drive in parallel on spawned threads with `NETWORK_WAIT = 400 ms` timeout so offline mapped drives don't block the sidebar (issue 194). `visible_drives()` filters `no_media` (empty card-reader slots returning `ERROR_NOT_READY`, issue 1206).
  - **Drive change notifications**: `rf-win/src/drives.rs` has no `WM_DEVICECHANGE` listener; it exposes `drive_mask()` (`GetLogicalDrives()`) for cheap polling to detect plug/unplug.
- `rf-win/src/known.rs`
  - `KnownFolder { Desktop, Downloads, Documents, Pictures, Music, Videos, Profile }`, `PINNED_DEFAULTS`, `path()` (`SHGetKnownFolderPath` + `CoTaskMemFree`), `known_folders()`, `this_pc_name()` (shell parsing names `::{20D04FE0-...}\::{...}` so redirected folders keep their real icon even if `desktop.ini` wasn't synced).
- **Quick Access**: No Quick Access module exists in `rf-win/src` (grep for `"Quick Access"` returned 0 matches). If needed later, jump lists live in `rf-win/src/jumplist.rs` and `rf-win/src/jumplists/` (uses `cfb`).
- `rf-win/src/recycle.rs`
  - `RecycleItem { name, original_location, deleted_ms, size, parsing_path, is_dir }`.
  - `bin_folder()` (`SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder)` → `SHBindToObject::<IShellFolder2>`), `for_each_item`, `read_item` (`PKEY_DELETED_FROM`, `PKEY_DATE_DELETED`, `PKEY_SIZE`, `SFGAO_FOLDER | SFGAO_STREAM`), `SHEmptyRecycleBinW`, `SHQueryRecycleBinW`.
  - **Gotcha**: compressed `.zip` folders report `SFGAO_FOLDER | SFGAO_STREAM`, so `read_item` cross-checks `std::fs::symlink_metadata` via `rf_core::recycle_bin::is_real_folder`.

### Dependencies & `windows` features
- `fe-win`: `windows-registry`, `serde` (for `DiskKind`).
- `windows` features: `Win32_Storage_FileSystem` (`GetLogicalDrives`, `GetDriveTypeW`, `GetVolumeInformationW`, `GetDiskFreeSpaceExW`, `CreateFileW`), `Win32_NetworkManagement_WNet` (`WNetGetConnectionW`), `Win32_System_IO` (`DeviceIoControl`), `Win32_System_Ioctl` (`IOCTL_STORAGE_QUERY_PROPERTY`), `Win32_System_Com`, `Win32_System_Variant`, `Win32_System_SystemServices`, `Win32_UI_Shell`, `Win32_UI_Shell_Common`.

---

## 4. Live Filesystem Watching

### Source files & symbols
- `rf-win/src/watch.rs`
  - `DirWatch` (drop to stop), `Changes { names: Vec<String>, rescan: bool }`, `watch_dir`, `watch_dir_tree`, `watch_dir_changes`.
  - Uses `notify = "8"` (`notify::recommended_watcher` → `ReadDirectoryChangesW` on Windows).
  - Filters out `notify::EventKind::Access(_)`.
  - **Burst & overflow handling**: deduplicates direct-child names; sets `rescan = true` (clears `names`) on `ev.need_rescan()`, empty `ev.paths`, watcher error, non-direct child, or `names.len() > MAX_NAMES` (`256`).
  - **Debounce + starvation bound**: waits for `debounce` quiet period after the first event, capped at `max_wait = debounce * 5` so continuous background bursts still trigger periodic updates.
  - **Long-path fix**: converts `dir` to `\\?\` prefix when `dir.as_os_str().len() >= 240` because `notify` opens directories without it and silently stops watching past `MAX_PATH`.
- `rf-win/src/tree_watch.rs`
  - `TreeWatch`, `TreeChanges { paths: Vec<PathBuf>, rescan: bool }`, `watch_tree` (`RecursiveMode::Recursive`, `MAX_PATHS = 2048`, same `max_wait = debounce * 5` loop).

### Dependencies
- `notify = "8"`, `crossbeam-channel = "0.5"`, `anyhow = "1"`.

---

## 5. Shell Icons & Thumbnails

`rf-win` does **not** use `SHGetFileInfoW` / `IImageList` (grep returned 0 hits); it uses `IShellItemImageFactory` directly.

### Source files & symbols
- `rf-win/src/thumbs.rs`
  - `Bgra { width: u32, height: u32, data: Vec<u8> }` (straight-alpha BGRA, top-down rows).
  - `Kind { Icon, Thumbnail, ThumbnailOnly }`, `Request`, `Response`.
  - `get_image(path, size, kind)`, `shell_image(path, size, kind)`, `hbitmap_to_bgra(hbmp)`, `picture_only(path, size)`, `keep_gdiplus_alive()`, `fit_to(b, size)`, `is_folder_preview(&Bgra)`, `icon_step(size)`, `thumbnail_ask_px(size, folder)`, `kept_px(size, fit)`, `folder_has_own_icon(attrs)`, `has_unique_icon(ext)`, `has_provider(ext)`, `foreign_picture_provider(ext)`.
  - `ThumbPool::new(workers, on_done)` / `with_priority(workers, foreground, on_done)`:
    - Workers call `ensure_com()` and run with `THREAD_MODE_BACKGROUND_BEGIN` + `THREAD_PRIORITY_BELOW_NORMAL`.
    - Adds 1 dedicated `rf-thumb-quick` worker for icons & common pictures so slow third-party handlers can't starve them (issue 2397).
    - Optional lazy 2-thread normal-priority `Lane` (`URGENT_KEEP = 2`) for `urgent` preview requests.
    - LIFO across frames (`ONE_FRAME = 12 ms`), FIFO top-to-bottom within a frame (issue 2396). Backlog capped at 512 (drains oldest 256 with `dropped: true`).
  - **Key Windows gotchas in comments**:
    - `keep_gdiplus_alive()`: holds a `GdiplusStartup` reference for process lifetime to avoid `DllMain` loader-lock deadlocks when third-party handlers (e.g. Corel `FileInfoProvider.dll`) call `GdiplusStartup` under the loader lock.
    - `GetDIBits` with negative `biHeight` forces top-down rows (EXIF-rotated photos return top-down DIBs that `GetObjectW` misreports as bottom-up).
    - Alpha fixup: opaque shell thumbnails often have `alpha == 0` (rewrite to `255`); otherwise un-premultiply RGB (shell returns premultiplied, GPUI expects straight alpha).
    - Folder previews are requested at `>= 256 px` to avoid flattened black-square alpha at medium tile sizes (issue 2495); `is_folder_preview` rejects opaque black squares and tiny centered icons (`< 50%` of longest side).
    - `icon_step` snaps icon requests to `[16, 20, 24, 32, 40, 48, 64, 96, 128, 256]` and downscales with premultiplied `CatmullRom` to eliminate dark rims (issue 253).
    - `foreign_picture_provider` checks `HKCR\CLSID\{clsid}\InprocServer32` outside `SystemRoot` so third-party codec DLL crashes don't take down the process (issue 3004).
    - `thumb_limit::run` isolates shell thumbnail calls with a timeout thread so hung providers don't permanently block workers (issue 2193).
- `rf-core/src/thumbcache.rs`
  - Pure LRU budget rules (`DEFAULT_MB = 64`, `MIN_MB = 16`, `MAX_MB = 2048`, `NOMINAL = 16 KiB` floor per slot, `eviction_victims` trims to 90%).
- `rf-win/src/thumb_disk.rs`
  - Optional on-disk cache (`RFTC` v1, JPEG q85 opaque / QOI with alpha, `DEFAULT_LIMIT_MB = 512`, `MIN_COST = 2 ms`, `MAX_PX = 512`, atomic temp-file rename).
- **GPUI integration** (`rf-app/src/image_cache.rs`)
  - `to_render_image(b: &Bgra) -> Option<Arc<RenderImage>>`:
    ```rust
    let buf = image::RgbaImage::from_raw(b.width, b.height, b.data.clone())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
    ```
    Passes straight-alpha BGRA bytes directly to `RenderImage` (no CPU channel swap needed for GPUI's Windows renderer).
  - `ImageCache` wraps `ThumbPool`, `SHARED_ICONS`, LRU `thumb_use` map, and `evicted: Vec<Arc<RenderImage>>` for GPU atlas cleanup.

### Dependencies & `windows` features
- `fe-win`: `crossbeam-channel`, `parking_lot`, `image`, `anyhow`, `log`.
- `windows` features: `Win32_Foundation`, `Win32_Graphics_Gdi` (`GetDC`, `ReleaseDC`, `GetObjectW`, `GetDIBits`, `DeleteObject`), `Win32_Graphics_GdiPlus` (`GdiplusStartup`), `Win32_System_Threading` (`GetCurrentThread`, `SetThreadPriority`, `THREAD_MODE_BACKGROUND_BEGIN`), `Win32_System_Registry`, `Win32_UI_Shell` (`IShellItemImageFactory`, `SHCreateItemFromParsingName`, `AssocQueryStringW`).

---

## 6. Phase 2 File Ops Preview (Brief List)

- **`IFileOperation` (copy / move / rename / recycle / delete + progress & undo)**: `rf-win/src/fileops.rs` (`Transfer`, `new_op`, `set_dialog_owner` to avoid UAC/Access Denied windows opening behind the app — issue 187, `shell_copy`, `transfer`, `FOF_ALLOWUNDO`, `FOFX_ADDUNDORECORD`, `FOFX_RECYCLEONDELETE`, `FOF_RENAMEONCOLLISION`, `FOFX_SHOWELEVATIONPROMPT`). Supervised via `rf-win/src/engine_guard.rs` so calls fail cleanly when no shell window exists.
  - Non-shell fast paths also exist in `rf-win/src/fastcopy.rs`, `rf-win/src/fastdelete.rs`, and `rf-win/src/fastrecycle.rs` if needed later.
- **Windows clipboard (`CF_HDROP`)**: `rf-win/src/clipboard.rs` (`set_files`, `clear`, `sequence`, writes `CF_HDROP` + `"Preferred DropEffect"` (`DROPEFFECT_COPY | DROPEFFECT_LINK` or `DROPEFFECT_MOVE`) + `"Shell IDList Array"` CIDA for Paste Shortcut).
  - `windows` features: `Win32_System_DataExchange`, `Win32_System_Memory`, `Win32_System_Ole`, `Win32_UI_Shell`.
- **Native context menu**: `rf-win/src/ctxmenu.rs` (`IContextMenu`, `IContextMenu2`, `IContextMenu3`, `MenuOutcome`, `ExtraItem`, `menu_for_items`), hosted on the dedicated shell STA thread (`rf-win/src/sta.rs`). Handles `C:\Users\<name>` fallback via parent folder (issue 801) and multi-folder selections using the first item's associations (issue 743).
  - `windows` features: `Win32_System_Com`, `Win32_System_Ole`, `Win32_UI_Shell`, `Win32_UI_WindowsAndMessaging`.
- **Opening files (`ShellExecuteExW`)**: `rf-win/src/shell.rs` (`ensure_com`, `mark_ui_thread`, `off_ui` — runs `ShellExecuteExW` on a helper thread when called from the UI thread to prevent modal message-pump `RefCell already borrowed` panics, issue 674; `launch_monitor` sets `SEE_MASK_HMONITOR`, issue 3216; `open`, `run_program`, `note_recent` via `SHAddToRecentDocs`).
  - `windows` features: `Win32_System_Com`, `Win32_UI_Shell`, `Win32_UI_WindowsAndMessaging`, `Win32_Graphics_Gdi`.

---

## 7. Windows 11 24H2 (Build 26100) Quirks / Gotchas

- **No Phase 1/2 code-level workarounds gated on build `26100` / `24H2`** exist in `listing.rs`, `drives.rs`, `known.rs`, `watch.rs`, `thumbs.rs`, `fileops.rs`, `clipboard.rs`, `ctxmenu.rs`, or `shell.rs`.
- All `24H2` / `26100` branches in `rf-win/src` are confined to out-of-scope shell/desktop modules:
  - `desktop/wallhost.rs` (`WIN11_24H2_BUILD = 26_100`: `WorkerW` is a child of `Progman` below `SHELLDLL_DefView`).
  - `sysstatus/wifi.rs` (Wi-Fi SSID enumeration requires location permission on 24H2+).
  - `tray_wire/mod.rs` and `tray_wire/service.rs` (unverified on 24H2/26H2).
  - `osver.rs` only references `26100` in unit tests.
