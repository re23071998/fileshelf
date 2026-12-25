# `file-explorer-re` — Progress Summary & Roadmap TODO

This document tracks what is currently implemented across `fe-core`, `fe-win`, `fe-archive`, and `fe-app`, and catalogs what is still missing compared to **Windows File Explorer** and **rustyfiles**.

> **Scope note:** Native Windows Open/Save dialog replacement (`IFileOpenDialog` / `IFileSaveDialog`) and Default File Explorer replacement (`Win+E` / HKCU shell verbs) are intentionally deferred until core file management, navigation, and operations are rock-solid.

---

## 1. What We Have Implemented (Phases 0–2)

### Workspace & Architecture
- **4-crate Rust 2024 workspace**: `fe-core` (pure state/models), `fe-win` (Windows 11 24H2 Win32/COM plumbing), `fe-archive` (multi-format archive engine), `fe-app` (`gpui-kit` UI).
- **Multi-window & recursive split workspace**: multiple explorer windows, tabs per pane (with right-click tab context menu: `Close tab`, `Close other tabs`, `Close tab to the right`, `Close tab to the left`), recursive horizontal/vertical splits (`Ctrl+\`, `Ctrl+Shift+\`), `More Pane Actions` (`Close panel`, `Close other panels`), resizable splitters, window registry (`Bring All to Front`, `Cycle Windows`, `Move Tab to New Window`, `Merge All Windows`).
- **Dry-Run simulation mode** (`--dry-run` / `FE_DRY_RUN=1` / toggle): exercises file ops, conflicts, rename, and archive ops safely without touching disk.

### Browsing, Views & Visuals
- **7 view modes**: Details, Tree Details (inline expandable subfolders), Small Icons (Details-matched 16px icons & 24px row pitch with Windows-style wide horizontal columns and configurable horizontal spacing), Icons, Large Icons, Pictures (aspect-ratio justified photo grid with EXIF/thumbnail aspect tracking), and Columns (Miller columns).
- **Sorting, grouping & live filtering**: natural Windows NLS collation (`CompareStringOrdinal` / `CompareStringEx`), sort by Name/Modified/Type/Size, Group by Name/Modified/Type/Size with collapsible groups, in-folder filter bar (`*`, `ext:png`, `-ext:lnk`, `re:...`).
- **Async streaming & icons**: streamed directory enumeration with cancellation, live `notify` directory watching, background `IconPool` for shell icons and thumbnails (with byte-budgeted LRU cache, desktop.ini custom folder icon awareness, and native Windows folder-with-contents thumbnails).
- **Navigation chrome & Explorer sidebar**:
  - Back/Forward/Up history per tab, clickable breadcrumb bar (auto-hidden on virtual views), and expanded `Go` menu with `Set as Home`.
  - Explorer-only left panel (`166px` min width) with native `gpui-kit` resize handle that snaps into a `44px` compact icon rail when dragged past minimum; `Ctrl+B` / single-click toggles Expanded ↔ Rail and double-click hides it completely (`SidebarMode`).
  - Live Windows 11 Home namespace COM integration (`shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}`) for **Quick Access** (real pinned folders, custom display names & icons synced live across the sidebar, `Quick Access` virtual location, and Dashboard Home widget, DnD reorder, DnD between-item pin, `"pintohome"` / `"unpinfromhome"` sync), **Favorites** (`"pintohomefile"` / `"unpinfromhomefile"` sync), **Recent** files, and **Frequent** folders (sorted by `System.DateAccessed` with manual sorting disabled and dedicated `Name` / `Date Accessed` / `Location` columns), with **Open file location** in virtual views and **Open to the Right** / **Open Below** on sidebar items.
  - **Customizable Home** (`Quick Access` default, switchable via Home context menu to `Dashboard Home` or `User Location` set via `Go → Set as Home`): Dashboard Home provides a 4-column bento widget grid with `Customize` mode, drag-to-reorder, between-card & corner snap-resize handles, `+ Add Widget` (Quick Access, This PC, Favorites, Recent, Frequent, or any folder), per-widget `Details` / `Small Icons` / `Icons` / `Large Icons` + sort settings, dynamic padding, and rigid 1-row scrolling.
  - **GNOME Nautilus–style floating status pill** (default, auto-hides with no selection and stays visible while items are selected; classic bottom `StatusBar` preserved for switching) and title-bar **Toggle Tab Bar** button.

### File Operations & Dialogs
- **Core Win32 file ops (`fe-win::fileops`)**: `IFileOperation`-backed Copy, Move, Recycle, Permanent Delete, Rename (`MoveFileExW` no-replace), New Folder, New Empty File, Create Shortcut (`.lnk` via `IShellLinkW`), Copy as Path, Open in Terminal, Run as Administrator, native Properties sheet, Open With (`SHAssocEnumHandlers` + `SHOpenWithDialog`), packaged Microsoft media app sibling launch (`NeighboringFilesQuery`), and Windows `SHAddToRecentDocs` recording across all file-open paths (`open_path`, `open_path_with_sort`, `open_with_dialog`, and `openwith::invoke`, skipping `shell:` virtual and temp paths).
- **Isolated OLE STA lanes (`fe-win::sta`)**: separate STA worker threads for shell, drag, preview, clipboard, and self-healing menu sessions.
- **Win32 clipboard (`fe-win::clipboard`)**: `CF_HDROP`, `Preferred DropEffect`, CIDA (`Shell IDList Array`), DIB/PNG helpers.
- **Confirmations, conflicts & progress**: WinUI 3–ordered confirmation and conflict dialogs (File: `Replace` / `Keep Both` / `Cancel`; Folder: `Merge` / `Cancel`, plus `Apply to All`), input dialogs, and a separate macOS Finder–inspired stacked **Progress Window** (current file icon / action icon, progress bar, speed, Pause/Resume, Cancel).
- **Undo / Redo stack**: tracks copy, move, rename, recycle, and creation operations.

### Rename, Menus, Right Panel, Archives & Drag-and-Drop
- **Rename**: inline rename across all view modes (smart stem selection, `Tab`/`Shift+Tab` to next/prev item, `Up`/`Down` cursor jump, `Enter`/`Esc`, filename validation) + standalone **Batch Rename** window (find/replace, pattern numbering, case, preview & safe swap planning).
- **Custom menus**: full context menus (empty space, clipboard-aware paste strip, folder, file, exe, archive, mixed) with default-app icons on `Open` and top quick-action icon strip `[Cut | Copy | Rename | Delete]`; complete title-bar menus (`File`, `Edit`, `Go`, `Window`, `Help`).
- **Right panel**: adaptive `9:16`–`21:9` media thumbnail preview (shell icon for non-media files) + single-line `IPropertyStore` metadata (`Type`, `Size`, media fields, `Modified`, `Created`, `Location`, `Attributes`).
- **Archives (`fe-archive` + seamless browsing)**: read/extract `.zip`, `.7z`, `.rar` (incl. multi-volume & encrypted), `.tar`/`.gz`/`.zst`/`.xz`/`.bz2`, `.iso`/`.udf`, split volumes; create `.zip`, `.7z`, `.rar` (via WinRAR), `.tar.zst`, `.tar.gz`, `.tar`; seamless in-app archive navigation, member open-via-temp, password prompt, `Extract…` & `Compress to…` submenus.
- **Drag & Drop + Marquee Selection**:
  - `fe-win::dnd` OLE drag-out plumbing (`SHDoDragDrop`, `DeferredDrop`, `AttachThreadInput` key-state sync, swapped-button fix, `SysDragImage` cleanup).
  - In-app & external (`ExternalPaths`) drag-and-drop onto folders, tabs (with 1-second spring-loaded auto-switch), breadcrumbs, sidebar items, and panes; outbound drag to Explorer/Desktop via `ExternalDragPayload::Files`; cursor-anchored preview badge with live `Move`/`Copy` indicator and `Esc` cancel.
  - Marquee drag-rectangle selection across all view modes (plain = replace, `Shift` = add, `Ctrl` = toggle/remove, `Esc` = cancel).

---

## 2. Core File Management & Operations TODO (Missing vs. File Explorer / `rustyfiles`)

### Priority 1 — Essential Everyday File Manager Gaps

- [x] **Editable Address Bar (`Ctrl+L` / `Alt+D`)**
  - Clicking empty space in the breadcrumb strip or pressing `Ctrl+L` / `Alt+D` turns breadcrumbs into a text path bar.
  - Supports path autocomplete (`Tab` / `Up` / `Down` / click), environment variable expansion (`%APPDATA%`, `%USERPROFILE%`), `~`, UNC paths, `file://` URLs, archives (including `.cbz`/`.cbr`/`.cb7`/`.cbt`), virtual `shell:` locations, and quick shell commands (`cmd`, `wt`, `powershell`, `explorer`), plus per-breadcrumb context menus (`Open in new tab`, `Open in new window`, `Open to the Right`, `Open Below`, `Copy as path`, `Open in Terminal`, `Pin/Remove Quick Access`, `Properties`) and clickable chevron (`>`) subfolder dropdowns.
