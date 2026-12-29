//! Open / Save / Folder picker dialog mode (`--pick <pipe>`).
//!
//! When `fileshelf_dialog.dll` intercepts `IFileOpenDialog` / `IFileSaveDialog` inside
//! another app, it creates an overlapped named pipe and launches `fileshelf.exe --pick <pipe>`
//! (or forwards `\u{1}pick:<pipe>` to the running primary instance). We read the `Request`, open
//! an `ExplorerShell` window in picker mode with a bottom bar, and write the `Response` back
//! synchronously before closing.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc::SyncSender};

use fe_core::{FileEntry, VirtualLocation};
use fileshelf_dialog::proto::{
    CustomControl, CustomControlKind, Filter, HostMsg, Mode, PickerMsg, Request, Response,
    first_ext, matches, read_msg, write_msg,
};
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::base::StyledExt as _;
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, Sizable as _, WindowExt,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::DialogFooter,
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::*;

use crate::shell::ExplorerShell;

/// Single-instance IPC prefix for forwarding a `--pick <pipe>` launch.
pub const PICK_PREFIX: &str = "\u{1}pick:";

/// Maximum number of open explorer folders brought into the picker as extra tabs.
const MORE_TABS: usize = 8;

enum ReplyChannel {
    Pipe(Arc<Mutex<Option<File>>>),
    InProcess(SyncSender<fe_win::dialog_catch::DialogReply>),
}

pub struct PickSession {
    pub req: Request,
    /// Taken once when answering; `Drop` sends cancel if still `Some`.
    reply: RefCell<Option<ReplyChannel>>,
    pub name_input: Entity<InputState>,
    /// 1-based active filter index, matching COM's `SetFileTypeIndex`.
    pub filter_ix: Cell<u32>,
    /// Live snapshot of the app's `IFileDialogCustomize` controls.
    pub controls: RefCell<Vec<CustomControl>>,
    /// Last selection copied into `name_input`.
    last_selection: RefCell<Vec<PathBuf>>,
    /// True once the user explicitly interacted with the list or edited the name box.
    /// Until then, Save dialogs preserve the app-supplied `file_name`.
    pub touched: Cell<bool>,
    /// True once a close/reply sequence has started so `on_window_should_close` lets it close.
    closing: Cell<bool>,
    _sub: RefCell<Option<Subscription>>,
}

impl PickSession {
    pub fn patterns(&self) -> String {
        self.req
            .filters
            .get(self.filter_ix.get().saturating_sub(1) as usize)
            .map(|f| f.spec.clone())
            .unwrap_or_default()
    }

    pub fn active_filter_label(&self) -> String {
        self.req
            .filters
            .get(self.filter_ix.get().saturating_sub(1) as usize)
            .map(|f| {
                if f.name.trim().is_empty() {
                    f.spec.clone()
                } else {
                    f.name.clone()
                }
            })
            .unwrap_or_else(|| "All files (*.*)".to_string())
    }

    pub fn folders_only(&self) -> bool {
        self.req.mode == Mode::Folder
    }

    pub fn allows_entry(&self, entry: &FileEntry) -> bool {
        if entry.is_dir() {
            return true;
        }
        if self.folders_only() {
            return false;
        }
        if entry
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            return true;
        }
        let spec = self.patterns();
        spec.trim().is_empty() || matches(&spec, entry.name())
    }

    pub fn is_closing(&self) -> bool {
        self.closing.get()
    }

    fn pipe_arc(&self) -> Option<Arc<Mutex<Option<File>>>> {
        match self.reply.borrow().as_ref() {
            Some(ReplyChannel::Pipe(arc)) => Some(arc.clone()),
            _ => None,
        }
    }

    /// Fallback reply writer used by `Drop` if the window was torn down without `close_with_response`.
    pub fn answer(&self, resp: Response) {
        match self.reply.borrow_mut().take() {
            Some(ReplyChannel::Pipe(arc)) => {
                if self.req.owner != 0 {
                    let _ = fe_win::window::hand_foreground(self.req.owner);
                }
                if let Ok(mut guard) = arc.lock()
                    && let Some(mut f) = guard.take()
                    && let Err(e) = write_msg(&mut f, &PickerMsg::Done(resp))
                {
                    log::warn!("picker answer write failed: {e}");
                    if self.req.owner != 0 {
                        fe_win::window::enable(self.req.owner);
                    }
                }
            }
            Some(ReplyChannel::InProcess(tx)) => {
                let reply = if resp.windows {
                    fe_win::dialog_catch::DialogReply::Windows
                } else if resp.ok {
                    if let Some(first) = resp.paths.into_iter().next() {
                        fe_win::dialog_catch::DialogReply::File(PathBuf::from(first))
                    } else {
                        fe_win::dialog_catch::DialogReply::Cancel
                    }
                } else {
                    fe_win::dialog_catch::DialogReply::Cancel
                };
                let _ = tx.send(reply);
            }
            None => {}
        }
    }
}

impl Drop for PickSession {
    fn drop(&mut self) {
        self.answer(Response {
            ok: false,
            paths: Vec::new(),
            filter_index: self.filter_ix.get(),
            windows: false,
        });
    }
}

