use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel as channel;
use fe_core::{
    ActivitySection, DEFAULT_BUDGET_BYTES, DisplayRow, DriveInfo, FileEntry, GroupBy, NameFilter,
    PaneId, QuickAccessItem, SortField, SortOrder, SplitDirection, SplitNode, ThumbLru, UndoStack,
    ViewMode, WorkspaceState, attrs, build_display_rows, expand_tree_rows, sort_entries,
};
use fe_win::{BgraImage, DirWatch, IconPool, ImageKind};
use gpui_kit::component::{
    ActiveTheme, IconName, WindowExt,
    button::{Button, ButtonVariants as _},
    dialog::{DialogClose, DialogFooter},
    input::{InputEvent, InputState},
    menu::PopupMenu,
    resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::{
    BringAllToFront, ClearSelection, CloseTab, CopyAsPath, CopySelection, CreateShortcut,
    CustomizeView, CutSelection, CycleWindows, DeleteSelection, FocusSearch, GoBack, GoForward,
    GoUp, GroupByCreated, GroupByModified, GroupByName, GroupByNone, GroupBySize, GroupByType,
    InvertSelection, MergeAllWindows, MoveTabToNewWindow, NewEmptyFile, NewFolder,
    NewFolderFromSelection, NewTab, NewWindow, NextTab, OpenCommandPalette, OpenInTerminal,
    OpenSelected, PasteItems, PermanentDeleteSelection, PrevTab, RedoAction, Refresh, RenameNext,
    RenamePrev, RenameSelection, SelectAll, SelectFirst, SelectLast, SelectLeft, SelectNext,
    SelectPrev, SelectRight, ShowProperties, SortAscending, SortByCreated, SortByModified,
    SortByName, SortBySize, SortByType, SortDescending, ToggleBottomPanel, ToggleDotfiles,
    ToggleDryRun, ToggleExplorerQuickAccess, ToggleExplorerThisPc, ToggleFileExtensions,
    ToggleHiddenFiles, TogglePathBar, ToggleRightPanel, ToggleSidebar, ToggleSplitHorizontal,
    ToggleSplitVertical, ToggleStatusBar, ToggleTabBar, UndoAction, ViewAsColumns, ViewAsDetails,
    ViewAsIcons, ViewAsLargeIcons, ViewAsPictures, ViewAsTreeDetails,
};

#[derive(Clone, Copy, Debug)]
enum WakeEvent {
    IconsReady,
    DirChanged(PaneId),
}

enum ListStreamMsg {
    Batch(Vec<FileEntry>),
    Done(anyhow::Result<bool>),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PaneListing {
    pub(crate) entries: Vec<FileEntry>,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
}

pub struct ExplorerShell {
    pub(crate) workspace: WorkspaceState,
    pub(crate) drives: Vec<DriveInfo>,
    pub(crate) quick_access: Vec<QuickAccessItem>,
    pub(crate) listings: HashMap<PaneId, PaneListing>,
    pub(crate) subdir_cache: HashMap<PathBuf, Vec<FileEntry>>,
    pub(crate) subdir_loading: HashSet<PathBuf>,
    pub(crate) icon_pool: IconPool,
    pub(crate) icon_cache: HashMap<String, Option<Arc<RenderImage>>>,
    pub(crate) icon_lru: ThumbLru,
    pub(crate) photo_aspects: HashMap<PathBuf, f32>,
    pub(crate) scroll_handles: HashMap<PaneId, UniformListScrollHandle>,
    pub(crate) grid_scroll_handles: HashMap<PaneId, UniformListScrollHandle>,
    pub(crate) col_scroll_handles: HashMap<(PaneId, usize), UniformListScrollHandle>,
    pub(crate) miller_scroll_handles: HashMap<PaneId, ScrollHandle>,
    pub(crate) pane_widths: HashMap<PaneId, Rc<Cell<f32>>>,
    pub(crate) preview_width: Rc<Cell<f32>>,
    pub(crate) show_hidden: bool,
    pub(crate) show_dotfiles: bool,
    pub(crate) show_file_extensions: bool,
    pub(crate) filter_query: String,
    pub(crate) search_editing: bool,
    pub(crate) undo_stack: UndoStack,
    pub(crate) cut_paths: HashSet<PathBuf>,
    pub(crate) dry_run: bool,
    pub(crate) dry_run_clipboard: Option<(Vec<PathBuf>, fe_win::Transfer)>,
    pub(crate) dry_run_note: Option<String>,
    pub(crate) inline_rename: Option<crate::rename::InlineRename>,
    pub(crate) drag_tab_hover: Option<(PaneId, usize, Task<()>)>,
    pub(crate) marquee: Option<crate::dnd::MarqueeState>,
    pub(crate) pane_body_bounds: HashMap<PaneId, Rc<Cell<Bounds<Pixels>>>>,
    pub(crate) pane_item_bounds: HashMap<PaneId, Rc<RefCell<Vec<(PathBuf, Bounds<Pixels>)>>>>,
    pub(crate) context_menu: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
    pub(crate) open_icon_cache: HashMap<String, Option<Arc<RenderImage>>>,
    pub(crate) open_with_cache: HashMap<String, Vec<crate::context_menu::CachedOpenWithApp>>,
    pub(crate) right_panel: crate::right_panel::RightPanelState,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) search_input: Entity<InputState>,
    pub(crate) shell_split: Entity<ResizableState>,
    pub(crate) branch_splits: HashMap<u64, Entity<ResizableState>>,
    wake_tx: channel::Sender<WakeEvent>,
    watches: HashMap<PaneId, DirWatch>,
    _wake_task: Task<()>,
    _drive_poll_task: Task<()>,
    load_cancels: HashMap<PaneId, Arc<AtomicBool>>,
    _load_tasks: HashMap<PaneId, Task<()>>,
    _subdir_tasks: HashMap<PathBuf, Task<()>>,
    last_selection_at: Instant,
    _preview_upgrade_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) fn bgra_to_render_image(bgra: BgraImage) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(bgra.width, bgra.height, bgra.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

pub(crate) fn image_cache_key(entry: &FileEntry, size: u32, prefer_thumb: bool) -> (String, ImageKind) {
    if !entry.is_dir()
        && prefer_thumb
        && !entry.is_cloud_placeholder()
        && fe_win::supports_thumbnail(entry.extension())
    {
        return (
            format!("thumb:{}@{size}", entry.path().to_string_lossy()),
            ImageKind::Thumbnail,
        );
    }
    if entry.is_dir() {
        // In Windows, folders with READONLY or SYSTEM attributes can define a custom icon
        // via desktop.ini (Desktop, Downloads, Documents, Contacts, etc.), so cache them
        // per-path rather than sharing the generic plain-folder cache slot.
        if (entry.attrs_value() & (attrs::READONLY | attrs::SYSTEM)) != 0 {
            return (
                format!("dir:{}@{size}", entry.path().to_string_lossy()),
                ImageKind::Icon,
            );
        }
        return (format!("__folder__@{size}"), ImageKind::Icon);
    }
    let ext = entry.extension();
    if fe_win::has_unique_icon(ext) {
        return (
            format!("path:{}@{size}", entry.path().to_string_lossy()),
            ImageKind::Icon,
        );
    }
    let key = match ext {
        Some(ext) if !ext.is_empty() => format!("ext:{ext}@{size}"),
        _ => format!("__file__@{size}"),
    };
    (key, ImageKind::Icon)
}

pub(crate) fn icon_cache_key(entry: &FileEntry) -> String {
    image_cache_key(entry, 24, false).0
}

impl ExplorerShell {
    pub fn new_at(
        initial_dir: Option<PathBuf>,
        dry_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let start_dir = initial_dir.unwrap_or_else(fe_win::default_start_dir);
        let workspace = WorkspaceState::new(start_dir);
        let initial_pane = workspace.active_pane_id();
        let drives = fe_win::list_drives();
        let quick_access = fe_win::quick_access_items();
        let focus_handle = cx.focus_handle();

        let (wake_tx, wake_rx) = channel::unbounded::<WakeEvent>();
        let icon_wake_tx = wake_tx.clone();
        let icon_pool = IconPool::new(2, move || {
            let _ = icon_wake_tx.try_send(WakeEvent::IconsReady);
        });

        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter (*, ext:png, -ext:lnk, re:...)")
        });

        let shell_split = cx.new(|_| ResizableState::default());

        let search_sub = cx.subscribe_in(&search_input, window, |this, state, event, window, cx| {
            match event {
                InputEvent::Change => {
                    this.filter_query = state.read(cx).value().to_string();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let raw = state.read(cx).value().trim().to_string();
                    if !raw.is_empty() {
                        let target = PathBuf::from(&raw);
                        if target.is_dir() {
                            let pane = this.workspace.active_pane_id();
                            this.navigate_pane(pane, target, window, cx);
                            this.filter_query.clear();
                            state.update(cx, |input, cx| {
                                input.set_value(String::new(), window, cx);
                            });
                            this.search_editing = false;
                            window.focus(&this.focus_handle, cx);
                            return;
                        }
                    }
                    this.search_editing = false;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.search_editing = false;
                    cx.notify();
                }
                InputEvent::Focus => {}
            }
        });

        let wake_task = cx.spawn(async move |this, cx| {
            loop {
                let rx = wake_rx.clone();
                let event = cx.background_spawn(async move { rx.recv().ok() }).await;
                let Some(event) = event else {
                    break;
                };
                let ok = this.update(cx, |shell, cx| match event {
                    WakeEvent::IconsReady => {
                        let results = shell.icon_pool.drain_results();
                        if !results.is_empty() {
                            for item in results {
                                if let (Some(bgra), Some(rest)) =
                                    (item.image.as_ref(), item.key.strip_prefix("thumb:"))
                                {
                                    if let Some(at) = rest.rfind('@') {
                                        if bgra.width > 0 && bgra.height > 0 {
                                            let aspect = bgra.width as f32 / bgra.height as f32;
                                            shell
                                                .photo_aspects
                                                .insert(PathBuf::from(&rest[..at]), aspect);
                                        }
                                    }
                                }
                                let byte_len = item
                                    .image
                                    .as_ref()
                                    .map(|b| b.data.len())
                                    .unwrap_or(0);
                                let img = item.image.and_then(bgra_to_render_image);
                                let evicted = shell.icon_lru.insert(item.key.clone(), byte_len);
                                shell.icon_cache.insert(item.key, img);
                                for old_key in evicted {
                                    shell.icon_cache.remove(&old_key);
                                }
                            }
                            cx.notify();
                        }
                    }
                    WakeEvent::DirChanged(pane_id) => {
                        if shell.workspace.pane(pane_id).is_some() {
                            shell.reload_pane(pane_id, cx);
                        }
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        });

        let drive_poll_task = cx.spawn(async move |this, cx| {
            let mut last_mask = fe_win::drive_mask();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                let mask = fe_win::drive_mask();
                if mask != last_mask {
                    last_mask = mask;
                    let drives = cx
                        .background_spawn(async move { fe_win::list_drives() })
                        .await;
                    let ok = this.update(cx, |shell, cx| {
                        shell.drives = drives;
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            }
        });

        let mut scroll_handles = HashMap::new();
        scroll_handles.insert(initial_pane, UniformListScrollHandle::new());
        let mut grid_scroll_handles = HashMap::new();
        grid_scroll_handles.insert(initial_pane, UniformListScrollHandle::new());
        let mut miller_scroll_handles = HashMap::new();
        miller_scroll_handles.insert(initial_pane, ScrollHandle::new());
        let mut pane_widths = HashMap::new();
        pane_widths.insert(initial_pane, Rc::new(Cell::new(1024.0)));

        let shell_weak = cx.weak_entity();
        let drag_esc_sub = cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key.as_str() == "escape" {
                if cx.has_active_drag() {
                    cx.stop_propagation();
                    window.prevent_default();
                    let _ = shell_weak.update(cx, |shell, _| {
                        shell.drag_tab_hover = None;
                    });
                    cx.stop_active_drag(window);
                    window.refresh();
                } else {
                    let cancelled = shell_weak
                        .update(cx, |shell, cx| shell.cancel_marquee(cx))
                        .unwrap_or(false);
                    if cancelled {
                        cx.stop_propagation();
                        window.prevent_default();
                    }
                }
            }
        });

        let mut shell = Self {
            workspace,
            drives,
            quick_access,
            listings: HashMap::new(),
            subdir_cache: HashMap::new(),
            subdir_loading: HashSet::new(),
            icon_pool,
            icon_cache: HashMap::new(),
            icon_lru: ThumbLru::new(DEFAULT_BUDGET_BYTES),
            photo_aspects: HashMap::new(),
            scroll_handles,
            grid_scroll_handles,
            col_scroll_handles: HashMap::new(),
            miller_scroll_handles,
            pane_widths,
            preview_width: Rc::new(Cell::new(258.0)),
            show_hidden: false,
            show_dotfiles: false,
            show_file_extensions: true,
            filter_query: String::new(),
            search_editing: false,
            undo_stack: UndoStack::default(),
            cut_paths: HashSet::new(),
            dry_run,
            dry_run_clipboard: None,
            dry_run_note: dry_run.then(|| "Simulation active — no disk changes".to_string()),
            inline_rename: None,
            drag_tab_hover: None,
            marquee: None,
            pane_body_bounds: HashMap::new(),
            pane_item_bounds: HashMap::new(),
            context_menu: None,
            open_icon_cache: HashMap::new(),
            open_with_cache: HashMap::new(),
            right_panel: crate::right_panel::RightPanelState::default(),
            focus_handle,
            search_input,
            shell_split,
            branch_splits: HashMap::new(),
            wake_tx,
            watches: HashMap::new(),
            _wake_task: wake_task,
            _drive_poll_task: drive_poll_task,
            load_cancels: HashMap::new(),
            _load_tasks: HashMap::new(),
            _subdir_tasks: HashMap::new(),
            last_selection_at: Instant::now() - Duration::from_secs(1),
            _preview_upgrade_task: None,
            _subscriptions: vec![search_sub, drag_esc_sub],
        };

        shell.reload_pane_and_watch(initial_pane, cx);
        shell
    }

    fn sync_branch_states(&mut self, reset_all: bool, cx: &mut Context<Self>) {
        let active_branches: HashSet<u64> = self.workspace.branch_ids().into_iter().collect();
        self.branch_splits.retain(|id, _| active_branches.contains(id));
        for branch_id in active_branches {
            if reset_all || !self.branch_splits.contains_key(&branch_id) {
                self.branch_splits
                    .insert(branch_id, cx.new(|_| ResizableState::default()));
            }
        }
    }

    pub(crate) fn activate_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_editing = true;
        self.search_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn install_watch(&mut self, pane_id: PaneId) {
        self.watches.remove(&pane_id);
        let Some(pane) = self.workspace.pane(pane_id) else {
            return;
        };
        let dir = pane.active_tab().path().to_path_buf();
        let watch_dir = if let Some((archive, _)) = crate::archive_view::split(&dir) {
            match archive.parent() {
                Some(p) => p.to_path_buf(),
                None => return,
            }
        } else {
            dir
        };
        let tx = self.wake_tx.clone();
        if let Ok(watch) = fe_win::watch_dir(&watch_dir, Duration::from_millis(180), move || {
            let _ = tx.try_send(WakeEvent::DirChanged(pane_id));
        }) {
            self.watches.insert(pane_id, watch);
        }
    }

    pub(crate) fn reload_pane_and_watch(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        self.install_watch(pane_id);
        self.reload_pane(pane_id, cx);
    }

    pub(crate) fn reload_pane(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return;
        };
        let tab = pane.active_tab();
        let dir = tab.path().to_path_buf();
        let sort_field = tab.sort_field();
        let sort_order = tab.sort_order();
        let show_hidden = self.show_hidden;
        let show_dotfiles = self.show_dotfiles;

        if let Some(prev_cancel) = self.load_cancels.insert(pane_id, Arc::new(AtomicBool::new(false))) {
            prev_cancel.store(true, Ordering::Relaxed);
        }
        let cancel = self
            .load_cancels
            .get(&pane_id)
            .cloned()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

        let entry = self.listings.entry(pane_id).or_default();
        entry.loading = true;
        entry.error = None;
        cx.notify();

        let (tx, rx) = channel::unbounded::<ListStreamMsg>();
        let cancel_bg = cancel.clone();
        std::thread::spawn(move || {
            if let Some((archive, inner)) = crate::archive_view::split(&dir) {
                match crate::archive_view::list_inside(&archive, &inner) {
                    Ok(mut entries) => {
                        if !show_dotfiles {
                            entries.retain(|e| !e.is_dotfile());
                        }
                        let _ = tx.send(ListStreamMsg::Batch(entries));
                        let _ = tx.send(ListStreamMsg::Done(Ok(true)));
                    }
                    Err(err) => {
                        let _ = tx.send(ListStreamMsg::Done(Err(err)));
                    }
                }
                return;
            }
            let res = fe_win::list_directory_streamed(
                &dir,
                show_hidden,
                show_dotfiles,
                500,
                &cancel_bg,
                |batch| {
                    let _ = tx.send(ListStreamMsg::Batch(batch));
                },
            );
            let _ = tx.send(ListStreamMsg::Done(res));
        });

        let task = cx.spawn(async move |this, cx| {
            let mut received_any = false;
            loop {
                let rx_bg = rx.clone();
                let msg = cx.background_spawn(async move { rx_bg.recv().ok() }).await;
                let Some(msg) = msg else {
                    break;
                };
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                match msg {
                    ListStreamMsg::Batch(mut batch) => {
                        let is_first = !received_any;
                        received_any = true;
                        let ok = this.update(cx, |shell, cx| {
                            if shell.workspace.pane(pane_id).is_none()
                                || cancel.load(Ordering::Relaxed)
                            {
                                return;
                            }
                            let listing = shell.listings.entry(pane_id).or_default();
                            if is_first {
                                listing.entries = batch;
                            } else {
                                listing.entries.append(&mut batch);
                            }
                            sort_entries(&mut listing.entries, sort_field, sort_order);
                            listing.error = None;
                            cx.notify();
                        });
                        if ok.is_err() {
                            break;
                        }
                    }
                    ListStreamMsg::Done(result) => {
                        let _ = this.update(cx, |shell, cx| {
                            if shell.workspace.pane(pane_id).is_none()
                                || cancel.load(Ordering::Relaxed)
                            {
                                return;
                            }
                            let listing = shell.listings.entry(pane_id).or_default();
                            listing.loading = false;
                            match result {
                                Ok(true) => {
                                    if !received_any {
                                        listing.entries.clear();
                                    }
                                    listing.error = None;
                                }
                                Ok(false) => {}
                                Err(err) => {
                                    listing.entries.clear();
                                    listing.error = Some(err.to_string());
                                }
                            }
                            cx.notify();
                        });
                        break;
                    }
                }
            }
        });

        self._load_tasks.insert(pane_id, task);
    }

    pub(crate) fn reload_all_panes(&mut self, cx: &mut Context<Self>) {
        self.subdir_cache.clear();
        self.subdir_loading.clear();
        self._subdir_tasks.clear();
        for pane_id in self.workspace.pane_ids() {
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn ensure_subdir_loaded(
        &mut self,
        pane_id: PaneId,
        dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.subdir_cache.contains_key(&dir) || self.subdir_loading.contains(&dir) {
            return;
        }
        let Some(pane) = self.workspace.pane(pane_id) else {
            return;
        };
        let sort_field = pane.active_tab().sort_field();
        let sort_order = pane.active_tab().sort_order();
        let show_hidden = self.show_hidden;
        let show_dotfiles = self.show_dotfiles;

        self.subdir_loading.insert(dir.clone());
        cx.notify();

        let dir_for_task = dir.clone();
        let task = cx.spawn(async move |this, cx| {
            let dir_bg = dir_for_task.clone();
            let result = cx
                .background_spawn(async move {
                    if let Some((archive, inner)) = crate::archive_view::split(&dir_bg) {
                        let mut entries = crate::archive_view::list_inside(&archive, &inner)?;
                        if !show_dotfiles {
                            entries.retain(|e| !e.is_dotfile());
                        }
                        sort_entries(&mut entries, sort_field, sort_order);
                        return Ok(entries);
                    }
                    fe_win::list_directory(
                        &dir_bg,
                        sort_field,
                        sort_order,
                        show_hidden,
                        show_dotfiles,
                    )
                })
                .await;

            let _ = this.update(cx, |shell, cx| {
                shell.subdir_loading.remove(&dir_for_task);
                match result {
                    Ok(entries) => {
                        shell.subdir_cache.insert(dir_for_task, entries);
                    }
                    Err(_) => {
                        shell.subdir_cache.insert(dir_for_task, Vec::new());
                    }
                }
                cx.notify();
            });
        });

        self._subdir_tasks.insert(dir, task);
    }

    pub(crate) fn toggle_tree_dir(
        &mut self,
        pane_id: PaneId,
        dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let expanded = self
            .workspace
            .pane_mut(pane_id)
            .map(|pane| pane.active_tab_mut().toggle_expanded_dir(dir.clone()))
            .unwrap_or(false);
        if expanded {
            self.ensure_subdir_loaded(pane_id, dir, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn select_column_entry(
        &mut self,
        pane_id: PaneId,
        column_index: usize,
        path: PathBuf,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_len = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().column_chain().len())
            .unwrap_or(0);

        self.workspace.set_active_pane(pane_id);
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            let tab = pane.active_tab_mut();
            tab.set_selected_path(Some(path.clone()));
            if is_dir {
                tab.set_column_selection(column_index, Some(path.clone()));
            } else {
                tab.set_column_selection(column_index, None);
            }
        }

        let new_len = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().column_chain().len())
            .unwrap_or(0);
        if is_dir && new_len > prev_len {
            self.scroll_miller_to_right(pane_id, window);
        }

        if is_dir {
            self.ensure_subdir_loaded(pane_id, path, cx);
        } else {
            self.schedule_preview_upgrade(cx);
            cx.notify();
        }
    }

    pub(crate) fn scroll_miller_to_right(&self, pane_id: PaneId, window: &mut Window) {
        if let Some(handle) = self.miller_scroll_handles.get(&pane_id).cloned() {
            window.on_next_frame(move |window, _cx| {
                let max_x = handle.max_offset().x;
                if max_x > px(0.0) {
                    handle.set_offset(point(-max_x, px(0.0)));
                    window.refresh();
                }
            });
        }
    }

    pub(crate) fn navigate_pane(
        &mut self,
        pane_id: PaneId,
        target: PathBuf,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let changed = self
            .workspace
            .pane_mut(pane_id)
            .map(|pane| pane.active_tab_mut().navigate(target))
            .unwrap_or(false);
        if changed {
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn go_back(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if self.workspace.active_pane_mut().active_tab_mut().go_back() {
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn go_forward(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if self
            .workspace
            .active_pane_mut()
            .active_tab_mut()
            .go_forward()
        {
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn go_up(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if self.workspace.active_pane_mut().active_tab_mut().go_up() {
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn select_tab(
        &mut self,
        pane_id: PaneId,
        index: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let changed = self
            .workspace
            .pane_mut(pane_id)
            .map(|pane| pane.select_tab(index))
            .unwrap_or(false);
        if changed {
            self.reload_pane_and_watch(pane_id, cx);
        } else {
            self.schedule_preview_upgrade(cx);
            cx.notify();
        }
    }

    pub(crate) fn open_new_tab_in(
        &mut self,
        pane_id: PaneId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = self
            .workspace
            .pane(pane_id)
            .map(|pane| pane.active_tab().path().to_path_buf())
            .unwrap_or_else(fe_win::default_start_dir);
        self.workspace.open_new_tab(pane_id, path);
        self.reload_pane_and_watch(pane_id, cx);
    }

    pub(crate) fn close_tab_in(
        &mut self,
        pane_id: PaneId,
        index: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (tab_closed, pane_closed) = self.workspace.close_tab_or_pane(pane_id, index);
        if pane_closed {
            self.watches.remove(&pane_id);
            self.listings.remove(&pane_id);
            self.scroll_handles.remove(&pane_id);
            self.grid_scroll_handles.remove(&pane_id);
            self.col_scroll_handles.retain(|&(pid, _), _| pid != pane_id);
            self.miller_scroll_handles.remove(&pane_id);
            self.pane_widths.remove(&pane_id);
            self._load_tasks.remove(&pane_id);
            self.sync_branch_states(true, cx);
            self.schedule_preview_upgrade(cx);
            cx.notify();
        } else if tab_closed {
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn split_pane_with_dir(
        &mut self,
        reference: PaneId,
        direction: SplitDirection,
        before: bool,
        initial_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if let Some(new_pane) =
            self.workspace
                .split_pane_at(reference, direction, before, initial_path)
        {
            self.scroll_handles
                .insert(new_pane, UniformListScrollHandle::new());
            self.grid_scroll_handles
                .insert(new_pane, UniformListScrollHandle::new());
            self.miller_scroll_handles
                .insert(new_pane, ScrollHandle::new());
            self.pane_widths
                .insert(new_pane, Rc::new(Cell::new(500.0)));
            self.sync_branch_states(true, cx);
            self.reload_pane_and_watch(new_pane, cx);
        }
    }

    pub(crate) fn split_pane(
        &mut self,
        reference: PaneId,
        direction: SplitDirection,
        cx: &mut Context<Self>,
    ) {
        if let Some(new_pane) = self.workspace.split_pane(reference, direction) {
            self.scroll_handles
                .insert(new_pane, UniformListScrollHandle::new());
            self.grid_scroll_handles
                .insert(new_pane, UniformListScrollHandle::new());
            self.miller_scroll_handles
                .insert(new_pane, ScrollHandle::new());
            self.pane_widths
                .insert(new_pane, Rc::new(Cell::new(500.0)));
            // Reset branch resizable states so new siblings distribute space evenly like VS Code.
            self.sync_branch_states(true, cx);
            self.reload_pane_and_watch(new_pane, cx);
        }
    }

    pub(crate) fn toggle_sort(&mut self, pane_id: PaneId, field: SortField, cx: &mut Context<Self>) {
        self.workspace.set_active_pane(pane_id);
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().toggle_sort(field);
            let order = pane.active_tab().sort_order();
            if let Some(listing) = self.listings.get_mut(&pane_id) {
                sort_entries(&mut listing.entries, field, order);
            }
            for entries in self.subdir_cache.values_mut() {
                sort_entries(entries, field, order);
            }
            cx.notify();
        }
    }

    pub(crate) fn set_sort_field(&mut self, field: SortField, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_sort_field(field);
            let order = pane.active_tab().sort_order();
            if let Some(listing) = self.listings.get_mut(&pane_id) {
                sort_entries(&mut listing.entries, field, order);
            }
            for entries in self.subdir_cache.values_mut() {
                sort_entries(entries, field, order);
            }
            cx.notify();
        }
    }

    pub(crate) fn set_sort_order(&mut self, order: SortOrder, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_sort_order(order);
            let field = pane.active_tab().sort_field();
            if let Some(listing) = self.listings.get_mut(&pane_id) {
                sort_entries(&mut listing.entries, field, order);
            }
            for entries in self.subdir_cache.values_mut() {
                sort_entries(entries, field, order);
            }
            cx.notify();
        }
    }

    pub(crate) fn set_group_by(&mut self, group_by: GroupBy, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_group_by(group_by);
            cx.notify();
        }
    }

    pub(crate) fn set_view_mode(
        &mut self,
        mode: ViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_view_mode(mode);
            if mode == ViewMode::Columns {
                self.scroll_miller_to_right(pane_id, window);
            }
            cx.notify();
        }
    }

    pub(crate) fn toggle_group_collapsed(
        &mut self,
        pane_id: PaneId,
        key: &str,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().toggle_group_collapsed(key);
            cx.notify();
        }
    }

    pub(crate) fn visible_entry_paths(&self, pane_id: PaneId) -> Vec<PathBuf> {
        let filter = NameFilter::parse(&self.filter_query);
        let Some(listing) = self.listings.get(&pane_id) else {
            return Vec::new();
        };
        let filtered: Vec<FileEntry> = listing
            .entries
            .iter()
            .filter(|e| filter.is_empty() || filter.matches(e))
            .cloned()
            .collect();

        let Some(pane) = self.workspace.pane(pane_id) else {
            return filtered.into_iter().map(|e| e.path().to_path_buf()).collect();
        };
        let tab = pane.active_tab();
        let view_mode = tab.view_mode();
        let group_by = tab.group_by();
        let sort_order = tab.sort_order();
        let collapsed = tab.collapsed_groups();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        let rows = build_display_rows(&filtered, group_by, sort_order, now_ms, collapsed);

        match view_mode {
            ViewMode::TreeDetails => {
                let expanded = expand_tree_rows(rows, tab.expanded_dirs(), &self.subdir_cache);
                expanded
                    .into_iter()
                    .filter_map(|row| match row {
                        DisplayRow::Entry { entry, .. } => Some(entry.path().to_path_buf()),
                        DisplayRow::GroupHeader { .. } => None,
                    })
                    .collect()
            }
            ViewMode::Pictures => {
                // Match PhotoLayout::build order: within each group section, media first then others.
                let mut out = Vec::with_capacity(filtered.len());
                let mut pics: Vec<PathBuf> = Vec::new();
                let mut others: Vec<PathBuf> = Vec::new();
                let flush = |out: &mut Vec<PathBuf>,
                             pics: &mut Vec<PathBuf>,
                             others: &mut Vec<PathBuf>| {
                    out.append(pics);
                    out.append(others);
                };
                for row in rows {
                    match row {
                        DisplayRow::GroupHeader { .. } => flush(&mut out, &mut pics, &mut others),
                        DisplayRow::Entry { entry, .. } => {
                            if !entry.is_dir() && fe_win::is_picture_media(entry.extension()) {
                                pics.push(entry.path().to_path_buf());
                            } else {
                                others.push(entry.path().to_path_buf());
                            }
                        }
                    }
                }
                flush(&mut out, &mut pics, &mut others);
                out
            }
            _ => rows
                .into_iter()
                .filter_map(|row| match row {
                    DisplayRow::Entry { entry, .. } => Some(entry.path().to_path_buf()),
                    DisplayRow::GroupHeader { .. } => None,
                })
                .collect(),
        }
    }

    pub(crate) fn grid_columns_for_pane(&self, pane_id: PaneId, mode: ViewMode) -> usize {
        let tile_w: f32 = match mode {
            ViewMode::LargeIcons => 136.0,
            ViewMode::Icons => 96.0,
            _ => return 1,
        };
        let pane_w = self
            .pane_widths
            .get(&pane_id)
            .map(|c| c.get())
            .unwrap_or(1024.0);
        let inner_w = (pane_w - 24.0).max(tile_w);
        (((inner_w + 8.0) / (tile_w + 8.0)).floor() as usize).max(1)
    }

    pub(crate) fn best_cached_thumb(&self, path: &Path) -> Option<Arc<RenderImage>> {
        let path_str = path.to_string_lossy();
        for size in [384u32, 320, 256, 192, 128, 96, 64, 48] {
            let key = format!("thumb:{path_str}@{size}");
            if let Some(Some(img)) = self.icon_cache.get(&key) {
                return Some(img.clone());
            }
        }
        None
    }

    pub(crate) fn schedule_preview_upgrade(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let rapid = now.duration_since(self.last_selection_at) < Duration::from_millis(120);
        self.last_selection_at = now;
        self._preview_upgrade_task = None;

        if !self.workspace.right_panel_visible() {
            return;
        }
        self.refresh_right_panel_metadata(cx);
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        let is_media =
            fe_win::is_image_ext(entry.extension()) || fe_win::is_video_ext(entry.extension());
        let thumb_req = if is_media { 384 } else { 256 };
        let (preview_key, preview_kind) = image_cache_key(&entry, thumb_req, is_media);
        if self.icon_cache.contains_key(&preview_key) {
            return;
        }

        let path = entry.path().to_path_buf();
        if !rapid {
            self.icon_pool
                .request(preview_key, path, thumb_req, preview_kind);
            return;
        }

        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(75))
                .await;
            let _ = this.update(cx, |shell, _| {
                if !shell.icon_cache.contains_key(&preview_key) {
                    shell
                        .icon_pool
                        .request(preview_key, path, thumb_req, preview_kind);
                }
            });
        });
        self._preview_upgrade_task = Some(task);
    }

    pub(crate) fn select_entry_with_modifiers(
        &mut self,
        pane_id: PaneId,
        path: PathBuf,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let ordered = if modifiers.shift {
            self.visible_entry_paths(pane_id)
        } else {
            Vec::new()
        };
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            let tab = pane.active_tab_mut();
            if modifiers.control || modifiers.platform {
                tab.toggle_select(path);
            } else if modifiers.shift {
                tab.select_range(&ordered, &path);
            } else {
                tab.set_selected_path(Some(path));
            }
        }
        self.schedule_preview_upgrade(cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        let paths = self.visible_entry_paths(pane_id);
        if paths.is_empty() {
            return;
        }
        let current_ix = self
            .workspace
            .active_pane()
            .active_tab()
            .selected_path()
            .and_then(|sel| paths.iter().position(|p| p.as_path() == sel));

        let next_ix = match current_ix {
            Some(ix) => (ix as isize + delta).clamp(0, (paths.len() - 1) as isize) as usize,
            None => {
                if delta >= 0 {
                    0
                } else {
                    paths.len() - 1
                }
            }
        };

        let target = paths[next_ix].clone();
        let mode = self.workspace.active_pane().active_tab().view_mode();
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_selected_path(Some(target));
        }

        if matches!(mode, ViewMode::Icons | ViewMode::LargeIcons) {
            let cols = self.grid_columns_for_pane(pane_id, mode);
            if let Some(handle) = self.grid_scroll_handles.get(&pane_id) {
                handle.scroll_to_item(next_ix / cols, ScrollStrategy::Nearest);
            }
        } else if let Some(handle) = self.scroll_handles.get(&pane_id) {
            handle.scroll_to_item(next_ix, ScrollStrategy::Nearest);
        }
        self.schedule_preview_upgrade(cx);
        cx.notify();
    }

    pub(crate) fn jump_selection(&mut self, to_end: bool, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        let paths = self.visible_entry_paths(pane_id);
        let Some(target) = (if to_end { paths.last() } else { paths.first() }).cloned() else {
            return;
        };
        let target_ix = if to_end { paths.len() - 1 } else { 0 };
        let mode = self.workspace.active_pane().active_tab().view_mode();
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_selected_path(Some(target));
        }
        if matches!(mode, ViewMode::Icons | ViewMode::LargeIcons) {
            let cols = self.grid_columns_for_pane(pane_id, mode);
            if let Some(handle) = self.grid_scroll_handles.get(&pane_id) {
                handle.scroll_to_item(target_ix / cols, ScrollStrategy::Nearest);
            }
        } else if let Some(handle) = self.scroll_handles.get(&pane_id) {
            handle.scroll_to_item(target_ix, ScrollStrategy::Nearest);
        }
        self.schedule_preview_upgrade(cx);
        cx.notify();
    }

    pub(crate) fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        let pane_id = self.workspace.active_pane_id();
        self.open_item(
            pane_id,
            entry.path().to_path_buf(),
            entry.is_dir(),
            window,
            cx,
        );
    }

    pub(crate) fn selected_summary(&self) -> (usize, u64) {
        let pane_id = self.workspace.active_pane_id();
        let selected = self.workspace.active_pane().active_tab().selected_paths();
        let count = selected.len();
        if count == 0 {
            return (0, 0);
        }
        let mut total_bytes = 0u64;
        if let Some(listing) = self.listings.get(&pane_id) {
            for entry in &listing.entries {
                if selected.contains(entry.path()) {
                    total_bytes += entry.size_bytes_value().unwrap_or(0);
                }
            }
        }
        (count, total_bytes)
    }

    pub(crate) fn select_activity(&mut self, section: ActivitySection, cx: &mut Context<Self>) {
        self.workspace.select_activity(section);
        cx.notify();
    }

    pub(crate) fn set_show_hidden(&mut self, show_hidden: bool, cx: &mut Context<Self>) {
        if self.show_hidden != show_hidden {
            self.show_hidden = show_hidden;
            self.reload_all_panes(cx);
        }
    }

    pub(crate) fn set_show_dotfiles(&mut self, show_dotfiles: bool, cx: &mut Context<Self>) {
        if self.show_dotfiles != show_dotfiles {
            self.show_dotfiles = show_dotfiles;
            self.reload_all_panes(cx);
        }
    }

    pub(crate) fn set_show_file_extensions(
        &mut self,
        show_file_extensions: bool,
        cx: &mut Context<Self>,
    ) {
        if self.show_file_extensions != show_file_extensions {
            self.show_file_extensions = show_file_extensions;
            cx.notify();
        }
    }

    pub(crate) fn selected_entry(&self) -> Option<&FileEntry> {
        let pane_id = self.workspace.active_pane_id();
        let selected = self.workspace.active_pane().active_tab().selected_path()?;
        if let Some(found) = self
            .listings
            .get(&pane_id)
            .and_then(|l| l.entries.iter().find(|entry| entry.path() == selected))
        {
            return Some(found);
        }
        self.subdir_cache
            .values()
            .find_map(|entries| entries.iter().find(|entry| entry.path() == selected))
    }

    pub(crate) fn drive_for_path(&self, path: &Path) -> Option<&DriveInfo> {
        self.drives
            .iter()
            .find(|drive| path.starts_with(drive.root()))
    }

    pub(crate) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shell = cx.entity().clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let shell_sidebar = shell.clone();
            let shell_right = shell.clone();
            let shell_status = shell.clone();
            let shell_split_h = shell.clone();
            let shell_split_v = shell.clone();
            let shell_hidden = shell.clone();
            let shell_dry_run = shell.clone();
            let dry_run_active = shell.read(cx).dry_run;

            dialog
                .title("Command Palette")
                .child(
                    v_flex()
                        .gap_1()
                        .w_full()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .pb_1()
                                .child("Quick workspace commands"),
                        )
                        .child(DialogClose::new().child(
                            Button::new("cmd-toggle-sidebar")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::PanelLeft)
                                .label("View: Toggle Left Sidebar (Ctrl+B)")
                                .on_click(move |_, _, cx| {
                                    shell_sidebar.update(cx, |this, cx| {
                                        this.workspace.toggle_sidebar();
                                        cx.notify();
                                    });
                                }),
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-toggle-right")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::PanelRight)
                                .label("View: Toggle Right Preview Panel (Ctrl+Alt+B)")
                                .on_click(move |_, _, cx| {
                                    shell_right.update(cx, |this, cx| {
                                        this.workspace.toggle_right_panel();
                                        this.schedule_preview_upgrade(cx);
                                        cx.notify();
                                    });
                                }),
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-toggle-status")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::PanelBottom)
                                .label("View: Toggle Status Bar")
                                .on_click(move |_, _, cx| {
                                    shell_status.update(cx, |this, cx| {
                                        this.workspace.toggle_status_bar();
                                        cx.notify();
                                    });
                                }),
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-toggle-dry-run")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::TriangleAlert)
                                .label(if dry_run_active {
                                    "File Ops: Disable Dry-Run Mode (Real Disk Ops)"
                                } else {
                                    "File Ops: Enable Dry-Run Mode (Simulate Without Disk Writes)"
                                })
                                .on_click(move |_, window, cx| {
                                    shell_dry_run.update(cx, |this, cx| {
                                        this.toggle_dry_run(window, cx);
                                    });
                                }),
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-split-h")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::PanelRight)
                                .label("View: Split Active Pane Horizontally (Ctrl+\\)")
                                .on_click(move |_, _, cx| {
                                    shell_split_h.update(cx, |this, cx| {
                                        let active = this.workspace.active_pane_id();
                                        this.split_pane(active, SplitDirection::Horizontal, cx);
                                    });
                                }),
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-split-v")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::PanelBottom)
                                .label("View: Split Active Pane Vertically (Ctrl+Shift+\\)")
                                .on_click(move |_, _, cx| {
                                    shell_split_v.update(cx, |this, cx| {
                                        let active = this.workspace.active_pane_id();
                                        this.split_pane(active, SplitDirection::Vertical, cx);
                                    });
                                }),
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-toggle-hidden")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::Eye)
                                .label("Files: Toggle Hidden Files (Ctrl+H)")
                                .on_click(move |_, _, cx| {
                                    shell_hidden.update(cx, |this, cx| {
                                        this.set_show_hidden(!this.show_hidden, cx);
                                    });
                                }),
                        )),
                )
                .footer(
                    DialogFooter::new().child(DialogClose::new().child(
                        Button::new("cmd-close").outline().label("Close"),
                    )),
                )
        });
    }

    fn render_split_node(
        &mut self,
        node: &SplitNode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            SplitNode::Leaf(pane_id) => self.render_pane(*pane_id, window, cx).into_any_element(),
            SplitNode::Branch {
                id,
                orientation,
                children,
            } => {
                let id_str = format!("split-branch-{id}-{}", children.len());
                let min_extent = match orientation {
                    SplitDirection::Horizontal => px(220.0),
                    SplitDirection::Vertical => px(70.0),
                };
                let mut group = match orientation {
                    SplitDirection::Horizontal => h_resizable(ElementId::Name(id_str.into())),
                    SplitDirection::Vertical => v_resizable(ElementId::Name(id_str.into())),
                };
                if let Some(state) = self.branch_splits.get(id) {
                    group = group.with_state(state);
                }
                for child in children {
                    group = group.child(
                        resizable_panel()
                            .size_range(min_extent..px(6000.0))
                            .child(self.render_split_node(child, window, cx)),
                    );
                }
                group.into_any_element()
            }
        }
    }

    fn render_workspace_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let root_clone = self.workspace.split_root().clone();
        let panes_area = self.render_split_node(&root_clone, window, cx);

        let left_visible = self.workspace.sidebar_visible();
        let right_visible = self.workspace.right_panel_visible();

        let left_child: AnyElement = if left_visible {
            self.render_sidebar(cx).into_any_element()
        } else {
            div().into_any_element()
        };
        let right_child: AnyElement = if right_visible {
            self.refresh_right_panel_metadata(cx);
            self.render_right_panel(cx).into_any_element()
        } else {
            div().into_any_element()
        };

        h_resizable("shell-split")
            .with_state(&self.shell_split)
            .child(
                resizable_panel()
                    .visible(left_visible)
                    .fixed()
                    .size(px(166.0))
                    .size_range(px(120.0)..px(420.0))
                    .child(left_child),
            )
            .child(
                resizable_panel()
                    .size_range(px(260.0)..px(6000.0))
                    .child(panes_area),
            )
            .child(
                resizable_panel()
                    .visible(right_visible)
                    .fixed()
                    .size(px(300.0))
                    .size_range(px(240.0)..px(520.0))
                    .child(right_child),
            )
            .into_any_element()
    }
}