- [x] **Column View & Tree View Polish**
  - Column view file operations (`Paste`, `New Folder`, `New File`, `Open in Terminal`, `Properties`), empty-space context menus, and drag-and-drop now target the active column's directory instead of the root parent folder.
  - Reloading panes after file operations, DnD, or watcher events refreshes expanded Tree Details folders and open Column view subdirs in-place without collapsing them or flashing empty, and prunes deleted folders cleanly.
  - Tree Details view adds a hover-only dynamic **Expand all / Collapse all** button on each folder row (expanding up to 4 levels deep, capped at 250 dirs, skipping reparse points), `Shift+click` on chevrons for deep expand/collapse, and multi-selection batching across regular chevron clicks, `Shift+click`, the hover button, and `Left`/`Right` arrow keys.
- [x] **Advanced New Folder (`Ctrl+Shift+N`)**
  - Supports nested folder-tree syntax (`\`/`/` subfolders, `|` or `Shift+Enter` branches, `{a,b}` nested groups, capped at 500 folders) with a Zed-style native `EntityInputHandler` input featuring inline rainbow syntax coloring, auto-closing/wrapping `{}` braces, overtype `}`, pair-delete, and clipped/scrollable text.
  - Pasting copied directories from the Windows clipboard (`Ctrl+V`) snapshots and recreates their folder structure in the spec; live collapsible tree preview supports slow-click inline folder renaming (committing on `Enter`, blur, or clicking empty dialog space) and unified `UndoOp::NewItems` undo/redo.
- [x] **Full Keyboard Navigation Across All View Modes**
  - 2D arrow-key navigation (`Left`/`Right`/`Up`/`Down`) in Small Icons, Icons, Large Icons, and Pictures views (geometric row-neighbor lookup for variable-width Pictures rows).
  - `Home`, `End`, `PageUp`, `PageDown`, `Shift+Arrow`/`Shift+Home`/`Shift+End`/`Shift+PageUp`/`Shift+PageDown` range selection, and `Ctrl+Arrow` + `Space` non-contiguous focus/toggle selection with keyboard focus ring.
  - `Left`/`Right` expand/collapse & parent jump in Tree Details and column traversal in Columns view.
- [x] **Drag-and-Drop & Marquee Polish**
  - **Auto-scroll** when dragging items or marquee-selecting near the top/bottom edge of a scrollable list or grid (pane-bounded, cancelling spring-load hover while scrolling).
  - **Spring-loaded folders** (hovering a drag over a folder row/tile for ~900ms opens it, expands it in Tree Details, or opens the next column in Columns view; guards against auto-opening a dragged folder or its descendants, rejects drops into virtual locations, respects `Shift` transfer modifiers, and shows an always-copy badge for archive drags).
  - **Tab drag-and-drop**: drag tabs to reorder within a pane, move between split panes, or tear off into a new window.
- [x] **Recursive Search (Quick-Open Popup)**
  - Quick-Open style search popup anchored below the title-bar search box (`Ctrl+F`) without altering the active file panel, split into **In This Folder** (instant) and **In Subfolders** (debounced, cancellable async BFS streaming backed by Win32 `FindFirstFileExW` with `FindExInfoBasic` + `FIND_FIRST_EX_LARGE_FETCH` via `fe_win::for_each_dir_entry` — zero SSD writes, zero persistent drive-index RAM, and no per-entry `metadata()` syscalls).
  - Auto-clears the search input, popup, and in-flight scan whenever the active directory changes (`sync_search_dir`).
  - Supports fuzzy, substring, `ext:` / `-ext:`, `*`/`?` glob, and `re:` regex queries with character-level match highlighting, shell icons, `—` relative path display, keyboard navigation (`Up`/`Down`/`Enter`/`Ctrl+Enter`/`Esc`), file-op shortcuts (`Ctrl+C`, `Ctrl+X`, `Ctrl+Shift+C`, `Delete`, `Shift+Delete`, `F2`, `Alt+Enter`), and **Open file location** on every result.
- [x] **Settings Persistence & Session Restore**
  - **Folder view settings** (`%APPDATA%\file-explorer-re\folder_views.json`): persists global defaults and per-folder overrides (view mode, sort field/order, group by/order, show hidden/dotfiles/extensions, `Icons` / `Large Icons` sizes & grid spacings, and `Small Icons` horizontal spacing) with LRU pruning. Checking **Use Global View Settings** preserves bypassed per-folder configs; edits in Global mode apply as a tab-scoped temporary view until the tab/pane/window closes; **Set as Global Default** updates persisted global defaults.
  - **App settings** (`settings.json`): persists panel sizes & visibility (sidebar mode/width, right panel, tab bar, path bar, status bar style), Explorer sidebar section visibility/collapse states, Home mode/user location & Dashboard widget layout, and `Restore Last Session` toggle (on Home sidebar context menu). Remaining future prefs: theme, confirm-delete toggle, plain-drag copy/move policy.
  - **Session restore** (`session.json`): restores last open windows, outer bounds/maximized state, recursive split layouts, and tabs on startup (with `Refresh` / `F5` unified into `refresh_all` clearing caches and reloading all panes).
- [x] **Favorites & Windows Quick Access Sync (Sidebar & Context Menu)**
  - Wired Windows 11 Quick Access (`pintohome`/`unpinfromhome`, DnD reorder & between-item pinning), Favorites (`pintohomefile`/`unpinfromhomefile`), Recent, and Frequent folders (sorted by `PKEY_DATE_ACCESSED` with manual sort disabled and `Date Accessed` / `Location` Details columns).
  - Wired Windows `SHAddToRecentDocs` recording across all file-open paths (`open_path`, `open_path_with_sort`, `open_with_dialog`, and `openwith::invoke`).
- [x] **Single-Instance & CLI Path Arguments**
  - Accepts folder/file paths, `file://` URLs, all supported `VirtualLocation` `shell:` paths and CLSIDs (`Home`, `QuickAccess`, `Favorites`, `Recent`, `Frequent`, `RecycleBinFolder`, `MyComputerFolder`), `--select <path>` / `/select,<path>`, and `--pick <pipe>` on the command line.
  - Opens browsable archives (including `.cbz`/`.cbr`/`.cb7`/`.cbt`) directly inside the browser window and mounts/opens disc images (`.iso`/`.img`) on launch; forwards subsequent launches to the running primary instance via named pipe + mutex (`fe-win::single_instance`) and hands unsupported shell places (`::{CLSID}`, `shell:...`) back to Explorer with loop-guard protection.