/// Strictly validates that `pipe` is a dialog pipe created by `fileshelf_dialog.dll`.
/// Rejects arbitrary paths or UNC shares (prevents SMB credential leaks via crafted `--pick`).
pub fn is_pick_pipe(pipe: &str) -> bool {
    const PREFIX: &str = r"\\.\pipe\fileshelf-pick-";
    pipe.len() > PREFIX.len()
        && pipe.len() < 200
        && pipe[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
        && pipe[PREFIX.len()..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Extracts the Win32 `HWND` (as `isize`) from a GPUI `Window`.
pub fn hwnd_of(window: &Window) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok().map(|h| h.as_raw()) {
        Some(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

/// Mirrors `AppSettings::dialog_windows_apps` to `%LOCALAPPDATA%\fileshelf\dialog-windows-apps.txt`
/// so the COM DLL can read it without parsing `settings.json`.
pub fn mirror_windows_apps(apps: Vec<String>) {
    std::thread::spawn(move || {
        let Some(path) = fileshelf_dialog::proto::windows_apps_path() else {
            return;
        };
        if apps.is_empty() && !path.exists() {
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(
            &path,
            fileshelf_dialog::proto::windows_apps_text(&apps),
        ) {
            log::warn!("failed to write dialog-windows-apps.txt: {e}");
        }
    });
}

fn app_key(req: &Request) -> String {
    req.app.trim().to_lowercase()
}

fn takes_folders(req: &Request) -> bool {
    req.mode == Mode::Open && !req.folder_label.trim().is_empty()
}

fn mode_title(mode: Mode) -> &'static str {
    match mode {
        Mode::Open => "Open",
        Mode::Save => "Save as",
        Mode::Folder => "Select folder",
    }
}

fn ok_label(req: &Request, folder_selected: bool) -> SharedString {
    if folder_selected && takes_folders(req) {
        return req.folder_label.replace('&', "").into();
    }
    if !req.ok_label.trim().is_empty() {
        return req.ok_label.replace('&', "").into();
    }
    match req.mode {
        Mode::Open => "Open",
        Mode::Save => "Save",
        Mode::Folder => "Select folder",
    }
    .into()
}

fn start_folders(pinned: Option<String>, last: Option<String>, req: &Request) -> Vec<String> {
    let mut out: Vec<String> = pinned.into_iter().collect();
    if req.folder_from_app == Some(false) {
        out.extend(last);
    }
    out.extend(req.folder.clone());
    out
}

fn finished_folder(mode: Mode, paths: &[PathBuf]) -> Option<PathBuf> {
    let first = paths.first()?;
    if mode == Mode::Folder || first.is_dir() {
        Some(first.clone())
    } else {
        first.parent().map(Path::to_path_buf)
    }
}

fn picker_size(display: Option<DisplayId>, cx: &App) -> Size<Pixels> {
    let on = display
        .and_then(|id| cx.displays().into_iter().find(|d| d.id() == id))
        .or_else(|| cx.primary_display());
    let screen = on
        .map(|d| d.bounds().size)
        .unwrap_or(size(px(1920.0), px(1080.0)));
    let kept = crate::settings::app_settings(cx).picker_size;
    match kept {
        Some([w, h]) => size(
            px(f32::from(w)).min(screen.width * 0.95).max(px(640.0)),
            px(f32::from(h)).min(screen.height * 0.95).max(px(400.0)),
        ),
        None => size(
            px(1080.0).min(screen.width * 0.72),
            px(680.0).min(screen.height * 0.72),
        ),
    }
}

fn owner_display(owner: isize, cx: &App) -> Option<DisplayId> {
    let hmon = fe_win::window::monitor_of_window(owner)?;
    let id = DisplayId::new(hmon as u64);
    cx.displays().into_iter().any(|d| d.id() == id).then_some(id)
}

/// Entry point for `--pick <pipe>` (both direct launch and forwarded via single-instance pipe).
pub fn begin(pipe: String, dry_run: bool, cx: &mut App) {
    if !is_pick_pipe(&pipe) {
        log::warn!("picker request rejected (invalid pipe name): {pipe:?}");
        return;
    }
    let task = cx.background_spawn(async move {
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe)?;
        let req: Request = read_msg(&mut f)?;
        Ok::<_, std::io::Error>((f, req))
    });
    cx.spawn(async move |cx| match task.await {
        Ok((f, req)) => {
            let pipe = Arc::new(Mutex::new(Some(f)));
            let _ = cx.update(|cx| open_picker_window(ReplyChannel::Pipe(pipe), req, true, dry_run, cx));
        }
        Err(e) => log::warn!("picker pipe read failed: {e}"),
    })
    .detach();
}

/// Entry point for an out-of-process `#32770` Open dialog caught by `fe_win::dialog_catch`.
pub fn begin_caught(
    caught: fe_win::dialog_catch::CaughtDialog,
    reply_tx: SyncSender<fe_win::dialog_catch::DialogReply>,
    dry_run: bool,
    cx: &mut App,
) {
    let app_key = caught.app.trim().to_lowercase();
    if !app_key.is_empty()
        && crate::settings::app_settings(cx)
            .dialog_windows_apps
            .iter()
            .any(|a| a.trim().eq_ignore_ascii_case(&app_key))
    {
        let _ = reply_tx.send(fe_win::dialog_catch::DialogReply::Windows);
        return;
    }
    let req = Request {
        mode: Mode::Open,
        multi: false,
        title: caught.title,
        ok_label: String::new(),
        folder: Some(caught.folder.to_string_lossy().into_owned()),
        folder_from_app: Some(true),
        file_name: String::new(),
        default_ext: String::new(),
        filters: caught
            .filters
            .into_iter()
            .map(|(name, spec)| Filter { name, spec })
            .collect(),
        filter_index: 1,
        owner: caught.owner_hwnd,
        app: caught.app,
        folder_label: String::new(),
        overwrite_prompt: false,
        controls: Vec::new(),
    };
    open_picker_window(ReplyChannel::InProcess(reply_tx), req, false, dry_run, cx);
}

fn open_picker_window(
    reply: ReplyChannel,
    req: Request,
    attach_owner: bool,
    dry_run: bool,
    cx: &mut App,
) {
    let app_settings = crate::settings::app_settings(cx);
    let key = app_key(&req);
    let pinned = app_settings.dialog_folders.get(&key).cloned();
    let last = app_settings.dialog_last_folders.get(&key).cloned();
    let start_dir = start_folders(pinned, last, &req)
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_dir())
        .unwrap_or_else(fe_win::default_start_dir);

    let title = {
        let base = if req.title.trim().is_empty() {
            mode_title(req.mode).to_string()
        } else {
            req.title.clone()
        };
        let app_clean = req
            .app
            .trim()
            .trim_end_matches(".exe")
            .trim_end_matches(".EXE");
        if app_clean.is_empty() {
            base
        } else {
            format!("{base} — {app_clean}")
        }
    };

    let owner = req.owner;
    let display = owner_display(owner, cx);
    let want = picker_size(display, cx);
    let area = display
        .and_then(|id| cx.displays().into_iter().find(|d| d.id() == id))
        .or_else(|| cx.primary_display())
        .map(|d| d.visible_bounds())
        .unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0))));
    let sz = size(
        want.width.min(area.size.width),
        want.height.min(area.size.height),
    );
    let bounds = Bounds::centered_at(area.center(), sz);

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        window_min_size: Some(size(px(640.0), px(420.0))),
        ..gpui_kit::component::TitleBar::window_options()
    };

    let extra_tabs: Vec<PathBuf> = crate::windows::open_folders(cx)
        .into_iter()
        .filter(|p| !p.as_os_str().eq_ignore_ascii_case(start_dir.as_os_str()))
        .take(MORE_TABS)
        .collect();

    let reply_cell = RefCell::new(Some(reply));
    gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(&title);
        let hwnd = hwnd_of(window);
        if hwnd != 0 {
            fe_win::window::apply_app_icon(hwnd);
            if attach_owner && owner != 0 {
                fe_win::window::set_owner(hwnd, owner);
                if fe_win::window::owner_chain_topmost(owner) {
                    let _ = fe_win::window::set_topmost(hwnd, true);
                }
            }
            // Run foreground/z-order Win32 calls off the UI thread so they never re-enter
            // GPUI's WndProc (WM_NCHITTEST / WM_ACTIVATE) while `open_window` borrows `App`.
            std::thread::spawn(move || {
                fe_win::window::bring_to_front(hwnd);
                if attach_owner && owner != 0 {
                    fe_win::window::raise_above_owner(hwnd);
                }
            });
        }

        let reply = reply_cell.borrow_mut().take();
        cx.new(|cx| {
            let placeholder = if req.mode == Mode::Folder {
                "Folder name"
            } else {
                "File name"
            };
            let initial_name = req.file_name.clone();
            let name_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(initial_name)
            });
            let initial_controls = req.controls.clone();
            let session = Rc::new(PickSession {
                filter_ix: Cell::new(req.filter_index.max(1)),
                controls: RefCell::new(initial_controls),
                req,
                reply: RefCell::new(reply),
                name_input: name_input.clone(),
                last_selection: RefCell::new(Vec::new()),
                touched: Cell::new(false),
                closing: Cell::new(false),
                _sub: RefCell::new(None),
            });
            let sub = cx.subscribe_in(
                &name_input,
                window,
                |shell: &mut ExplorerShell, _input, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => accept(shell, window, cx),
                    InputEvent::Change => {
                        if let Some(s) = shell.picker.as_ref() {
                            s.touched.set(true);
                        }
                    }
                    _ => {}
                },
            );
            *session._sub.borrow_mut() = Some(sub);

            let shell =
                ExplorerShell::new_picker(start_dir, extra_tabs, session.clone(), dry_run, window, cx);

            // In Save mode, focus the filename input and select the stem for quick typing.
            if session.req.mode == Mode::Save {
                let stem_len = Path::new(&session.req.file_name)
                    .file_stem()
                    .map(|s| s.to_string_lossy().len())
                    .unwrap_or(session.req.file_name.len());
                session.name_input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    if stem_len > 0 {
                        input.set_selected_range(0..stem_len, cx);
                    }
                });
            } else {
                shell.focus_handle.focus(window, cx);
            }
            shell
        })
    })
    .detach_and_log_err(cx);
}

