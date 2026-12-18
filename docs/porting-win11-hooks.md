# Porting Spec: `rustyfiles` → `file-explorer-re` (Phases 3–4: Win11 Hooks)

Target: Windows 11 24H2 / IoT Enterprise LTSC (build `26100`).
Scope: Open/Save dialog COM server (`IFileOpenDialog` / `IFileSaveDialog`) + Default File Explorer replacement (`Win+E`, folder/shell verbs, single-instance forwarding).
Out of scope: Winlogon shell / Taskbar / Start Menu replacement (`rf-shellguard` / `shellhost`).

> **Shared code note (`rf-shellguard` / `shellhost`)**:
> - `rf-win/src/default_fm.rs`, `default_fm_undo.rs`, and `explorer_catch.rs` do **not** depend on `rf-shellguard` or `shellhost`.
> - `rf-win/src/explorer_catch.rs` reuses `crate::look::target::{class_of, explorer_place_now, ExplorerPlace}` (you must port or inline those two small helpers to read a `CabinetWClass` window's folder/selection).
> - `rf-launcher/src/open.rs` is the Store/MSIX uninstall-safety stand-in and contains `taskbar_back` (shell-specific); skip that function for a non-Store build.

---

## 1. Open/Save Dialog COM Server (`rf-dialog` + `dialog_reg.rs`)

### Source files
- `crates/rf-dialog/src/lib.rs` (cdylib COM server)
- `crates/rf-dialog/src/ipc.rs` (named pipe server + message pump)
- `crates/rf-dialog/src/proto.rs` (wire structs, glob/ext helpers, per-app bypass list)
- `crates/rf-win/src/dialog_reg.rs` (HKCU COM registration / heal / drop_dangling)
- `crates/rf-app/src/picker.rs` (`--pick <pipe>` dialog-mode window in `fe-app`)

### Intercepted CLSIDs & COM interfaces
- **Standard Windows CLSIDs** (do **not** regenerate):
  - `FileOpenDialog`: `{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}`
  - `FileSaveDialog`: `{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}`
- **COM wrapper** (`#[implement(...)]`, `Agile = false`):
  - `IFileOpenDialog`, `IFileSaveDialog`, `IFileDialog2`, `IFileDialogCustomize`, `IOleWindow`, `IObjectWithSite`
  - Event sink wrapper: `IFileDialogEvents`, `IFileDialogControlEvents`
  - Class factory: `IClassFactory` exported via `#[unsafe(no_mangle)] pub unsafe extern "system" fn DllGetClassObject(...)`
- **HKCU redirection (no admin)**:
  - Writes `HKCU\Software\Classes\CLSID\{CLSID}\InprocServer32`:
    - `(Default)` = full path to `<dll>`
    - `ThreadingModel` = `"Apartment"`
  - **Recursion bypass**: `real_dialog(clsid)` loads `comdlg32.dll` directly via `LoadLibraryW` + `GetProcAddress("DllGetClassObject")` and calls `CreateInstance` — never `CoCreateInstance`, which would loop back into our HKCU registration.
  - **Safety helpers in `dialog_reg.rs`**:
    - `disable()` removes only keys whose `(Default)` ends with `DLL_NAME` (preserves other apps' servers).
    - `drop_dangling()` removes our registration if the DLL file no longer exists on disk (prevents breaking every app's dialog, issue 82).
    - `heal(dll)` / `point_to(dll)` repoints stale registrations after updates or moves.
  - **Fallback to stock dialog**: Every app call is mirrored onto the wrapped `comdlg32.dll` dialog. If the app adds custom controls (`State::customized`), `Show` fails to reach the app, `Response::windows == true`, or `Response::ok == true` with empty `paths` (issue 2251), the DLL falls back to the real `comdlg32.dll` dialog already configured with the app's exact state.
  - **Real shell items on return**: `item_for()` uses `SHCreateItemFromParsingName` (with `STGM_CREATE` bind context for non-existent Save paths) and `items_for()` calls `SHGetIDListFromObject` → `SHCreateShellItemArrayFromIDLists`, so print drivers ("Microsoft Print to PDF") and Qt 6 apps see `SFGAO_FILESYSTEM` (issue 1107).

### IPC protocol (`rf-dialog/src/proto.rs` & `ipc.rs`)
- **Transport**: Duplex overlapped named pipe created *inside the calling app* (server), client is `fe-app.exe` spawned with `--pick <pipe>`.
  - Pipe name: `\\.\pipe\rustyfiles-pick-<pid>-<counter>-<128-bit-hex>` (unguessable random suffix prevents local spoofing).
  - Pipe flags: `PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE`, `PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS`, 1 instance, 64 KiB in/out buffers.
  - **Client verification**: After `ConnectNamedPipe`, calls `GetNamedPipeClientProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` → `QueryFullProcessImageNameW` and verifies `same_file(&img, &exe)` (canonicalized to resolve junctions like Scoop's `current\`, issue 2173).
  - **EXE lookup**: `<dll_dir>\<app>.exe`, else sidecar file `<dll_dir>\<app>-exe.txt`.
  - **Timeout & message pump**: `CONNECT_TIMEOUT = 15s`. `pump_until()` uses `MsgWaitForMultipleObjectsEx(..., QS_ALLINPUT, MWMO_INPUTAVAILABLE)` + `PeekMessageW`/`DispatchMessageW` so the host app stays responsive during picking and does not deadlock. On timeout or `WM_QUIT`, calls `abandon()` (`CancelIoEx` + `GetOverlappedResult(..., true)`) before returning so the kernel cannot write to a freed stack buffer (issue 1126).
  - **Foreground handoff**: Calls `AllowSetForegroundWindow(ASFW_ANY)` before spawning `<app>.exe`.
- **Framing**: 4-byte little-endian `u32` length prefix (max `16 << 20` bytes) + UTF-8 JSON body.
- **`Request` struct**:
  ```rust
  Mode { Open, Save, Folder }
  Filter { name: String, spec: String } // e.g. "Text files", "*.txt;*.md"
  Request {
      mode: Mode,
      multi: bool,                   // Open only
      title: String,
      ok_label: String,
      folder: Option<String>,
      file_name: String,
      filters: Vec<Filter>,
      filter_index: u32,             // 1-based (COM API convention)
      default_ext: String,           // without dot ("txt")
      overwrite_prompt: bool,
      owner: isize,                  // host app HWND
      app: String,                   // host exe name
      folder_label: String,          // non-empty if Open dialog also accepts folders (JetBrains hack)
      folder_from_app: Option<bool>, // true = SetFolder, false = SetDefaultFolder/memory
  }
  ```
- **`Response` struct**:
  ```rust
  Response {
      ok: bool,
      paths: Vec<String>,
      filter_index: u32,
      windows: bool, // true = user clicked "Use Windows' dialog for this app" (issue 371)
  }
  ```
- **`PickEnd` handling** (`proto.rs`): `None` or `windows: true` or (`ok && paths.is_empty()`) → `PickEnd::Windows` (fallback); `!ok` → `PickEnd::Cancelled`; `ok && OnFileOk == S_FALSE` → `PickEnd::Refused` (re-ask after `SECOND_OFFER_MS = 700 ms`, for Firefox input protection).

### Requirements on `fe-app` (`crates/rf-app/src/picker.rs`)
- Launch entry: check `args.nth(1) == Some("--pick")` and `args.nth(2)` pipe name.
- Validate pipe name strictly (`is_pick_pipe`: must start with `\\.\pipe\<prefix>-`, length `< 200`, only `[A-Za-z0-9-]`) before opening — prevents SMB credential leaks from crafted `--pick \\host\share\x`.
- Open pipe with `OpenOptions::new().read(true).write(true).open(&pipe)`, read `Request`, open picker window, and write `Response` synchronously before closing the window (in `Drop` too, sending `ok: false` so the host app never hangs).
- Single-instance forwarding prefix: `PICK_PREFIX = "\u{1}pick:"`.
- Ownership/modality: pass `req.owner` so the picker stays above the host window; restore foreground via `hand_foreground(req.owner)` before writing `Response`; if writing fails because the host crashed, re-enable `req.owner` (`EnableWindow`) so it isn't stuck disabled.
- Filter/selection rules:
  - `Filter` patterns use `req.filters[filter_index - 1].spec` (`.lnk` always kept).
  - `multi`: allow multi-select in `Open` mode.
  - `Mode::Folder` (`FOS_PICKFOLDERS`): `folders_only = true`.
  - `Mode::Save`: keep app-supplied `file_name` untouched until the user explicitly touches the list (`touched` flag, issue 389); append `default_ext` or `first_ext(spec)` when missing; honor `overwrite_prompt`.
  - Missing starting folder: fall back to `proto::nearest_existing_folder()` (issue 589).

---

## 2. Default File Explorer Replacement

### Source files
- `crates/rf-win/src/default_fm.rs` (enable / heal / take_over_folders / register_app)
- `crates/rf-win/src/default_fm_undo.rs` (zero-bloat undo module using only `windows-registry`)
- `crates/rf-win/src/explorer_catch.rs` (optional WinEvent hook for hardcoded `explorer.exe /select,...`)
- `crates/rf-win/src/single_instance.rs` (mutex + named pipe forwarding)
- `crates/rf-launcher/src/main.rs` (Velopack stub replacement — skip unless using Velopack)
- `crates/rf-launcher/src/open.rs` (MSIX uninstall-safety launcher — skip unless shipping MSIX)

### Registry keys read/written (all `HKCU`, no admin)
Base: `CLASSES = r"Software\Classes"`. Every override sets `DelegateExecute = ""` to beat HKLM's shell verb.

| Key under `HKCU\Software\Classes\` | Value | Purpose |
|---|---|---|
| `Folder\shell\open\command` | `"<exe>" "%1"` + `DelegateExecute=""` | Folder opens |
| `Folder\shell\explore\command` | `"<exe>" "%1"` + `DelegateExecute=""` | Explore verb |
| `CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command` | `"<exe>"` + `DelegateExecute=""` | `Win+E` shortcut (standard Windows CLSID) |
| `CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\shell\open\command` | `"<exe>" "shell:RecycleBinFolder"` + `DelegateExecute=""` | Desktop Recycle Bin icon (issue 2577) |
| `CLSID\{20D04FE0-3AEA-1069-A2D8-08002B30309D}\shell\open\command` | `"<exe>" "shell:MyComputerFolder"` + `DelegateExecute=""` | Desktop This PC icon (issue 2577) |
| `Directory\shell` + `Directory\shell\open\command` | Only if user chooses `take_over_folders()` to override another file manager's `Directory\shell` | Optional override (beats `Folder\shell`) |
| `<ProgID>` + `.zip`..`.zst\OpenWithProgids` + `HKCU\Software\<app>\Capabilities` + `HKCU\Software\RegisteredApplications` | Plain command (no `DelegateExecute`!) | Optional Default Apps archive registration |

### Backup & one-click restore (`default_fm_undo.rs`)
- `take_over_folders()` saves prior `Directory\shell` default and `Directory\shell\open\command` into `HKCU\Software\<app>\FolderHandlerBackup` (`ShellDefault`, `OpenCommand`, `Saved = "1"`), only on first take-over so repeated calls don't overwrite the backup with our own values.
- `disable()` removes `Folder\shell\open`, `Folder\shell\explore`, `WIN_E_CLSID`, our `SHELL_CLASS_VERBS` (only if `ours()` matches), calls `give_back_folders()` to restore from `FolderHandlerBackup`, removes old archive verbs, and removes `ProgID` / `RegisteredApplications` entries.
- **Forwarding non-folder shell places back to Explorer**: `should_forward_to_explorer(arg)` checks `::`, `shell:`, or `!Path::is_dir()`. Call `open_place_in_explorer(arg)` using `ShellExecuteExW` with `lpVerb = "opennewwindow"` (not `explorer.exe ::{CLSID}`, which loops back through `Folder\shell\open`, issue 2273). Loop guard records recent forwards in `%TEMP%\<app>-forward.txt` (5s window).
- **Hardcoded `explorer.exe` interception (optional, off by default)**: `explorer_catch.rs` installs `SetWinEventHook(EVENT_OBJECT_SHOW, ..., WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS)` on a dedicated STA thread, hides new top-level `CabinetWClass` windows immediately (`SW_HIDE`), waits `SETTLE = 600 ms`, reads folder/selection via shell windows list, closes them (`WM_CLOSE`), and opens the place in our app (restoring `SW_SHOW` if it's not a file-system folder or if `GIVE_UP = 4s` expires). `quiet_for(d)` suppresses capture when our app intentionally opens Explorer.

### Single-instance forwarding (`rf-win/src/single_instance.rs`)
- **Mutex**: `Local\<app>-<USER><config_hash><session_suffix>` (`CreateMutexW`; `ERROR_ALREADY_EXISTS` means another instance is primary).
- **Pipe**: `\\.\pipe\<app>-<USER><config_hash><session_suffix>` (inbound, `PIPE_REJECT_REMOTE_CLIENTS`).
- Secondary launch retries `send(&pipe_name, message)` up to 40 times while primary finishes creating the pipe, then exits.
- Elevated primary detection: `runs_elevated_elsewhere()` checks `OpenMutexW` for `ERROR_ACCESS_DENIED`, and `elevated_copy_runs()` scans the process list via `CreateToolhelp32Snapshot`.
- `rf-launcher/src/main.rs` is only a thin Velopack stub calling `Update.exe start -- <args>` with `CREATE_NO_WINDOW` and `AllowSetForegroundWindow(child.id())`. Skip if not using Velopack.

---

## 3. Rebranding Checklist (Coexistence with `rustyfiles`)

### Standard Windows CLSIDs — KEEP verbatim
- `{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}` (`CLSID_FileOpenDialog`)
- `{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}` (`CLSID_FileSaveDialog`)
- `{52205fd8-5dfb-447d-801a-d0b52f2e83e1}` (`Win+E` shortcut class)
- `{645FF040-5081-101B-9F08-00AA002F954E}` (Recycle Bin)
- `{20D04FE0-3AEA-1069-A2D8-08002B30309D}` (This PC)
- `{9EA5491C-89C8-4BEF-93D3-7F665FB82A33}` (private `PickerHost.exe` interface, reference only)

### Must rename / isolate for `file-explorer-re`
| Category | `rustyfiles` identifier | `file-explorer-re` replacement |
|---|---|---|
| Dialog DLL filename | `rustyfiles_dialog.dll` | `file_explorer_re_dialog.dll` (and update `DLL_NAME` + `ours()`) |
| Main EXE filename | `rustyfiles.exe` | `file-explorer-re.exe` |
| Sidecar EXE pointer | `rustyfiles-exe.txt` | `file-explorer-re-exe.txt` |
| Picker named pipe | `\\.\pipe\rustyfiles-pick-<pid>-<n>-<hex>` | `\\.\pipe\file-explorer-re-pick-<pid>-<n>-<hex>` (update both `ipc.rs` and `picker.rs::is_pick_pipe`) |
| Single-instance mutex | `Local\rustyfiles-<user><suffix>` | `Local\file-explorer-re-<user><suffix>` |
| Single-instance pipe | `\\.\pipe\rustyfiles-<user><suffix>` | `\\.\pipe\file-explorer-re-<user><suffix>` |
| Presence mutex | `Local\rustyfiles-here` (suffix `-here`) | `Local\file-explorer-re-here` |
| Env vars | `RUSTYFILES_CONFIG_DIR`, `RUSTYFILES_INSTANCE`, `RUSTYFILES_WINDOWS_DIALOG`, `RF_DIALOG_TRACE`, `RUSTYFILES_COMMIT` | `FE_CONFIG_DIR`, `FE_INSTANCE`, `FE_WINDOWS_DIALOG`, `FE_DIALOG_TRACE`, `FE_COMMIT` |
| AppData config/log dir | `%LOCALAPPDATA%\rustyfiles\` (`dialog.log`, `dialog-windows-apps.txt`) | `%LOCALAPPDATA%\file-explorer-re\` |
| Registry app & ProgID | `APP_NAME = "rustyfiles"`, `PROGID = "rustyfiles.Archive"`, `HKCU\Software\rustyfiles\{Capabilities,FolderHandlerBackup}` | `APP_NAME = "file-explorer-re"`, `PROGID = "file-explorer-re.Archive"`, `HKCU\Software\file-explorer-re\{Capabilities,FolderHandlerBackup}` |
| `ours()` substring checks | `.contains("rustyfiles")` in `default_fm.rs`, `default_fm_undo.rs` | `.contains("file-explorer-re")` |
| Forward loop guard file | `%TEMP%\rustyfiles-forward.txt` | `%TEMP%\file-explorer-re-forward.txt` |
| Store package prefix (if ever packaged) | `GelenMedya.rustyfiles_` | Your own Package Identity prefix |
| New COM CLSIDs | None needed for `IFileOpenDialog`/`IFileSaveDialog` redirection (must intercept standard Windows CLSIDs) | Generate fresh UUIDs only if you later register your own custom COM servers |

> **Warning**: Never register both `rustyfiles` and `file-explorer-re` as the HKCU handler for `Folder\shell\open` or `CLSID_FileOpenDialog` / `CLSID_FileSaveDialog` simultaneously — last writer wins on those shared Windows keys. Keep `dialog_reg.rs` and `default_fm_undo.rs` checking `ours()` so disabling one never deletes the other.

---

## 4. Windows 11 24H2 (Build 26100) Safety & Testing Notes

### Known caveats & blocklists from `rf-dialog/src/lib.rs`
- **Elevated apps (UAC) & 32-bit apps**: HKCU per-user COM registrations are **not** read by administrator-elevated processes and are **not** written under `WOW6432Node` — both automatically keep Windows' native dialog (`dialog_reg.rs` header).
- **Hardcoded `UNTOUCHED` list** (pass straight through to real `comdlg32.dll` dialog, unwrapped):
  - `PickerHost.exe` — packaged-app `FileOpenPicker`/`FileSavePicker` (e.g. Snipping Tool); uses private interface `{9EA5491C-89C8-4BEF-93D3-7F665FB82A33}` that cannot be forwarded.
  - `SLDWORKS.exe` — SolidWorks "Save as PDF" breaks with the wrapper in between (issue 163).
  - `WindowsTerminal.exe` — crashes on **Win11 24H2 `26100.9711`** with stowed XAML exception `0xC000027B` in `Windows.UI.Xaml.dll` when its UI thread pumps inside `Show` (issue 1162).
  - `dia.exe` — Dia (Store) shows no dialog on upload when wrapped (issue 2979).
  - `reaper.exe` — REAPER closes silently on `Ctrl+S` on **Win11 24H2 `26100.9711`** (2026-12-16 report).
- **Hostile third-party hooks (`HOOKED_BY`)**: if `SecurityEv_x64.dll` or `SecurityEv.dll` (Sangfor DLP) is loaded in-process, return `comdlg32.dll`'s factory directly from `DllGetClassObject` (Word startup crash, issue 625).
- **Windows shell processes (`SHELL`)**: never wrap inside these 12 processes (crashed `explorer.exe`/`sihost.exe` and took down Start menu/taskbar, issue 977):
  `explorer.exe`, `sihost.exe`, `ShellExperienceHost.exe`, `StartMenuExperienceHost.exe`, `ShellHost.exe`, `SearchHost.exe`, `SearchApp.exe`, `TextInputHost.exe`, `ApplicationFrameHost.exe`, `RuntimeBroker.exe`, `LockApp.exe`, `taskhostw.exe`.
- **Single-instance elevation mismatch**: if `file-explorer-re.exe` runs elevated and the user opens a folder non-elevated, `OpenMutexW` fails with `ERROR_ACCESS_DENIED` and the pipe refuses connection; handle via `runs_elevated_elsewhere()` so you don't spawn orphaned background instances (issue 1732).

### Safe testing before enabling system-wide
1. **Scratch registry key tests**: both `dialog_reg.rs` and `default_fm.rs` take `classes_root: &str` — unit-test `enable`, `heal`, `drop_dangling`, `take_over_folders`, and `disable` under `HKCU\Software\<app>-test-<pid>\Classes` first.
2. **Trace logging & per-app bypass**: port `FE_DIALOG_TRACE=1` (logs every COM call to `dialog.log`), `FE_WINDOWS_DIALOG=1` (per-process env bypass to stock dialog), and `dialog-windows-apps.txt` (per-exe allow-list of stock dialogs).
3. **Single-app verification**: verify `GetResult` / `GetResults` (`SFGAO_FILESYSTEM` check) on a standard Win32 app (e.g. Notepad), a browser (`Ctrl+O` / `Ctrl+S`), a Qt 6 app, and "Microsoft Print to PDF". Keep a quick command ready to run `dialog_reg::disable(CLASSES)` and `default_fm_undo::disable(CLASSES)` if any app misbehaves.
4. **Dangling DLL recovery**: call `dialog_reg::drop_dangling(CLASSES)` and `default_fm::heal(current_exe, CLASSES)` at app startup so a moved/deleted build never breaks folder opens or dialogs.
