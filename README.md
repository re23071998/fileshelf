<div align="center">
<img src="crates/app/assets/fileshelf.svg" alt="Fileshelf" width="200"/>

# Fileshelf

A multi-pane, multi-tab file manager for Windows.

<br />

<p align="center">
  <img src="docs/images/panes-tree.png" alt="Multi-Pane" width="900" style="border-radius: 8px; box-shadow: 0 8px 30px rgba(0,0,0,0.3);" />
</p>

</div>

---

> [!NOTE]
> **Under Active Development**  

---

## Features

All the Windows file management basics with multi-pane, multi-tab workflows and some power-user features:
- **Split panes, tabs & session restore**: arbitrary horizontal and vertical splits inspired by VS Code, independent tabs and history per pane, and automatic window, layout, and tab restore.
- **View modes & customization**: justified-row Pictures wall (no cropping), inline Tree Details, Finder-style Columns, and global or per-folder icon size and spacing controls.
- **Multi-folder creation**: create entire folder trees in one go using `/`, `|`, and nested `{a,b,c}` brace syntax, with a live preview and brace autocomplete.
- **Batch rename**: live-preview Find & Replace (with regex), pattern templates (`{n:03}`, `{name}`, `{ext}`, `{date}`), case conversion, prefix/suffix, and swap-safe conflict handling.
- **Quick-open fuzzy search**: instant `Ctrl+F` popup across the current folder and subfolders with character highlights, `ext:` / `-ext:` filters, `*`/`?` wildcards, and `re:` regex.
- **Built-in archives**: browse `.zip`, `.7z`, `.rar`, `.tar.*`, `.iso`, and `.001` splits like folders; create encrypted archives; add, rename, or delete inside ZIP, 7z, and TAR in place.
- **Optional Windows integration**: Windows File Explorer replacement (`Win+E`, Recycle Bin, This PC), Show in Folder, Explorer catcher, and partial Open/Save dialog replacement.

<details>
<summary>Expand feature details</summary>