### Priority 2 — File Operations & Archive Hardening

- [x] **Clipboard Polish**
  - **Paste clipboard image / text as file** (`Ctrl+V` when clipboard has a screenshot or text saves `Clipboard Image YYYY-MM-DD HHMMSS.png` / `Clipboard Text YYYY-MM-DD HHMMSS.txt`).
  - **Cut item visual dimming**: entries in `self.cut_paths` render at `0.5` opacity across all 7 view modes until pasted, cancelled with `Esc`, or the OS clipboard sequence changes.
- [x] **Recycle Bin Support (`fe-win::recycle`)**
  - Browse `shell:RecycleBinFolder` (showing `Original Location` & `Date Deleted`).
  - Actions: **Restore selected**, **Restore All**, **Empty Recycle Bin**, and **Delete** permanently from Recycle Bin (via context menu and `Delete` key).
  - Surfaced Recycle Bin in the Explorer sidebar section and More menu below Frequent (hidden by default, toggleable from the Explorer section's More menu) and in the Go menu.
  - Sidebar Recycle Bin context menu: `Empty Recycle Bin` at the top with separator, followed by `Open in new tab` / `Open in new window` / `Open to the Right` / `Open Below`.
  - Context menu for items in Recycle Bin: top quick-action row `[Restore | Delete]`, then `Properties` (wrench icon) below; background menu has `Restore All` and `Empty Recycle Bin`.
- [x] **File-Op Resilience & Edge Cases**
  - **"File in use" / Locked-file handling**: wired `Tracker.in_use` to `open_in_use_dialog` (`Try Again` / `Skip`) during Delete and Move.
  - **Low disk space check**: wired `Tracker.no_room` to `open_low_disk_dialog` (`Try Again` / `Continue Anyway` / `Cancel`) during transfers.
  - **Undo/Redo completeness**: 2-phase cyclic-swap-safe batch rename undo/redo, unified `UndoOp::GroupIntoFolder` for `New Folder from Selection`, true shell-verb Recycle Bin restore (`fe_win::recycle::restore_by_keys`) on undo, and `UndoOp::Selection` for restoring previous/next selections.
- [x] **In-Archive Editing, Disc Images & Archive Performance**
  - Wired `fe-archive::edit` into `fe-app`: paste or drag-and-drop disk files into open editable archives (`.zip`, `.7z`, `.tar*`) with same-directory atomic `.part` staging, plus delete, inline rename, and create folders inside editable archives.
  - Dragging items *out* of an open archive extracts directly into disk folders (always copy) for in-app drops and launches `fe_win::dnd::drag_out_deferred` for outbound drags to Explorer/Desktop.
  - Disc images (`.iso`/`.img`) & drive ejection: native Windows mount/detach (`fe_win::mount_disc_image` / `eject_drive` using `Win32::Storage::Vhd` `GetStorageDependencyInformation` + `DetachVirtualDisk` so virtual DVD drives are removed completely from File Explorer, plus Windows Shell `"eject"` verb via `IContextMenu::InvokeCommand` on `fe-shell-sta` for USB/optical drives so Windows shows its native "Safe to Remove Hardware" notification, with `IOCTL_STORAGE_EJECT_MEDIA` fallback) plus `fe_archive::iso` (`hadris-iso` / `hadris-udf`) with 256 KB buffered reads and `Only::may_descend` subtree pruning for selective extraction.
  - Archive browsing & temp I/O hardening (`archive_view.rs`): LRU + entry-budgeted listing cache (`8` archives / `250k` entries) with pre-normalized `/` paths (zero per-entry allocation when browsing subfolders), deterministic `(archive_path, mtime)` temp-extraction reuse to avoid redundant SSD writes on repeat opens, and background `clean_temp_async()` pruning.
	
### Priority 3 — Native Dialog Parity & Custom Properties Window (Next Up)

- [ ] **Custom Properties Window (`Alt+Enter`)**
  - **General tab**: shell icon, editable filename, Type, Opens with (+ Change…), Location, live async recursive **Size / Size on disk** + file/folder counts (with multi-selection totals), Created / Modified / Accessed timestamps, editable attributes (`Read-only`, `Hidden`), and an **Unblock** toggle when a `Zone.Identifier` stream is present.
  - **Details tab**: full `IPropertyStore` metadata table (media, EXIF, document fields) reusing `fe_win::props`.
  - **Shortcut tab** (for `.lnk` files): Target, Start in, Comment, Run mode, and *Open File Location*.
  - **Native escape hatch**: *System Properties…* button (or `Shift+Alt+Enter`) to still open Windows' native Properties sheet for NTFS Security / Digital Signatures / Previous Versions.
- [x] **Remaining File Operation Dialogs & Explorer Fallbacks**
  - **Mid-batch File Operation Error dialog** (`Try Again` / `Skip` / `Skip All` / `Cancel`) for Access Denied, Path Too Long, Read-Only / System file, and Destination Unavailable / disconnected drive via `open_file_op_error_dialog` and `Tracker.on_error` (keeping `FOF_NOERRORUI` enabled instead of surfacing Explorer's native error dialog).
  - **File Too Large for Recycle Bin** confirmation dialog (`open_too_large_for_recycle_dialog` + `Tracker.too_large_for_recycle`, prompting `Delete Permanently` / `Cancel` instead of falling back to Explorer's prompt).
  - **Nested Folder Merge Conflicts**: recursively expands merged folders into per-destination `TransferItem` plans and surfaces file-level conflicts inside merged folders through `open_conflict_dialog` with relative folder context.
  - **Shell `NewItem` & UAC elevation hardening (`new_item_by_shell` / `new_folder_in_shell` / `run_batch_quietly` / `rename`)**: runs a quiet `FOF_NOERRORUI` pass first and retries once with `FOFX_SHOWELEVATIONPROMPT` (without `FOF_NOERRORUI`) only on `needs_rights`, registers the active window via `set_dialog_owner` + `AllowSetForegroundWindow` with a non-focus-stealing progress window so UAC stays in front, clears stale pre-elevation progress-sink failures on elevated `S_OK`, handles `COPYENGINE_E_CANCELLED` (`0x80270001`) / `COPYENGINE_E_REQUIRES_ELEVATION` (`0x80270002`), and guards `0x8027xxxx` against bogus NAP error text.
  - **File-op security hardening**: single-component & reserved-device-name validation (`validate_single_name`), reparse-point/junction guards in `new_folders`, `remove_device_named`, and `expand_folder_merge` (plus broken-symlink conflict detection and `MAX_MERGE_DEPTH = 32`), Recycle Bin capacity guard even without a prompt callback (preventing silent permanent delete on Undo), `wt.exe` launched via `.current_dir` + `-d .` to prevent `;` command-line splitting, and case-insensitive temp-path filtering in `add_to_recent`.
  - **Open With chooser**: intentionally keeps Windows' native `SHOpenWithDialog` on *Choose another app…*.

### Priority 4 — Optional Navigation, UI Completeness & Polish

- [ ] **Type-Ahead Jump-to-Item**
  - Typing characters while the file list has focus jumps selection to the first item starting with that prefix (with ~700 ms reset timeout), matching File Explorer.
- [ ] **Left Sidebar Tree & Special Views**
  - **This PC overview page**: clicking "This PC" opens a drive-card grid (used/free bars, drive types, quick folders) instead of only individual drive roots.
  - **Expandable folder tree** in the sidebar under Quick Access / Drives (`rf-core::navtree` + `rf-win::tree_watch`).
  - **Network / SMB discovery** (`rf-win::network` / `neighbours`) and mapped network drives.
  - Capacity bar on drive rows (**Eject** on removable USB/optical drives & disc images done via `fe_win::eject_drive`).
- [ ] **Wire Remaining UI Placeholders**
  - **`Copy to…` / `Move to…`** in `Edit` menu (currently disabled placeholders in `title_menus.rs`) using a native folder picker or in-app folder chooser.
  - `Customize View…` (**Icons, Large Icons & Small Icons done** — live icon size, grid spacing, and Small Icons horizontal spacing sliders with non-clashing limits, Reset Defaults, and global/per-folder scope): remaining TODO is Details/Tree Details column visibility, widths, and ordering, plus extra metadata columns (`Dimensions`, `Duration`, `Date Taken`, `Attributes`, `Tags`).
  - `More Pane Actions` (`...` button on tab strip in `views.rs` — **Close panel & Close other panels done**, plus tab right-click context menu for Close tab / Close other tabs / Close tab to the right / Close tab to the left): remaining optional items are Duplicate Tab and View/Sort shortcuts.
  - `Help → Shortcuts` (keyboard shortcut cheatsheet dialog; `Help → About` & `Credits` done).
  - `Pin to Start` (or remove if not needed).
- [ ] **Window Chrome & Settings Polish**
  - **Windows 11 Snap Layouts when windowed**: Snap Layouts works when maximized via `WindowControlArea::Max`, but does not appear on non-maximized windows (also present in `rustyfiles` / `rf-gpui`); investigate `rf-gpui`'s `gpui_platform_windows` `WM_NCHITTEST` handling for windowed mode.
  - **Settings toggle for Tab Bar Top Indicator**: `AppSettings.show_tab_indicator` is wired (default `false`); expose it in the future Settings UI.
- [ ] **Status Bar Enhancements**
  - Add a View/Settings toggle to switch between the default Floating (Nautilus-style) pill and Classic bottom status bar.
  - Show item count vs. filtered count and optional quick view-mode buttons / icon-size zoom slider.
- [ ] **Quick Look / Rich Preview (Optional)**
  - Spacebar Quick Look floating preview (images, videos, text/code, PDF, archives) without cluttering the right panel.
  - Optional `ITaskbarList3` Windows taskbar progress indicator during long file/archive operations (`rf-win::taskbar_progress`).

### Priority 5 — Power-User Extras from `rustyfiles` (Optional / Post-Core)

- [ ] **File & Folder Tools**: Duplicate file finder (`duplicates`), Disk space treemap analyzer (`diskusage` / `treemap`), Folder/File diff & compare (`panecompare` / `treecompare` / `filediff`), On-demand file hash (`hash`) & folder size (`foldersize`).
- [ ] **Developer & Cloud Integrations**: Git status indicators (`rf-win::git`), Cloud sync-state badges (`syncroots` / `overlays`), SFTP / FTP remote browsing (`sftp` / `ftp`).
- [ ] **Productivity**: Expanded Command Palette (`Ctrl+Shift+P` / `Ctrl+K`), File tags / color labels (`tags`), Bulk media/document conversion (`convert_*`), Localization (`locales`).
- [ ] **Native Windows Context Menu ("Show more options")**
  - Add a "Show more options" (`Shift+F10` / `Shift+Right-Click`) entry that opens the native Win32 `IContextMenu2`/`IContextMenu3` shell menu (for 3rd-party extensions like Git, 7-Zip, antivirus, Dropbox, TortoiseGit) with `uxtheme` dark menu theming (`rf-win::ctxmenu` + `menu_theme`).

---

## 3. Deferred Until Core Is Solid (Already Specced)

Tracked in [`docs/porting-win11-hooks.md`](porting-win11-hooks.md):
- [x] **Open / Save File Dialog COM Server** (`fe-dialog` cdylib `file_explorer_re_dialog.dll` + `fe-win::dialog_reg` + `--pick <pipe>` mode in `fe-app` + `File → Windows Integration` toggle).
- [x] **Default Windows File Explorer Replacement** (`fe-win::default_fm`, `default_fm_undo`, `Win+E`, HKCU `Folder\shell` / Recycle Bin / This PC verbs, Default Apps registration for browsable archives, `.iso`/`.img` disc images, and the `file:` URL protocol via `Fileshelf.FileUrl`, `Windows Default Apps…` shortcut above `Set as Default File Explorer`, optional `explorer_catch`, and `File → Windows Integration` toggles).