/// Syncs the active pane's selection into the picker's filename input.
pub fn sync_selection(
    shell: &ExplorerShell,
    window: &mut Window,
    cx: &mut Context<ExplorerShell>,
) {
    let Some(s) = shell.picker.as_ref() else {
        return;
    };
    let sel = shell.selected_paths_in_active_pane();
    if *s.last_selection.borrow() == sel {
        return;
    }
    *s.last_selection.borrow_mut() = sel.clone();

    if s.req.mode == Mode::Save && !s.touched.get() {
        return;
    }

    let text = match s.req.mode {
        Mode::Folder => {
            let dirs: Vec<String> = sel
                .iter()
                .filter(|p| p.is_dir())
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            if dirs.is_empty() {
                String::new()
            } else if !s.req.multi || dirs.len() == 1 {
                dirs[0].clone()
            } else {
                dirs.into_iter()
                    .map(|d| format!("\"{d}\""))
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        }
        Mode::Open | Mode::Save => {
            let files: Vec<String> = sel
                .iter()
                .filter(|p| !p.is_dir())
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            if files.is_empty() {
                if s.req.mode == Mode::Save {
                    return;
                }
                String::new()
            } else if !s.req.multi || s.req.mode == Mode::Save || files.len() == 1 {
                files[0].clone()
            } else {
                files
                    .into_iter()
                    .map(|f| format!("\"{f}\""))
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        }
    };

    s.name_input.update(cx, |input, cx| {
        if input.value().as_ref() != text.as_str() {
            input.set_value(text, window, cx);
        }
    });
}

/// Called when the user double-clicks or presses Enter on a file in picker mode.
pub fn pick_file(
    shell: &mut ExplorerShell,
    path: PathBuf,
    window: &mut Window,
    cx: &mut Context<ExplorerShell>,
) {
    let Some(s) = shell.picker.clone() else {
        return;
    };
    if s.req.mode == Mode::Folder {
        return;
    }
    if s.req.mode == Mode::Save {
        if let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) {
            s.touched.set(true);
            s.name_input
                .update(cx, |input, cx| input.set_value(name, window, cx));
        }
        accept(shell, window, cx);
        return;
    }
    finish(shell, vec![path], window, cx);
}

/// Parses quoted multi-file input (`"a.txt" "b.txt"`) or a single file name.
fn parse_typed_names(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('"') && trimmed.contains("\" \"") {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut in_quotes = false;
        for ch in trimmed.chars() {
            if ch == '"' {
                in_quotes = !in_quotes;
                if !in_quotes && !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                    cur.clear();
                }
            } else if in_quotes {
                cur.push(ch);
            }
        }
        if !cur.trim().is_empty() {
            out.push(cur.trim().to_string());
        }
        return out;
    }
    vec![trimmed.trim_matches('"').to_string()]
}