impl Focusable for ExplorerShell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ExplorerShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status_bar_visible = self.workspace.status_bar_visible();
        let left_sidebar_visible = self.workspace.left_sidebar_visible();

        v_flex()
            .id("explorer-shell")
            .key_context("ExplorerList")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_modifiers_changed(|_, window, cx| {
                if cx.has_active_drag() {
                    window.refresh();
                }
            })
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.marquee.is_some() {
                    this.update_marquee(ev.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.marquee.is_some() {
                        this.finish_marquee(cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.marquee.is_some() {
                        this.finish_marquee(cx);
                    }
                }),
            )
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if this.inline_rename.is_none() {
                    return;
                }
                let mods = ev.keystroke.modifiers;
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.cancel_inline_rename(window, cx);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.commit_inline_rename(None, window, cx);
                    }
                    "up" if !mods.control && !mods.alt => {
                        cx.stop_propagation();
                        window.prevent_default();
                        if let Some(rename) = &this.inline_rename {
                            rename.editor.move_cursor_start(cx);
                        }
                    }
                    "down" if !mods.control && !mods.alt => {
                        cx.stop_propagation();
                        window.prevent_default();
                        if let Some(rename) = &this.inline_rename {
                            rename.editor.move_cursor_end(cx);
                        }
                    }
                    _ => {}
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.workspace.toggle_left_sidebar();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerQuickAccess, _, cx| {
                this.workspace.toggle_explorer_quick_access();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerThisPc, _, cx| {
                this.workspace.toggle_explorer_this_pc();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SortByName, _, cx| {
                this.set_sort_field(SortField::Name, cx);
            }))
            .on_action(cx.listener(|this, _: &SortByModified, _, cx| {
                this.set_sort_field(SortField::Modified, cx);
            }))
            .on_action(cx.listener(|this, _: &SortByCreated, _, cx| {
                this.set_sort_field(SortField::Created, cx);
            }))
            .on_action(cx.listener(|this, _: &SortByType, _, cx| {
                this.set_sort_field(SortField::Type, cx);
            }))
            .on_action(cx.listener(|this, _: &SortBySize, _, cx| {
                this.set_sort_field(SortField::Size, cx);
            }))
            .on_action(cx.listener(|this, _: &SortAscending, _, cx| {
                this.set_sort_order(SortOrder::Asc, cx);
            }))
            .on_action(cx.listener(|this, _: &SortDescending, _, cx| {
                this.set_sort_order(SortOrder::Desc, cx);
            }))
            .on_action(cx.listener(|this, _: &GroupByNone, _, cx| {
                this.set_group_by(GroupBy::None, cx);
            }))
            .on_action(cx.listener(|this, _: &GroupByName, _, cx| {
                this.set_group_by(GroupBy::Name, cx);
            }))
            .on_action(cx.listener(|this, _: &GroupByModified, _, cx| {
                this.set_group_by(GroupBy::Modified, cx);
            }))
            .on_action(cx.listener(|this, _: &GroupByCreated, _, cx| {
                this.set_group_by(GroupBy::Created, cx);
            }))
            .on_action(cx.listener(|this, _: &GroupByType, _, cx| {
                this.set_group_by(GroupBy::Type, cx);
            }))
            .on_action(cx.listener(|this, _: &GroupBySize, _, cx| {
                this.set_group_by(GroupBy::Size, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleRightPanel, _, cx| {
                this.workspace.toggle_right_panel();
                this.schedule_preview_upgrade(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleStatusBar, _, cx| {
                this.workspace.toggle_status_bar();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleTabBar, _, cx| {
                this.workspace.toggle_tab_bar();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &TogglePathBar, _, cx| {
                this.workspace.toggle_path_bar();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ViewAsPictures, window, cx| {
                this.set_view_mode(ViewMode::Pictures, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewAsLargeIcons, window, cx| {
                this.set_view_mode(ViewMode::LargeIcons, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewAsIcons, window, cx| {
                this.set_view_mode(ViewMode::Icons, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewAsDetails, window, cx| {
                this.set_view_mode(ViewMode::Details, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewAsTreeDetails, window, cx| {
                this.set_view_mode(ViewMode::TreeDetails, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewAsColumns, window, cx| {
                this.set_view_mode(ViewMode::Columns, window, cx);
            }))
            .on_action(cx.listener(|_, _: &CustomizeView, window, cx| {
                window.push_notification("Customize View... is not implemented yet.", cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBottomPanel, _, cx| {
                this.workspace.toggle_status_bar();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleSplitHorizontal, _, cx| {
                let active = this.workspace.active_pane_id();
                this.split_pane(active, SplitDirection::Horizontal, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSplitVertical, _, cx| {
                let active = this.workspace.active_pane_id();
                this.split_pane(active, SplitDirection::Vertical, cx);
            }))
            .on_action(cx.listener(|this, _: &NewWindow, _, cx| {
                let dir = this.active_dir();
                crate::open_explorer_window(Some(dir), this.dry_run, cx);
            }))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                let pane = this.workspace.active_pane_id();
                this.open_new_tab_in(pane, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                let pane = this.workspace.active_pane_id();
                let ix = this.workspace.active_pane().active_tab_index();
                this.close_tab_in(pane, ix, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PrevTab, _, cx| {
                let active = this.workspace.active_pane_id();
                if let Some(pane) = this.workspace.pane_mut(active) {
                    let len = pane.tabs().len();
                    if len > 1 {
                        let next = (pane.active_tab_index() + len - 1) % len;
                        pane.select_tab(next);
                        this.reload_pane_and_watch(active, cx);
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| {
                let active = this.workspace.active_pane_id();
                if let Some(pane) = this.workspace.pane_mut(active) {
                    let len = pane.tabs().len();
                    if len > 1 {
                        let next = (pane.active_tab_index() + 1) % len;
                        pane.select_tab(next);
                        this.reload_pane_and_watch(active, cx);
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &MoveTabToNewWindow, window, cx| {
                let active = this.workspace.active_pane_id();
                let dir = this.active_dir();
                let tab_count = this.workspace.active_pane().tabs().len();
                let tab_idx = this.workspace.active_pane().active_tab_index();
                crate::open_explorer_window(Some(dir), this.dry_run, cx);
                if tab_count > 1 {
                    this.close_tab_in(active, tab_idx, window, cx);
                }
            }))
            .on_action(cx.listener(|_, _: &MergeAllWindows, window, cx| {
                let win_id = window.window_handle().window_id();
                let entity = cx.entity().clone();
                window.defer(cx, move |_, cx| {
                    crate::windows::merge_all_windows_into(win_id, entity, cx);
                });
            }))
            .on_action(cx.listener(|_, _: &BringAllToFront, window, cx| {
                let win_id = window.window_handle().window_id();
                window.defer(cx, move |_, cx| {
                    crate::windows::bring_all_to_front(win_id, cx);
                });
            }))
            .on_action(cx.listener(|_, _: &CycleWindows, window, cx| {
                let win_id = window.window_handle().window_id();
                window.defer(cx, move |_, cx| {
                    crate::windows::cycle_windows(win_id, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| {
                this.go_back(window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoForward, window, cx| {
                this.go_forward(window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoUp, window, cx| {
                if this.inline_rename.is_some() {
                    return;
                }
                this.go_up(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                this.drives = fe_win::list_drives();
                this.reload_all_panes(cx);
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.activate_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCommandPalette, window, cx| {
                this.open_command_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleHiddenFiles, _, cx| {
                this.set_show_hidden(!this.show_hidden, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDotfiles, _, cx| {
                this.set_show_dotfiles(!this.show_dotfiles, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFileExtensions, _, cx| {
                this.set_show_file_extensions(!this.show_file_extensions, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                if let Some(rename) = &this.inline_rename {
                    rename.editor.move_cursor_end(cx);
                    return;
                }
                let pane_id = this.workspace.active_pane_id();
                let mode = this.workspace.active_pane().active_tab().view_mode();
                let step = if matches!(mode, ViewMode::Icons | ViewMode::LargeIcons) {
                    this.grid_columns_for_pane(pane_id, mode) as isize
                } else {
                    1
                };
                this.move_selection(step, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                if let Some(rename) = &this.inline_rename {
                    rename.editor.move_cursor_start(cx);
                    return;
                }
                let pane_id = this.workspace.active_pane_id();
                let mode = this.workspace.active_pane().active_tab().view_mode();
                let step = if matches!(mode, ViewMode::Icons | ViewMode::LargeIcons) {
                    -(this.grid_columns_for_pane(pane_id, mode) as isize)
                } else {
                    -1
                };
                this.move_selection(step, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| {
                if this.inline_rename.is_some() {
                    return;
                }
                this.move_selection(1, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| {
                if this.inline_rename.is_some() {
                    return;
                }
                this.move_selection(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| {
                if this.inline_rename.is_some() {
                    return;
                }
                this.jump_selection(false, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
                if this.inline_rename.is_some() {
                    return;
                }
                this.jump_selection(true, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSelected, window, cx| {
                if this.inline_rename.is_some() {
                    return;
                }
                this.open_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                if this.inline_rename.is_some() {
                    return;
                }
                let pane_id = this.workspace.active_pane_id();
                let paths = this.visible_entry_paths(pane_id);
                if let Some(pane) = this.workspace.pane_mut(pane_id) {
                    pane.active_tab_mut().select_all(&paths);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ClearSelection, window, cx| {
                if this.inline_rename.is_some() {
                    this.cancel_inline_rename(window, cx);
                    return;
                }
                let pane_id = this.workspace.active_pane_id();
                if let Some(pane) = this.workspace.pane_mut(pane_id) {
                    pane.active_tab_mut().clear_selection();
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &InvertSelection, _, cx| {
                this.invert_selection(cx);
            }))
            .on_action(cx.listener(|this, _: &CutSelection, window, cx| {
                this.cut_selection(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CopySelection, window, cx| {
                this.copy_selection(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PasteItems, window, cx| {
                this.paste_items(window, cx);
            }))
            .on_action(cx.listener(|this, _: &DeleteSelection, window, cx| {
                this.request_delete(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PermanentDeleteSelection, window, cx| {
                this.request_delete(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &UndoAction, window, cx| {
                this.undo_last_op(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RedoAction, window, cx| {
                this.redo_last_op(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RenameSelection, window, cx| {
                this.start_rename(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RenameNext, window, cx| {
                if this.inline_rename.is_some() {
                    this.commit_inline_rename(Some(1), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RenamePrev, window, cx| {
                if this.inline_rename.is_some() {
                    this.commit_inline_rename(Some(-1), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| {
                this.prompt_new_folder(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewEmptyFile, window, cx| {
                this.prompt_new_empty_file(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewFolderFromSelection, window, cx| {
                this.prompt_new_folder_from_selection(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowProperties, _, _| {
                this.show_properties();
            }))
            .on_action(cx.listener(|this, _: &CopyAsPath, window, cx| {
                this.copy_selection_as_path(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CreateShortcut, window, cx| {
                this.create_shortcut_for_selection(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenInTerminal, window, cx| {
                this.open_active_in_terminal(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDryRun, window, cx| {
                this.toggle_dry_run(window, cx);
            }))
            .child(self.render_title_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(left_sidebar_visible, |this| {
                        this.child(self.render_activity_bar(cx))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_workspace_body(window, cx)),
                    ),
            )
            .when(status_bar_visible, |this| {
                this.child(self.render_status_bar(cx))
            })
            .when_some(
                self.context_menu
                    .as_ref()
                    .map(|(menu, pos, _)| (menu.clone(), *pos)),
                |this, (menu, pos)| {
                    this.child(
                        deferred(
                            anchored()
                                .position(pos)
                                .anchor(Anchor::TopLeft)
                                .snap_to_window_with_margin(Edges::all(px(6.0)))
                                .child(
                                    div()
                                        .id("fe-context-menu-host")
                                        .occlude()
                                        .child(menu),
                                ),
                        )
                        .with_priority(10),
                    )
                },
            )
    }
}