### 1. Split Panes & Session Restore
Split any pane side-by-side (`Ctrl+\`) or top-to-bottom (`Ctrl+Shift+\`) as many times as you like—inspired by VS Code. Each pane has its own tabs, history, view mode, and selection. Open windows, window positions, split layouts, and tabs are automatically saved and restored when you reopen Fileshelf.

### 2. Specialized View Modes & Per-Folder Customization
- **Pictures View**: A photo and video wall that packs media edge-to-edge at its true aspect ratio with no cropping, while keeping non-media items neatly grouped underneath.
- **Tree Details**: Expand subfolders inline directly inside the Details list.
- **Columns View**: Finder-style cascading columns for drilling through deep folder hierarchies.
- **Customize View**: Adjust icon sizes and spacing either globally or per folder.

### 3. Multi-Folder Creation Syntax
When creating a new folder, you can create an entire folder tree at once using slashes, pipes, and curly braces, complete with a live preview (up to 500 folders at a time):

```text
folderA\folderAA\{subA,subB,subC}|folderB\folderBB\{subA\{subsubA1,subsubA2},subB,subC{subsubC1,subC2}}
```

- `\` or `/` nests folders inside each other
- `|` creates separate top-level branches
- `{a,b,c}` creates sibling folders (and can be nested) with brace autocomplete and filename validation

### 4. Batch Rename
Select multiple items and rename them to open a live-preview batch rename window:
- **Find & Replace**: Plain text or regular expressions, with optional case sensitivity.
- **Pattern Templates**: Numbered counters (`{n}`, `{n:03}` with custom start and step), original name (`{name}`), extension (`{ext}`), and dates (`{date}`, `{created}`, `{today}`).
- **Case Conversion**: Lowercase, Uppercase, or Title Case.
- **Prefix / Suffix**: Add text before or after names, with an option to include or preserve extensions.
- **Swap-Safe Renaming**: Automatically detects name conflicts and safely handles name swaps (like `a.txt ↔ b.txt`) without failing halfway through.

### 5. Quick-Open Fuzzy Search (`Ctrl+F`)
Press `Ctrl+F` for an instant search popup that ranks matches in both the current folder and subfolders, highlighting matched characters as you type:
- **Fuzzy & Substring**: Type partial words or initials to find files fast.
- **Extension Filters**: Use `ext:png,jpg` to include extensions or `-ext:tmp,lnk` to exclude them.
- **Wildcards**: Supports `*` and `?` patterns.
- **Regular Expressions**: Prefix with `re:` for regex searches.

### 6. Built-In Archive Browsing, Editing & Compression
Open archives just like regular folders—no extra popups or banners—and open individual files inside without extracting everything first:
- **Read & Extract**: `.zip`, `.7z`, `.rar` (including multi-part `.partN.rar` and `.r00` sets), `.tar` (`.gz`, `.zst`, `.xz`, `.bz2`), single compressed files (`.gz`, `.xz`, `.zst`, `.bz2`), `.iso` disc images, `.jar`/`.apk`/`.nupkg`/`.vsix`/`.cbz`/`.cbr`, and `.001` split archives.
- **Create**: `.zip` (with optional AES-256 encryption), `.7z` (with optional AES-256 and header encryption), `.tar`, `.tar.gz`, `.tar.zst`, optional `.001` splitting, and optional WinRAR integration if installed.
- **Edit in Place**: Add, rename, delete, or create folders directly inside ZIP, 7z, and TAR archives without recompressing untouched files.
- **Safe Extraction**: Protects against malicious archive paths, cleans up illegal Windows characters automatically, skips symlinks, and auto-renames conflicting files instead of overwriting them.

### 7. Optional Windows Integration (No Admin Required)
All Windows integrations are per-user only and can be turned off cleanly at any time:
- **Default File Manager**: Open folders, `Win+E`, Recycle Bin, and This PC in Fileshelf, and optionally associate archives in Windows Default Apps.
- **Show in Folder**: Clicking "Show in folder" in browsers and other apps jumps straight to the file in Fileshelf without flashing Windows File Explorer.
- **Explorer Catcher**: Optionally catches apps that launch `explorer.exe` directly and redirects them into Fileshelf.
- **Open / Save Dialog Replacement (Partial)**: Use Fileshelf as your Open, Save, and Folder picker across apps—complete with search, your open Fileshelf tabs (up to 8), per-app remembered or pinned start folders, and a per-app fallback list for apps where you prefer the native Windows dialog.

</details>

## How It Works

<details>
<summary>Expand technical details</summary>

### GPU-Accelerated UI & Single-Instance IPC
Fileshelf renders with **`rf-gpui`** (a Windows-tuned fork of Zed's GPUI using Direct3D 11) and **`gpui-kit`**. A single-instance guard (`fe-win/src/single_instance.rs`) claims a per-user/per-config named Win32 mutex (`Local\fileshelf-<user>`) and serves an inbound named pipe (`\\.\pipe\fileshelf-<user>`). Subsequent launches forward paths, `--select`, `--mount`, or `--pick <pipe>` commands to the primary instance and exit immediately.

### Fast Win32 Directory Enumeration & Cloud Awareness
Directory listing (`fe-win/src/listing.rs`) calls `FindFirstFileExW` with `FindExInfoBasic` and `FIND_FIRST_EX_LARGE_FETCH` over `\\?\` extended-length paths, streaming batches off the UI thread with cooperative cancellation:
- Inspects `WIN32_FIND_DATAW.dwReserved0` directly for `IO_REPARSE_TAG_SYMLINK`, `IO_REPARSE_TAG_MOUNT_POINT`, and all 16 `IO_REPARSE_TAG_CLOUD` subtypes (OneDrive, iCloud, etc.) so cloud placeholders are flagged without hydrating them.
- Handles Windows edge cases: falls back through `read_link` on access-denied legacy junctions (e.g., `C:\ProgramData\Application Data`), treats blank optical discs (`ERROR_INVALID_FUNCTION` / `ERROR_UNRECOGNIZED_VOLUME`) as empty rather than errored, and caches localized `desktop.ini` folder names via `SHLoadIndirectString` (skipped on network paths).
- Natural sorting (`fe-core/src/sort.rs` + `fe-win/src/collate.rs`) delegates character collation to Windows' `LCMapStringEx(LCMAP_SORTKEY | NORM_IGNORECASE)` with a thread-local cache so sort order matches the user's Windows locale.
- Network folders are gated by a parallel TCP probe on ports `445` and `139` (`fe-win/src/netprobe.rs`, 2 s timeout, cached for 5–60 s) to avoid Windows' 21 s+ SMB hang on offline servers while skipping WSL, WebDAV, and WinFsp/rclone redirectors.

### Quick-Open Fuzzy Search Pipeline
Search is split between pure-Rust query scoring (`fe-core/src/search.rs`) and a two-stage popup controller (`fe-app/src/search_popup.rs`):
- **Query Parsing & Scoring**: `SearchQuery::parse` extracts `ext:` / `-ext:` filters and switches between `Regex` (`re:`), `Glob` (`*` / `?`), `Fuzzy`, or `All` mode, returning a numeric rank plus exact character indices (`highlight_runs`) for both filenames and relative paths.
- **Stage 1 — Instant Local Match**: Matches synchronously against the active pane's already-loaded directory listing (top 100 results) with zero disk I/O.
- **Stage 2 — Debounced Async BFS Scan**: After a 60 ms debounce, spawns a cancellable (`AtomicBool`) breadth-first directory walk on a background thread (capped at 150,000 scanned entries and top 150 results). Sorted snapshots stream back over a `crossbeam_channel` every ~65 ms, while existing subfolder matches that still fit the updated query are retained in place between keystrokes so the popup never collapses or flickers.

### Isolated OLE STA Worker Lanes
Windows shell extensions, OLE drag-and-drop, clipboard calls, and preview handlers require Single-Threaded Apartment (STA) COM threads with active Win32 message pumps. `fe-win/src/sta.rs` runs **dedicated isolated STA lanes** (each with its own hidden message window):
- `THREAD` (general shell operations)
- `DRAG_THREAD` (`SHDoDragDrop`)
- `PREVIEW_THREAD` (`IPropertyStore` with `GPS_BESTEFFORT | GPS_OPENSLOWITEM` to avoid cloud hydration)
- `CLIPBOARD_THREAD` (OLE clipboard)
- `MENU_THREADS` (pool for `IContextMenu2`/`IContextMenu3` sessions with 3-second stuck-thread isolation)

This guarantees that a slow or hung third-party shell extension never freezes the GPUI UI thread or blocks unrelated shell work.

### Three-Lane Icon & Thumbnail Pipeline
`fe-win/src/icons.rs` separates image loading into three priority lanes—**`Icon`** (`SIIGBF_ICONONLY`), **`FolderThumbnail`**, and **`Thumbnail`** (`IShellItemImageFactory` / `SHGetImageList` with `SIIGBF_RESIZETOFIT`)—so slow video/image decoders never starve basic file icons or folder previews. A process-lifetime `GdiplusStartup` token prevents third-party shell handlers from deadlocking under the Windows loader lock. Decoded BGRA buffers are stored in a byte-budgeted LRU cache (`fe-core/src/thumbcache.rs`) and converted to GPUI `RenderImage`s.

### Shell File Operations Engine
Copy, move, rename, recycle, and permanent delete (`fe-win/src/fileops.rs`) drive Windows' `IFileOperation` COM API with a custom `IFileOperationProgressSink` on worker threads. It tracks per-item and byte progress, supports pause/cancel, detects missing or stalled Explorer shell engines, handles sharing violations / in-use locks / insufficient disk space, and retries with `FOFX_SHOWELEVATIONPROMPT` when admin elevation is required.

### Dual-Layer Open / Save Dialog Replacement
Replacing Windows' file dialogs reliably across both modern 64-bit apps and legacy/sandboxed apps uses two complementary layers:
1. **In-Process COM Server (`crates/dialog` → `fileshelf_dialog.dll`)**: Registered under `HKCU` for `CLSID_FileOpenDialog` and `CLSID_FileSaveDialog`. Each COM object wraps `comdlg32.dll`'s real `IFileDialog` (loaded directly via `GetProcAddress("DllGetClassObject")` to bypass our own HKCU registration) and mirrors every method call. When `Show()` is invoked, if the caller is not blocklisted and added no unsupported custom controls, it opens an overlapped named pipe and launches `fileshelf.exe --pick <pipe>`. If anything falls back, the already-configured native dialog is shown seamlessly.
2. **Out-of-Process `#32770` Catcher (`fe-win/src/dialog_catch.rs`)**: Catches dialogs from 32-bit (x86) apps, legacy `GetOpenFileNameW` callers, and CIG/hardened processes that block third-party DLLs. It listens via `SetWinEventHook(EVENT_OBJECT_SHOW)` with `SendMessageTimeoutW` hang protection, hides the native dialog while Fileshelf's picker runs, writes the chosen path back into the filename edit control, and clicks `IDOK`. A tiny `--recover-dialog` child process watches stdin so that if Fileshelf ever crashes, any hidden native dialog is immediately restored.

### Zero-Flash `IShellWindows` Registration
`fe-win/src/shell_windows.rs` runs a dedicated STA COM thread implementing `IWebBrowser2` / `IShellBrowser` / `IShellView` and registers active Fileshelf windows (plus resident stand-ins for common folders like Downloads and Desktop) in Windows' `IShellWindows` table. Both the canonical `SHParseDisplayName` PIDL and the `SHGetDesktopFolder().ParseDisplayName` PIDL are registered so Chromium-based browsers and chat apps calling `SHOpenFolderAndSelectItems` route directly into Fileshelf.

### Parallel Archive Engine
`crates/archive` combines pure-Rust and native codecs behind a unified streaming API:
- **Multi-core Deflate (`pardeflate.rs`)**: Splits streams into 1 MiB blocks compressed across all CPU cores (like `pigz`), priming each block with the preceding 32 KiB sliding window and ending with a sync flush so the joined output is a standard RFC 1951 Deflate stream.
- **Chained Volume Reader (`volume.rs`)**: Seamlessly presents `.001`, `.002`, … split archives as a single seekable stream.
- **Raw-Copy Editing (`edit.rs`)**: Adding, renaming, or deleting entries in ZIP or 7z archives copies untouched compressed entries/blocks verbatim without re-encoding.

</details>

## Codebase Structure

Fileshelf is organized as a 5-crate Rust workspace:

```text
fileshelf/
├── Cargo.toml         # Workspace manifest, build profiles, and rf-gpui patch
├── LICENSE            # MIT License
├── docs/              # Design notes, UI references, and porting docs
└── crates/
    ├── core/          # `fe-core` — Pure Rust app logic (models, split workspace, search, sort, rename, folder syntax, persistence)
    ├── win/           # `fe-win` — Windows integration (directory listing, file ops, icons, STA lanes, drag & drop, shell hooks)
    ├── archive/       # `fe-archive` — Archive reading, extraction, parallel compression, and in-place editing
    ├── dialog/        # `fe-dialog` — `fileshelf_dialog.dll` COM server and IPC protocol for Open/Save dialogs
    └── app/           # `fe-app` — `fileshelf.exe` GPUI interface, views, menus, popups, and picker window
```

## Building from Source

### Prerequisites
- **Windows 10 / 11** (64-bit)
- **Rust** (latest stable, supporting Rust 2024)
- **Visual Studio Build Tools** with the C++ desktop workload / Windows SDK

### Build & Run

```powershell
# Fast optimized build for everyday testing
cargo build --profile fast --workspace

# Full release build
cargo build --release --workspace

# Run Fileshelf
cargo run --profile fast --bin fileshelf
```

> **Note:** Building the whole workspace outputs both `fileshelf.exe` and `fileshelf_dialog.dll` (needed if you turn on Open/Save dialog replacement). Debug builds keep their settings separate from release installs so testing won't overwrite your main config.

## Credits

Fileshelf builds on and draws inspiration from the following open-source projects and libraries:

- **[rustyfiles](https://github.com/gelenmedya/rustyfiles)** & **[rf-gpui](https://github.com/gelenmedya/rf-gpui)** — Windows-tuned GPUI fork (`Apache-2.0`) and reference architecture for the Windows shell layer, archive engine, file operations, and dialog interception (`MIT`).
- **[WinRust](https://github.com/HuhDept/WinRust)** — Reference for lightweight native Rust Windows shell tooling (`MIT / Apache-2.0`).
- **[Zed / GPUI](https://github.com/zed-industries/zed)** — GPU-accelerated Rust UI framework (`Apache-2.0`).
- **[gpui-kit](https://github.com/longbridge/gpui-kit)** — UI component library (`Apache-2.0`) with bundled **Lucide** icons (`ISC`).
- **[MacTahoe Icon Theme](https://github.com/vinceliuice/MacTahoe-icon-theme)** — App icon artwork (`GPL-3.0`).
- **[windows-rs](https://github.com/microsoft/windows-rs)** — Official Microsoft Rust bindings for Windows APIs (`MIT / Apache-2.0`).
- **Archive & Filesystem Crates**: [`rarchive`](https://crates.io/crates/rarchive) (`MIT`), [`hadris-iso`](https://crates.io/crates/hadris-iso) & [`hadris-udf`](https://crates.io/crates/hadris-udf) (`MIT`), [`zip`](https://crates.io/crates/zip) (`MIT`), [`sevenz-rust2`](https://crates.io/crates/sevenz-rust2) (`Apache-2.0`), [`lzma-rust2`](https://crates.io/crates/lzma-rust2) (`Apache-2.0`), [`tar`](https://crates.io/crates/tar) (`MIT / Apache-2.0`), [`flate2`](https://crates.io/crates/flate2) (`MIT / Apache-2.0`), [`zstd`](https://crates.io/crates/zstd) (`BSD-3-Clause`), [`bzip2`](https://crates.io/crates/bzip2) (`MIT / Apache-2.0`), and [`notify`](https://crates.io/crates/notify) (`CC0-1.0`).

## License

Fileshelf's source code is licensed under the [MIT License](LICENSE) — Copyright (c) 2026 re23071998.

### Third-Party Non-MIT Licenses
The following included assets and dependencies are distributed under non-MIT licenses:
- **Apache-2.0**: [Zed / GPUI](https://github.com/zed-industries/zed), [rf-gpui](https://github.com/gelenmedya/rf-gpui), [gpui-kit](https://github.com/longbridge/gpui-kit), [`sevenz-rust2`](https://crates.io/crates/sevenz-rust2), [`lzma-rust2`](https://crates.io/crates/lzma-rust2)
- **ISC**: [Lucide](https://lucide.dev/) icons (bundled via `gpui-kit`)
- **GPL-3.0**: [MacTahoe Icon Theme](https://github.com/vinceliuice/MacTahoe-icon-theme) (app icon asset)
- **BSD-3-Clause**: [`zstd`](https://crates.io/crates/zstd)
- **CC0-1.0**: [`notify`](https://crates.io/crates/notify)