fn resolve_path(dir: &Path, name: &str) -> PathBuf {
    let p = Path::new(name);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        dir.join(p)
    }
}

/// Validates and confirms the current picker choice (Enter, OK button, or double-click).
pub fn accept(
    shell: &mut ExplorerShell,
    window: &mut Window,
    cx: &mut Context<ExplorerShell>,
) {
    let Some(s) = shell.picker.clone() else {
        return;
    };
    let pane_id = shell.workspace.active_pane_id();
    let current_dir = shell.workspace.active_pane().active_tab().path().to_path_buf();
    let current_fs_dir = if VirtualLocation::from_path(&current_dir).is_none() && current_dir.is_dir() {
        Some(current_dir.clone())
    } else {
        None
    };

    let selected = shell.selected_paths_in_active_pane();
    let typed = s.name_input.read(cx).value().trim().to_string();

    match s.req.mode {
        Mode::Folder => {
            let selected_dirs: Vec<PathBuf> = selected.into_iter().filter(|p| p.is_dir()).collect();
            if s.req.multi && selected_dirs.len() > 1 {
                finish(shell, selected_dirs, window, cx);
                return;
            }
            if !typed.is_empty() {
                if let Some(base) = current_fs_dir.as_deref() {
                    let names = parse_typed_names(&typed);
                    let mut dirs: Vec<PathBuf> = names
                        .into_iter()
                        .map(|n| resolve_path(base, &n))
                        .filter(|p| p.is_dir())
                        .collect();
                    if !dirs.is_empty() {
                        if !s.req.multi {
                            dirs.truncate(1);
                        }
                        finish(shell, dirs, window, cx);
                        return;
                    }
                }
            }
            if let Some(dir) = selected_dirs.into_iter().next() {
                finish(shell, vec![dir], window, cx);
                return;
            }
            if let Some(dir) = current_fs_dir {
                finish(shell, vec![dir], window, cx);
            }
        }
        Mode::Open => {
            // JetBrains-style Open dialog that also accepts a folder.
            if takes_folders(&s.req) {
                if selected.len() == 1 && selected[0].is_dir() {
                    finish(shell, vec![selected[0].clone()], window, cx);
                    return;
                }
                if selected.is_empty() && typed.is_empty() {
                    if let Some(dir) = current_fs_dir {
                        finish(shell, vec![dir], window, cx);
                        return;
                    }
                }
            }

            // If user typed a directory path, navigate into it.
            if !typed.is_empty() {
                let cand = current_fs_dir
                    .as_deref()
                    .map(|b| resolve_path(b, &typed))
                    .unwrap_or_else(|| PathBuf::from(&typed));
                if cand.is_dir() {
                    s.name_input
                        .update(cx, |input, cx| input.set_value(String::new(), window, cx));
                    shell.navigate_pane(pane_id, cand, window, cx);
                    return;
                }
            }

            // If a single folder is selected and nothing typed, navigate into it.
            if typed.is_empty() && selected.len() == 1 && selected[0].is_dir() {
                shell.navigate_pane(pane_id, selected[0].clone(), window, cx);
                return;
            }

            // Multi-select files from the list.
            let selected_files: Vec<PathBuf> = selected.into_iter().filter(|p| !p.is_dir()).collect();
            if s.req.multi && selected_files.len() > 1 {
                finish(shell, selected_files, window, cx);
                return;
            }

            // Resolve typed name(s) or single selected file.
            let names = parse_typed_names(&typed);
            let mut paths = Vec::new();
            if !names.is_empty() {
                for n in names {
                    let p = current_fs_dir
                        .as_deref()
                        .map(|b| resolve_path(b, &n))
                        .unwrap_or_else(|| PathBuf::from(&n));
                    if p.exists() && !p.is_dir() {
                        paths.push(p);
                    }
                }
            } else if let Some(first) = selected_files.into_iter().next() {
                paths.push(first);
            }
            if !paths.is_empty() {
                if !s.req.multi {
                    paths.truncate(1);
                }
                finish(shell, paths, window, cx);
            }
        }
        Mode::Save => {
            if typed.is_empty() {
                return;
            }
            let Some(base) = current_fs_dir else {
                return;
            };
            let mut target = resolve_path(&base, &typed);
            if target.is_dir() {
                s.name_input
                    .update(cx, |input, cx| input.set_value(String::new(), window, cx));
                shell.navigate_pane(pane_id, target, window, cx);
                return;
            }
            // Append default_ext or active filter's first concrete extension when omitted.
            if target.extension().is_none() {
                let ext = if !s.req.default_ext.trim().is_empty() {
                    Some(s.req.default_ext.trim().trim_start_matches('.').to_string())
                } else {
                    first_ext(&s.patterns())
                };
                if let Some(ext) = ext.filter(|e| !e.is_empty()) {
                    let mut os = target.into_os_string();
                    os.push(".");
                    os.push(ext);
                    target = PathBuf::from(os);
                }
            }

            if s.req.overwrite_prompt && target.exists() {
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| target.display().to_string());
                let shell_weak = cx.weak_entity();
                let target_confirm = target.clone();
                window.open_dialog(cx, move |dialog, _, _| {
                    let sw = shell_weak.clone();
                    let path = target_confirm.clone();
                    dialog
                        .title("Confirm save as")
                        .w(px(420.0))
                        .child(
                            div()
                                .text_sm()
                                .child(format!("{name} already exists. Do you want to replace it?")),
                        )
                        .footer(
                            DialogFooter::new()
                                .child(
                                    Button::new("fe-ow-replace")
                                        .primary()
                                        .label("Replace")
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            window.refresh();
                                            let p = path.clone();
                                            let _ = sw.update(cx, |shell, cx| {
                                                finish(shell, vec![p], window, cx);
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("fe-ow-cancel")
                                        .outline()
                                        .label("Cancel")
                                        .on_click(|_, window, cx| {
                                            window.close_dialog(cx);
                                            window.refresh();
                                        }),
                                ),
                        )
                });
                return;
            }

            finish(shell, vec![target], window, cx);
        }
    }
}

/// Hands foreground back to the calling app's owner window **before** destroying the picker
/// window, so `DestroyWindow` runs on an already-inactive window and Windows never pushes the
/// calling app behind other windows in Z-order.
fn close_with_response(
    session: &Rc<PickSession>,
    resp: Response,
    window: &mut Window,
    cx: &mut App,
) {
    if session.closing.replace(true) {
        return;
    }
    let picker_hwnd = hwnd_of(window);
    let owner = session.req.owner;
    let win_handle = window.window_handle();
    let detach_owner = move || {
        if picker_hwnd != 0 && fe_win::window::owner_of(picker_hwnd) != 0 {
            fe_win::window::set_owner(picker_hwnd, 0);
        }
    };
    match session.reply.borrow_mut().take() {
        Some(ReplyChannel::Pipe(arc)) => {
            let mut top_owner = fe_win::window::prepare_foreground_handoff(owner, true);
            if top_owner == 0 {
                top_owner = fe_win::window::next_other_process_window(picker_hwnd);
            }
            cx.spawn(async move |cx| {
                cx.background_spawn(async move {
                    if let Ok(mut guard) = arc.lock()
                        && let Some(mut f) = guard.take()
                        && let Err(e) = write_msg(&mut f, &PickerMsg::Done(resp))
                    {
                        log::warn!("picker answer write failed: {e}");
                    }
                    if top_owner != 0 {
                        fe_win::window::complete_foreground_handoff(top_owner, true);
                    }
                })
                .await;
                let _ = cx.update(|cx| {
                    detach_owner();
                    let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                });
            })
            .detach();
        }
        Some(ReplyChannel::InProcess(tx)) => {
            let mut top_owner = fe_win::window::prepare_foreground_handoff(owner, false);
            if top_owner == 0 {
                top_owner = fe_win::window::next_other_process_window(picker_hwnd);
            }
            let wait_for_owner = !resp.windows && top_owner != 0;
            let reply = if resp.windows {
                fe_win::dialog_catch::DialogReply::Windows
            } else if resp.ok {
                if let Some(first) = resp.paths.into_iter().next() {
                    fe_win::dialog_catch::DialogReply::File(PathBuf::from(first))
                } else {
                    fe_win::dialog_catch::DialogReply::Cancel
                }
            } else {
                fe_win::dialog_catch::DialogReply::Cancel
            };
            cx.spawn(async move |cx| {
                cx.background_spawn(async move {
                    let _ = tx.send(reply);
                    if wait_for_owner {
                        fe_win::window::complete_foreground_handoff(top_owner, true);
                    }
                })
                .await;
                let _ = cx.update(|cx| {
                    detach_owner();
                    let _ = win_handle.update(cx, |_, window, _| window.remove_window());
                });
            })
            .detach();
        }
        None => {
            detach_owner();
            window.remove_window();
        }
    }
}

fn finish(
    shell: &mut ExplorerShell,
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut Context<ExplorerShell>,
) {
    let Some(s) = shell.picker.clone() else {
        return;
    };
    if s.is_closing() {
        return;
    }
    let key = app_key(&s.req);
    if !key.is_empty()
        && let Some(dir) = finished_folder(s.req.mode, &paths)
    {
        let dir_str = dir.to_string_lossy().into_owned();
        crate::settings::update_app_settings(cx, move |st| {
            st.dialog_last_folders.insert(key, dir_str);
        });
    }
    remember_picker_size(window, cx);
    close_with_response(
        &s,
        Response {
            ok: true,
            paths: paths
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            filter_index: s.filter_ix.get(),
            windows: false,
        },
        window,
        cx,
    );
}

pub fn cancel_session(session: &Rc<PickSession>, window: &mut Window, cx: &mut App) {
    if session.is_closing() {
        return;
    }
    remember_picker_size(window, cx);
    close_with_response(
        session,
        Response {
            ok: false,
            paths: Vec::new(),
            filter_index: session.filter_ix.get(),
            windows: false,
        },
        window,
        cx,
    );
}

pub fn cancel(shell: &ExplorerShell, window: &mut Window, cx: &mut App) {
    if let Some(s) = shell.picker.as_ref() {
        cancel_session(s, window, cx);
    } else {
        window.remove_window();
    }
}

pub fn use_windows_dialog(
    shell: &ExplorerShell,
    window: &mut Window,
    cx: &mut Context<ExplorerShell>,
) {
    let Some(s) = shell.picker.clone() else {
        return;
    };
    if s.is_closing() {
        return;
    }
    let key = app_key(&s.req);
    if !key.is_empty() {
        let mut updated = Vec::new();
        crate::settings::update_app_settings(cx, |st| {
            if !st.dialog_windows_apps.contains(&key) {
                st.dialog_windows_apps.push(key.clone());
                st.dialog_windows_apps.sort();
            }
            updated = st.dialog_windows_apps.clone();
        });
        mirror_windows_apps(updated);
    }
    close_with_response(
        &s,
        Response {
            ok: false,
            paths: Vec::new(),
            filter_index: s.filter_ix.get(),
            windows: true,
        },
        window,
        cx,
    );
}

pub fn remember_picker_size(window: &Window, cx: &mut App) {
    let sz = window.window_bounds().get_bounds().size;
    let w = (f32::from(sz.width).round() as u16).clamp(640, 3840);
    let h = (f32::from(sz.height).round() as u16).clamp(400, 2160);
    crate::settings::update_app_settings(cx, |st| {
        st.picker_size = Some([w, h]);
    });
}

/// Strips Win32 `&` mnemonic markers (preserving `&&` as `&`) and collapses extra spaces.
fn clean_mnemonic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn set_local_check(list: &mut [CustomControl], id: u32, val: bool) {
    for c in list {
        if c.id == id
            && let CustomControlKind::CheckButton { checked } = &mut c.kind
        {
            *checked = val;
            return;
        }
        if let CustomControlKind::VisualGroup { children } = &mut c.kind {
            set_local_check(children, id, val);
        }
    }
}

fn set_local_selected(list: &mut [CustomControl], id: u32, item: u32) {
    for c in list {
        if c.id == id {
            match &mut c.kind {
                CustomControlKind::ComboBox { selected, .. }
                | CustomControlKind::RadioButtonList { selected, .. } => {
                    *selected = Some(item);
                    return;
                }
                _ => {}
            }
        }
        if let CustomControlKind::VisualGroup { children } = &mut c.kind {
            set_local_selected(children, id, item);
        }
    }
}

fn has_visible_controls(list: &[CustomControl]) -> bool {
    list.iter().any(|c| {
        if !c.visible {
            return false;
        }
        match &c.kind {
            CustomControlKind::VisualGroup { children } => has_visible_controls(children),
            CustomControlKind::Separator => false,
            _ => true,
        }
    })
}

/// Sends a live `PickerMsg` over the duplex pipe and applies the app's `HostMsg` update.
fn send_live_event(
    session: &Rc<PickSession>,
    shell_weak: WeakEntity<ExplorerShell>,
    win_handle: AnyWindowHandle,
    msg: PickerMsg,
    cx: &mut App,
) {
    if session.is_closing() {
        return;
    }
    let Some(pipe) = session.pipe_arc() else {
        return;
    };
    cx.spawn(async move |cx| {
        let reply = cx
            .background_spawn(async move {
                let mut guard = pipe.lock().ok()?;
                let f = guard.as_mut()?;
                write_msg(f, &msg).ok()?;
                read_msg::<HostMsg>(f).ok()
            })
            .await;
        let Some(host) = reply else {
            return;
        };
        let _ = cx.update(|cx| match host {
            HostMsg::Update {
                controls,
                file_name,
                filter_index,
            } => {
                let _ = win_handle.update(cx, |_, window, cx| {
                    let _ = shell_weak.update(cx, |shell, cx| {
                        if let Some(p) = shell.picker.as_ref() {
                            *p.controls.borrow_mut() = controls;
                            if let Some(ix) = filter_index {
                                p.filter_ix.set(ix.max(1));
                            }
                            if let Some(name) = file_name {
                                p.name_input.update(cx, |input, cx| {
                                    if input.value().as_ref() != name.as_str() {
                                        input.set_value(name, window, cx);
                                    }
                                });
                            }
                            cx.notify();
                        }
                    });
                });
            }
            HostMsg::Close => {
                let _ = shell_weak.update(cx, |shell, _| {
                    if let Some(p) = shell.picker.as_ref() {
                        p.closing.set(true);
                        let _ = p.reply.borrow_mut().take();
                    }
                });
                let _ = win_handle.update(cx, |_, window, _| window.remove_window());
            }
        });
    })
    .detach();
}

fn render_custom_control(
    ctrl: &CustomControl,
    shell_weak: &WeakEntity<ExplorerShell>,
    win_handle: AnyWindowHandle,
    border: Hsla,
    muted: Hsla,
) -> Option<AnyElement> {
    if !ctrl.visible {
        return None;
    }
    let id = ctrl.id;
    match &ctrl.kind {
        CustomControlKind::VisualGroup { children } => {
            if !has_visible_controls(children) {
                return None;
            }
            let mut group = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_x(px(10.0))
                .gap_y(px(4.0));
            let lbl = clean_mnemonic(&ctrl.label);
            if !lbl.is_empty() {
                group = group.child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(muted)
                        .whitespace_nowrap()
                        .child(lbl),
                );
            }
            for child in children {
                if let Some(el) = render_custom_control(child, shell_weak, win_handle, border, muted) {
                    group = group.child(el);
                }
            }
            Some(group.into_any_element())
        }
        CustomControlKind::CheckButton { checked } => {
            let sw = shell_weak.clone();
            let lbl = clean_mnemonic(&ctrl.label);
            Some(
                Checkbox::new(("fe-pick-chk", id as usize))
                    .label(lbl)
                    .checked(*checked)
                    .disabled(!ctrl.enabled)
                    .on_click(move |val: &bool, _, cx| {
                        let checked = *val;
                        let sw_inner = sw.clone();
                        let _ = sw.update(cx, |shell, cx| {
                            if let Some(p) = shell.picker.clone() {
                                set_local_check(&mut p.controls.borrow_mut(), id, checked);
                                send_live_event(
                                    &p,
                                    sw_inner,
                                    win_handle,
                                    PickerMsg::CheckToggled { id, checked },
                                    cx,
                                );
                                cx.notify();
                            }
                        });
                    })
                    .into_any_element(),
            )
        }
        CustomControlKind::ComboBox { items, selected }
        | CustomControlKind::RadioButtonList { items, selected } => {
            let visible_items: Vec<_> = items.iter().filter(|it| it.visible).cloned().collect();
            let sel_label = selected
                .and_then(|sid| visible_items.iter().find(|it| it.id == sid))
                .or_else(|| visible_items.first())
                .map(|it| clean_mnemonic(&it.label))
                .unwrap_or_else(|| clean_mnemonic(&ctrl.label));
            let active_item = *selected;
            let sw = shell_weak.clone();
            Some(
                Button::new(("fe-pick-cb", id as usize))
                    .small()
                    .outline()
                    .disabled(!ctrl.enabled)
                    .label(sel_label)
                    .icon(Icon::new(AssetIcon::ChevronDown).size(px(12.0)))
                    .dropdown_menu(move |mut menu, _, _| {
                        for it in &visible_items {
                            let item_id = it.id;
                            let sw_item = sw.clone();
                            menu = menu.item(
                                PopupMenuItem::new(clean_mnemonic(&it.label))
                                    .checked(active_item == Some(item_id))
                                    .disabled(!it.enabled)
                                    .on_click(move |_, _, cx| {
                                        let sw_inner = sw_item.clone();
                                        let _ = sw_item.update(cx, |shell, cx| {
                                            if let Some(p) = shell.picker.clone() {
                                                set_local_selected(
                                                    &mut p.controls.borrow_mut(),
                                                    id,
                                                    item_id,
                                                );
                                                send_live_event(
                                                    &p,
                                                    sw_inner,
                                                    win_handle,
                                                    PickerMsg::ItemSelected { id, item: item_id },
                                                    cx,
                                                );
                                                cx.notify();
                                            }
                                        });
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element(),
            )
        }
        CustomControlKind::Menu { items } => {
            let visible_items: Vec<_> = items.iter().filter(|it| it.visible).cloned().collect();
            let sw = shell_weak.clone();
            Some(
                Button::new(("fe-pick-menu", id as usize))
                    .small()
                    .outline()
                    .disabled(!ctrl.enabled)
                    .label(clean_mnemonic(&ctrl.label))
                    .icon(Icon::new(AssetIcon::ChevronDown).size(px(12.0)))
                    .dropdown_menu(move |mut menu, _, _| {
                        for it in &visible_items {
                            let item_id = it.id;
                            let sw_item = sw.clone();
                            menu = menu.item(
                                PopupMenuItem::new(clean_mnemonic(&it.label))
                                    .disabled(!it.enabled)
                                    .on_click(move |_, _, cx| {
                                        let sw_inner = sw_item.clone();
                                        let _ = sw_item.update(cx, |shell, cx| {
                                            if let Some(p) = shell.picker.clone() {
                                                send_live_event(
                                                    &p,
                                                    sw_inner,
                                                    win_handle,
                                                    PickerMsg::ItemSelected { id, item: item_id },
                                                    cx,
                                                );
                                            }
                                        });
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element(),
            )
        }
        CustomControlKind::PushButton => {
            let sw = shell_weak.clone();
            Some(
                Button::new(("fe-pick-btn", id as usize))
                    .small()
                    .outline()
                    .disabled(!ctrl.enabled)
                    .label(clean_mnemonic(&ctrl.label))
                    .on_click(move |_, _, cx| {
                        let sw_inner = sw.clone();
                        let _ = sw.update(cx, |shell, cx| {
                            if let Some(p) = shell.picker.clone() {
                                send_live_event(
                                    &p,
                                    sw_inner,
                                    win_handle,
                                    PickerMsg::ButtonClicked { id },
                                    cx,
                                );
                            }
                        });
                    })
                    .into_any_element(),
            )
        }
        CustomControlKind::Text => {
            let lbl = clean_mnemonic(&ctrl.label);
            if lbl.is_empty() {
                return None;
            }
            Some(
                div()
                    .text_xs()
                    .font_medium()
                    .text_color(muted)
                    .whitespace_nowrap()
                    .child(lbl)
                    .into_any_element(),
            )
        }
        CustomControlKind::Separator => {
            Some(div().w(px(1.0)).h(px(14.0)).bg(border).into_any_element())
        }
        CustomControlKind::EditBox { text } => {
            if text.is_empty() {
                return None;
            }
            Some(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(text.clone())
                    .into_any_element(),
            )
        }
    }
}

/// Renders the bottom Open / Save picker bar.
pub fn render_picker_bar(
    shell: &ExplorerShell,
    window: &mut Window,
    cx: &mut Context<ExplorerShell>,
) -> Option<AnyElement> {
    let s = shell.picker.as_ref()?.clone();
    let theme = cx.theme();
    let border = theme.border;
    let bg = theme.background;
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let primary = theme.primary;

    let selected = shell.selected_paths_in_active_pane();
    let folder_selected = selected.len() == 1 && selected[0].is_dir();
    let mut ok_text = ok_label(&s.req, folder_selected);
    if s.req.multi && s.req.mode != Mode::Save {
        let multi_count = match s.req.mode {
            Mode::Folder => selected.iter().filter(|p| p.is_dir()).count(),
            Mode::Open => selected.iter().filter(|p| !p.is_dir()).count(),
            Mode::Save => 0,
        };
        if multi_count > 1 {
            ok_text = format!("{ok_text} ({multi_count})").into();
        }
    }
    let name_label = if s.req.mode == Mode::Folder {
        "Folder:"
    } else {
        "File name:"
    };

    let key = app_key(&s.req);
    let app_display = s
        .req
        .app
        .trim()
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE")
        .to_string();
    let cur_dir = shell.workspace.active_pane().active_tab().path().to_path_buf();
    let cur_fs_dir = (VirtualLocation::from_path(&cur_dir).is_none() && cur_dir.is_dir())
        .then_some(cur_dir);
    let is_pinned = !key.is_empty()
        && crate::settings::app_settings(cx)
            .dialog_folders
            .get(&key)
            .is_some_and(|p| cur_fs_dir.as_deref() == Some(Path::new(p)));

    let has_filters = !s.req.filters.is_empty() && s.req.mode != Mode::Folder;
    let active_filter = s.active_filter_label();
    let filters = s.req.filters.clone();
    let active_filter_ix = s.filter_ix.get();
    let shell_weak = cx.weak_entity();
    let win_handle = window.window_handle();

    let mut row1 = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .w_full()
        .child(
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_sm()
                .text_color(muted)
                .child(name_label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(&s.name_input).small()),
        );

    if has_filters {
        let sw_filter = shell_weak.clone();
        row1 = row1.child(
            Button::new("fe-pick-filter")
                .small()
                .outline()
                .label(active_filter)
                .icon(Icon::new(AssetIcon::ChevronDown).size(px(12.0)))
                .dropdown_menu(move |mut menu, _, _| {
                    for (idx, f) in filters.iter().enumerate() {
                        let one_based = (idx + 1) as u32;
                        let label = if f.name.trim().is_empty() {
                            f.spec.clone()
                        } else {
                            format!("{} ({})", f.name, f.spec)
                        };
                        let sw = sw_filter.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(one_based == active_filter_ix)
                                .on_click(move |_, _, cx| {
                                    let sw_inner = sw.clone();
                                    let _ = sw.update(cx, |shell, cx| {
                                        if let Some(p) = shell.picker.clone() {
                                            p.filter_ix.set(one_based);
                                            if !p.controls.borrow().is_empty() {
                                                send_live_event(
                                                    &p,
                                                    sw_inner,
                                                    win_handle,
                                                    PickerMsg::TypeChanged {
                                                        filter_index: one_based,
                                                    },
                                                    cx,
                                                );
                                            }
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    menu
                }),
        );
    }

    let mut left_tools = div().flex().flex_row().items_center().gap(px(6.0));
    if !key.is_empty() {
        let pin_tip: SharedString = if is_pinned {
            format!("Unpin start folder for {app_display}").into()
        } else {
            format!("Always start in this folder for {app_display}").into()
        };
        let pin_key = key.clone();
        let pin_dir = cur_fs_dir.clone();
        left_tools = left_tools
            .child(
                Button::new("fe-pick-pin")
                    .small()
                    .ghost()
                    .icon(
                        Icon::new(AssetIcon::Pin)
                            .size(px(14.0))
                            .text_color(if is_pinned { primary } else { muted }),
                    )
                    .tooltip(pin_tip)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let k = pin_key.clone();
                        let d = pin_dir.clone();
                        crate::settings::update_app_settings(cx, move |st| {
                            if is_pinned {
                                st.dialog_folders.remove(&k);
                            } else if let Some(dir) = d {
                                st.dialog_folders.insert(k, dir.to_string_lossy().into_owned());
                            }
                        });
                        cx.notify();
                    })),
            )
            .child({
                let win_tip: SharedString =
                    format!("Use Windows' native dialog for {app_display}").into();
                Button::new("fe-pick-win-dlg")
                    .small()
                    .ghost()
                    .icon(Icon::new(AssetIcon::AppWindow).size(px(14.0)).text_color(muted))
                    .tooltip(win_tip)
                    .on_click(cx.listener(|shell, _, window, cx| {
                        use_windows_dialog(shell, window, cx);
                    }))
            });
    }

    let row2 = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .child(left_tools)
        .child(
            // WinUI 3 order, matching Batch Rename and the app's other dialogs: primary first, Cancel last.
            div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .child(
                    Button::new("fe-pick-ok")
                        .primary()
                        .min_w(px(88.0))
                        .label(ok_text)
                        .on_click(cx.listener(|shell, _, window, cx| {
                            accept(shell, window, cx);
                        })),
                )
                .child(
                    Button::new("fe-pick-cancel")
                        .outline()
                        .min_w(px(88.0))
                        .label("Cancel")
                        .on_click(cx.listener(|shell, _, window, cx| {
                            cancel(shell, window, cx);
                        })),
                ),
        );

    let controls_snapshot = s.controls.borrow().clone();
    let custom_row = if has_visible_controls(&controls_snapshot) {
        let mut strip = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_x(px(14.0))
            .gap_y(px(6.0))
            .w_full()
            .px_2()
            .py_1()
            .rounded(px(6.0))
            .border_1()
            .border_color(border);
        for ctrl in &controls_snapshot {
            if let Some(el) = render_custom_control(ctrl, &shell_weak, win_handle, border, muted) {
                strip = strip.child(el);
            }
        }
        Some(strip)
    } else {
        None
    };

    let mut bar = div()
        .id("fe-picker-bar")
        .flex_shrink_0()
        .w_full()
        .flex()
        .flex_col()
        .gap_3()
        .px_4()
        .py_3()
        .bg(bg)
        .text_color(fg)
        .border_t_1()
        .border_color(border)
        .child(row1);
    if let Some(strip) = custom_row {
        bar = bar.child(strip);
    }
    Some(bar.child(row2).into_any_element())
}

#[cfg(test)]
mod tests {
    use super::{is_pick_pipe, parse_typed_names};

    #[test]
    fn validates_pick_pipe_strictly() {
        assert!(is_pick_pipe(
            r"\\.\pipe\fileshelf-pick-1234-0-0123456789abcdef0123456789abcdef"
        ));
        assert!(!is_pick_pipe(r"\\host\share\x"));
        assert!(!is_pick_pipe(r"C:\Users\me\secret.txt"));
        assert!(!is_pick_pipe(r"\\.\pipe\fileshelf-pick-..\x"));
        assert!(!is_pick_pipe(r"\\.\pipe\other"));
    }

    #[test]
    fn parses_single_and_multi_typed_names() {
        assert_eq!(parse_typed_names("notes.txt"), vec!["notes.txt"]);
        assert_eq!(
            parse_typed_names("\"a.txt\" \"b c.txt\""),
            vec!["a.txt", "b c.txt"]
        );
        assert!(parse_typed_names("   ").is_empty());
    }
}
