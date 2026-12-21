use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel as channel;
use fe_core::{
    DEFAULT_BUDGET_BYTES, DisplayRow, DriveInfo, FileEntry, GroupBy, HomeLayout, HomeWidgetId,
    HomeWidgetSource, NameFilter, PaneId, QuickAccessItem, SortField, SortOrder, SplitDirection,
    SplitNode, StatusBarStyle, ThumbLru, UndoStack, ViewMode, VirtualLocation, WorkspaceState,
    attrs, build_display_rows, expand_tree_rows, sort_entries,
};
use fe_win::{BgraImage, DirWatch, IconPool, ImageKind};
use gpui_kit::component::{
    ActiveTheme, IconName, WindowExt,
    button::{Button, ButtonVariants as _},
    dialog::{DialogClose, DialogFooter},
    input::{InputEvent, InputState},
    menu::PopupMenu,
    resizable::{
        HandleEdge, ResizableState, h_resizable, resizable_panel, resize_handle, v_resizable,
    },
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::{
    BringAllToFront, ClearSelection, CloseTab, CopyAsPath, CopySelection, CreateShortcut,
    CustomizeView, CutSelection, CycleWindows, DeleteSelection, ExtendFirst, ExtendLast,
    ExtendLeft, ExtendNext, ExtendPageDown, ExtendPageUp, ExtendPrev, ExtendRight,
    FocusAddressBar, FocusFirst, FocusLast, FocusLeft, FocusNext, FocusPageDown, FocusPageUp,
    FocusPrev, FocusRight, FocusSearch, GoBack, GoForward, GoUp, GroupByCreated, GroupByModified,
    GroupByName, GroupByNone, GroupBySize, GroupByType, InvertSelection, MergeAllWindows,
    MoveTabToNewWindow, NewEmptyFile, NewFolder, NewFolderFromSelection, NewTab, NewWindow,
    NextTab, OpenCommandPalette, OpenInTerminal, OpenSelected, PasteItems,
    PermanentDeleteSelection, PrevTab, RedoAction, Refresh, RenameNext, RenamePrev,
    RenameSelection, SelectAll, SelectFirst, SelectLast, SelectLeft, SelectNext, SelectPageDown,
    SelectPageUp, SelectPrev, SelectRight, ShowProperties, SortAscending, SortByCreated,
    SortByModified, SortByName, SortBySize, SortByType, SortDescending, ToggleBottomPanel,
    ToggleDotfiles, ToggleDryRun, ToggleExplorerFavorites, ToggleExplorerFrequent,
    ToggleExplorerHome, ToggleExplorerQuickAccess, ToggleExplorerRecent, ToggleExplorerRecycleBin,
    ToggleExplorerThisPc,
    ToggleFileExtensions, ToggleFocusedSelection, ToggleHiddenFiles, TogglePathBar,
    ToggleRightPanel, ToggleSidebar, ToggleSplitHorizontal, ToggleSplitVertical, ToggleStatusBar,
    ToggleTabBar, UndoAction, ViewAsColumns, ViewAsDetails, ViewAsIcons, ViewAsLargeIcons,
    ViewAsPictures, ViewAsTreeDetails,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavDir {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionNavMode {
    Replace,
    Extend,
    FocusOnly,
}

#[derive(Clone, Copy, Debug)]
enum WakeEvent {
    IconsReady,
    DirChanged(PaneId),
}

enum ListStreamMsg {
    Batch(Vec<FileEntry>),
    RecycleMeta(HashMap<PathBuf, fe_win::RecycleItem>),
    Done(anyhow::Result<bool>),
}

pub(crate) const SIDEBAR_RAIL_WIDTH: f32 = 44.0;
pub(crate) const SIDEBAR_MIN_WIDTH: f32 = 166.0;
pub(crate) const SIDEBAR_MAX_WIDTH: f32 = 420.0;
const SIDEBAR_COLLAPSE_THRESHOLD: f32 = 75.0;
const SIDEBAR_EXPAND_THRESHOLD: f32 = 88.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum HomeMode {
    Dashboard,
    #[default]
    QuickAccess,
    UserLocation,
}

#[derive(Clone, Debug)]
pub(crate) struct DraggedQuickAccessItem {
    pub(crate) index: usize,
    pub(crate) name: String,
}

pub(crate) struct QuickAccessDragPreview {
    name: String,
}

impl QuickAccessDragPreview {
    pub(crate) fn new(name: String) -> Self {
        Self { name }
    }
}

impl Render for QuickAccessDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_md()
            .text_size(px(12.0))
            .text_color(cx.theme().popover_foreground)
            .child(self.name.clone())
    }
}

#[derive(Clone)]
struct SidebarResizeDrag;

impl Render for SidebarResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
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
    pub(crate) favorites_paths: HashSet<String>,
    pub(crate) home_layout: HomeLayout,
    pub(crate) home_editing: bool,
    pub(crate) custom_home_dir: Option<PathBuf>,
    pub(crate) home_mode: HomeMode,
    pub(crate) home_widget_entries: HashMap<PathBuf, Vec<FileEntry>>,
    pub(crate) home_widget_loading: HashSet<PathBuf>,
    pub(crate) home_widget_scroll: HashMap<HomeWidgetId, usize>,
    pub(crate) home_resize: Option<crate::home::HomeWidgetResizeDrag>,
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
    pub(crate) cut_clipboard_seq: Option<u32>,
    pub(crate) dry_run: bool,
    pub(crate) dry_run_clipboard: Option<(Vec<PathBuf>, fe_win::Transfer)>,
    pub(crate) dry_run_note: Option<String>,
    pub(crate) inline_rename: Option<crate::rename::InlineRename>,
    pub(crate) address_bar: Option<crate::address_bar::AddressBarState>,
    pub(crate) drag_tab_hover: Option<(PaneId, usize, Task<()>)>,
    pub(crate) drag_folder_hover: Option<(PaneId, PathBuf, Task<()>)>,
    pub(crate) auto_scroll_state: Option<(PaneId, Rc<Cell<f32>>, Task<()>)>,
    pub(crate) dragging_tab: Option<(PaneId, u64, Point<Pixels>, bool)>,
    pub(crate) tab_drop_indicator: Option<(PaneId, usize)>,
    pub(crate) marquee: Option<crate::dnd::MarqueeState>,
    pub(crate) pane_body_bounds: HashMap<PaneId, Rc<Cell<Bounds<Pixels>>>>,
    pub(crate) pane_tab_bar_bounds: HashMap<PaneId, Rc<Cell<Bounds<Pixels>>>>,
    pub(crate) pane_tab_bounds: HashMap<PaneId, Rc<RefCell<Vec<(usize, Bounds<Pixels>)>>>>,
    pub(crate) pane_item_bounds: HashMap<PaneId, Rc<RefCell<Vec<(PathBuf, Bounds<Pixels>)>>>>,
    pub(crate) context_menu: Option<(Entity<PopupMenu>, Point<Pixels>, Subscription)>,
    pub(crate) open_icon_cache: HashMap<String, Option<Arc<RenderImage>>>,
    pub(crate) open_with_cache: HashMap<String, Vec<crate::context_menu::CachedOpenWithApp>>,
    pub(crate) recycle_items: HashMap<PathBuf, fe_win::RecycleItem>,
    pub(crate) right_panel: crate::right_panel::RightPanelState,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) search_input: Entity<InputState>,
    pub(crate) search_popup: crate::search_popup::SearchPopupState,
    pub(crate) shell_split: Entity<ResizableState>,
    pub(crate) branch_splits: HashMap<u64, Entity<ResizableState>>,
    pub(crate) sidebar_width: f32,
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
        // Real filesystem folders (not drive roots, virtual locations, or archive virtual dirs)
        // can show Windows' native folder-with-contents thumbnail when `prefer_thumb` is set.
        let path = entry.path();
        if prefer_thumb
            && !entry.is_cloud_placeholder()
            && path.parent().is_some()
            && VirtualLocation::from_path(path).is_none()
            && crate::archive_view::split(path).is_none()
        {
            return (
                format!("dirthumb:{}@{size}", path.to_string_lossy()),
                ImageKind::Thumbnail,
            );
        }
        // In Windows, folders with READONLY or SYSTEM attributes can define a custom icon
        // via desktop.ini (Desktop, Downloads, Documents, Contacts, etc.), so cache them
        // per-path rather than sharing the generic plain-folder cache slot.
        if (entry.attrs_value() & (attrs::READONLY | attrs::SYSTEM)) != 0 {
            return (
                format!("dir:{}@{size}", path.to_string_lossy()),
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
        let start_dir = initial_dir.unwrap_or_else(|| VirtualLocation::QuickAccess.path());
        let workspace = WorkspaceState::new(start_dir);
        let initial_pane = workspace.active_pane_id();
        let drives = fe_win::list_drives();
        let quick_access = fe_win::fallback_quick_access_items();
        let focus_handle = cx.focus_handle();

        let (wake_tx, wake_rx) = channel::unbounded::<WakeEvent>();
        let icon_wake_tx = wake_tx.clone();
        let icon_pool = IconPool::new(2, move || {
            let _ = icon_wake_tx.try_send(WakeEvent::IconsReady);
        });

        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search files & folders… (*, ext:png, re:...)")
        });

        let shell_split = cx.new(|_| ResizableState::default());

        let search_sub = cx.subscribe_in(&search_input, window, |this, state, event, window, cx| {
            match event {
                InputEvent::Change => {
                    let val = state.read(cx).value().to_string();
                    this.update_search_query(val, cx);
                }
                InputEvent::PressEnter { .. } => {
                    if this.search_popup.open && this.search_popup.total_count() > 0 {
                        if let Some(item) = this
                            .search_popup
                            .item_at(this.search_popup.selected_index)
                            .cloned()
                        {
                            this.activate_search_result(item.path, item.is_dir, window, cx);
                            return;
                        }
                    }
                    let raw = state.read(cx).value().trim().to_string();
                    if !raw.is_empty() {
                        let target = PathBuf::from(&raw);
                        if target.is_dir() {
                            let pane = this.workspace.active_pane_id();
                            this.close_search_popup(true, window, cx);
                            this.navigate_pane(pane, target, window, cx);
                            return;
                        }
                    }
                    this.close_search_popup(false, window, cx);
                }
                InputEvent::Blur => {
                    this.search_popup.cancel_scan();
                    this.search_popup.open = false;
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
                            shell.refresh_open_subdirs(pane_id, cx);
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
            favorites_paths: HashSet::new(),
            home_layout: HomeLayout::default(),
            home_editing: false,
            custom_home_dir: None,
            home_mode: HomeMode::QuickAccess,
            home_widget_entries: HashMap::new(),
            home_widget_loading: HashSet::new(),
            home_widget_scroll: HashMap::new(),
            home_resize: None,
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
            preview_width: Rc::new(Cell::new(274.0)),
            show_hidden: false,
            show_dotfiles: false,
            show_file_extensions: true,
            filter_query: String::new(),
            search_editing: false,
            undo_stack: UndoStack::default(),
            cut_paths: HashSet::new(),
            cut_clipboard_seq: None,
            dry_run,
            dry_run_clipboard: None,
            dry_run_note: dry_run.then(|| "Simulation active — no disk changes".to_string()),
            inline_rename: None,
            address_bar: None,
            drag_tab_hover: None,
            drag_folder_hover: None,
            auto_scroll_state: None,
            dragging_tab: None,
            tab_drop_indicator: None,
            marquee: None,
            pane_body_bounds: HashMap::new(),
            pane_tab_bar_bounds: HashMap::new(),
            pane_tab_bounds: HashMap::new(),
            pane_item_bounds: HashMap::new(),
            context_menu: None,
            open_icon_cache: HashMap::new(),
            open_with_cache: HashMap::new(),
            recycle_items: HashMap::new(),
            right_panel: crate::right_panel::RightPanelState::default(),
            focus_handle,
            search_input,
            search_popup: crate::search_popup::SearchPopupState::default(),
            shell_split,
            branch_splits: HashMap::new(),
            sidebar_width: SIDEBAR_MIN_WIDTH,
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
        shell.refresh_quick_access(cx);
        shell.refresh_favorites(cx);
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
        let existing = self.search_input.read(cx).value().to_string();
        self.search_input.update(cx, |input, cx| {
            input.focus(window, cx);
            let len = input.value().len();
            if len > 0 {
                input.set_selected_range(0..len, cx);
            }
        });
        if !existing.trim().is_empty() {
            if self.search_popup.query == existing && self.search_popup.total_count() > 0 {
                self.search_popup.open = true;
                cx.notify();
            } else {
                self.update_search_query(existing, cx);
            }
        } else {
            cx.notify();
        }
    }

    fn install_watch(&mut self, pane_id: PaneId) {
        self.watches.remove(&pane_id);
        let Some(pane) = self.workspace.pane(pane_id) else {
            return;
        };
        let dir = pane.active_tab().path().to_path_buf();
        if VirtualLocation::from_path(&dir).is_some() {
            return;
        }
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

        if VirtualLocation::from_path(&dir) == Some(VirtualLocation::Home) {
            let entry = self.listings.entry(pane_id).or_default();
            entry.entries.clear();
            entry.loading = false;
            entry.error = None;
            self.ensure_all_home_widgets_loaded(cx);
            cx.notify();
            return;
        }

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
            if let Some(virt) = VirtualLocation::from_path(&dir) {
                if virt == VirtualLocation::RecycleBin {
                    match fe_win::recycle::list_entries() {
                        Ok((entries, meta)) => {
                            let _ = tx.send(ListStreamMsg::RecycleMeta(meta));
                            let _ = tx.send(ListStreamMsg::Batch(entries));
                            let _ = tx.send(ListStreamMsg::Done(Ok(true)));
                        }
                        Err(err) => {
                            let _ = tx.send(ListStreamMsg::Done(Err(err)));
                        }
                    }
                    return;
                }
                match fe_win::list_virtual_location(virt) {
                    Ok(entries) => {
                        let _ = tx.send(ListStreamMsg::Batch(entries));
                        let _ = tx.send(ListStreamMsg::Done(Ok(true)));
                    }
                    Err(err) => {
                        let _ = tx.send(ListStreamMsg::Done(Err(err)));
                    }
                }
                return;
            }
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
                    ListStreamMsg::RecycleMeta(meta) => {
                        let _ = this.update(cx, |shell, _| {
                            shell.recycle_items = meta;
                        });
                    }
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

    pub(crate) fn effective_home_path(&self) -> PathBuf {
        match self.home_mode {
            HomeMode::Dashboard => VirtualLocation::Home.path(),
            HomeMode::QuickAccess => VirtualLocation::QuickAccess.path(),
            HomeMode::UserLocation => self
                .custom_home_dir
                .clone()
                .unwrap_or_else(|| VirtualLocation::Home.path()),
        }
    }

    pub(crate) fn set_custom_home_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if VirtualLocation::from_path(&dir) == Some(VirtualLocation::Home) {
            return;
        }
        self.custom_home_dir = Some(dir);
        self.home_mode = HomeMode::UserLocation;
        cx.notify();
    }

    pub(crate) fn set_home_mode(
        &mut self,
        mode: HomeMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if mode == HomeMode::UserLocation && self.custom_home_dir.is_none() {
            return;
        }
        self.home_mode = mode;
        let target = self.effective_home_path();
        let pane = self.workspace.active_pane_id();
        self.navigate_pane(pane, target, window, cx);
    }

    pub(crate) fn ensure_all_home_widgets_loaded(&mut self, cx: &mut Context<Self>) {
        let sources: Vec<HomeWidgetSource> = self
            .home_layout
            .widgets()
            .iter()
            .map(|w| w.source.clone())
            .collect();
        for source in sources {
            self.ensure_home_widget_loaded(&source, cx);
        }
    }

    pub(crate) fn refresh_home_widgets(&mut self, cx: &mut Context<Self>) {
        self.home_widget_entries.clear();
        self.home_widget_loading.clear();
        self.ensure_all_home_widgets_loaded(cx);
    }

    pub(crate) fn ensure_home_widget_loaded(
        &mut self,
        source: &HomeWidgetSource,
        cx: &mut Context<Self>,
    ) {
        let Some(key_path) = source.open_path() else {
            return;
        };
        if self.home_widget_entries.contains_key(&key_path)
            || self.home_widget_loading.contains(&key_path)
        {
            return;
        }
        self.home_widget_loading.insert(key_path.clone());
        let show_hidden = self.show_hidden;
        let show_dotfiles = self.show_dotfiles;
        let source_bg = source.clone();
        let key_for_update = key_path.clone();

        cx.spawn(async move |this, cx| {
            let entries = cx
                .background_spawn(async move {
                    match source_bg {
                        HomeWidgetSource::Favorites => {
                            fe_win::list_virtual_location(VirtualLocation::Favorites)
                                .unwrap_or_default()
                        }
                        HomeWidgetSource::Recent => {
                            fe_win::list_virtual_location(VirtualLocation::Recent)
                                .unwrap_or_default()
                        }
                        HomeWidgetSource::Frequent => {
                            fe_win::list_virtual_location(VirtualLocation::Frequent)
                                .unwrap_or_default()
                        }
                        HomeWidgetSource::Folder(dir) => fe_win::list_directory(
                            &dir,
                            SortField::Name,
                            SortOrder::Asc,
                            show_hidden,
                            show_dotfiles,
                        )
                        .unwrap_or_default(),
                        HomeWidgetSource::QuickAccess | HomeWidgetSource::ThisPc => Vec::new(),
                    }
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.home_widget_loading.remove(&key_for_update);
                shell.home_widget_entries.insert(key_for_update, entries);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn reload_all_panes(&mut self, cx: &mut Context<Self>) {
        let mut active_subdirs: HashSet<PathBuf> = HashSet::new();
        for pane_id in self.workspace.pane_ids() {
            if let Some(pane) = self.workspace.pane(pane_id) {
                let tab = pane.active_tab();
                active_subdirs.extend(tab.expanded_dirs().iter().cloned());
                active_subdirs.extend(tab.column_chain().iter().cloned());
            }
        }
        self.subdir_cache.retain(|p, _| active_subdirs.contains(p));
        self.subdir_loading.retain(|p| active_subdirs.contains(p));
        self._subdir_tasks.retain(|p, _| active_subdirs.contains(p));

        for pane_id in self.workspace.pane_ids() {
            self.reload_pane_and_watch(pane_id, cx);
            self.refresh_open_subdirs(pane_id, cx);
        }
    }

    /// Select newly pasted or dropped items in any pane currently showing `dest_dir`
    /// (matching Windows File Explorer's default post-paste/drop behavior).
    pub(crate) fn select_paths_in_dir(
        &mut self,
        dest_dir: &Path,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let primary = paths.first().cloned();
        let set: HashSet<PathBuf> = paths.into_iter().collect();
        let mut changed = false;
        for pane_id in self.workspace.pane_ids() {
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                let matches_pane = tab.path() == dest_dir
                    || (tab.view_mode() == ViewMode::Columns
                        && tab.column_chain().iter().any(|p| p == dest_dir))
                    || (tab.view_mode() == ViewMode::TreeDetails
                        && tab.expanded_dirs().contains(dest_dir));
                if matches_pane {
                    tab.set_selected_paths(set.clone(), primary.clone());
                    changed = true;
                }
            }
        }
        if changed {
            self.schedule_preview_upgrade(cx);
            cx.notify();
        }
    }

    pub(crate) fn refresh_open_subdirs(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = self
            .workspace
            .pane(pane_id)
            .map(|pane| {
                let tab = pane.active_tab();
                let mut seen: HashSet<PathBuf> = HashSet::new();
                let mut out = Vec::new();
                for p in tab
                    .expanded_dirs()
                    .iter()
                    .chain(tab.column_chain().iter())
                {
                    if seen.insert(p.clone()) {
                        out.push(p.clone());
                    }
                }
                out
            })
            .unwrap_or_default();
        for dir in dirs {
            self.load_subdir(pane_id, dir, true, cx);
        }
    }

    pub(crate) fn ensure_subdir_loaded(
        &mut self,
        pane_id: PaneId,
        dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.load_subdir(pane_id, dir, false, cx);
    }

    fn load_subdir(
        &mut self,
        pane_id: PaneId,
        dir: PathBuf,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if !force && (self.subdir_cache.contains_key(&dir) || self.subdir_loading.contains(&dir)) {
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
        if !force {
            cx.notify();
        }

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
                        if !dir_for_task.exists()
                            && crate::archive_view::split(&dir_for_task).is_none()
                        {
                            shell.subdir_cache.remove(&dir_for_task);
                            for pid in shell.workspace.pane_ids() {
                                if let Some(pane) = shell.workspace.pane_mut(pid) {
                                    pane.active_tab_mut().prune_subdir(&dir_for_task);
                                }
                            }
                        } else {
                            shell.subdir_cache.entry(dir_for_task).or_default();
                        }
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
        }
        cx.notify();
    }

    pub(crate) fn select_column_entry(
        &mut self,
        pane_id: PaneId,
        column_index: usize,
        path: PathBuf,
        is_dir: bool,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);

        // Ctrl+click toggles selection without collapsing open columns.
        if modifiers.control || modifiers.platform {
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                tab.set_active_column(column_index);
                tab.toggle_select(path);
            }
            self.schedule_preview_upgrade(cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }

        // Shift+click range-selects within this column without collapsing open columns.
        if modifiers.shift {
            let ordered = self.column_entry_paths(pane_id, column_index);
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                tab.set_active_column(column_index);
                tab.select_range(&ordered, &path);
            }
            self.schedule_preview_upgrade(cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }

        let prev_len = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().column_chain().len())
            .unwrap_or(0);

        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            let tab = pane.active_tab_mut();
            tab.set_selected_path(Some(path.clone()));
            tab.set_active_column(column_index);
            // Only clicking a folder changes/collapses open columns; clicking a file keeps
            // existing open columns intact.
            if is_dir {
                tab.set_column_selection(column_index, Some(path.clone()));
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

        window.focus(&self.focus_handle, cx);
        if is_dir {
            self.ensure_subdir_loaded(pane_id, path, cx);
        }
        self.schedule_preview_upgrade(cx);
        cx.notify();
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

    pub(crate) fn open_new_tab_in_background(
        &mut self,
        pane_id: PaneId,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.workspace.open_new_tab_in_background(pane_id, path);
        cx.notify();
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
                .split_pane_at_background(reference, direction, before, initial_path)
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
        let is_media = fe_win::is_image_ext(entry.extension())
            || fe_win::is_video_ext(entry.extension())
            || fe_win::is_audio_ext(entry.extension());
        let thumb_req = if is_media { 384 } else { 256 };
        let (preview_key, preview_kind) =
            image_cache_key(&entry, thumb_req, is_media || entry.is_dir());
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

    fn find_entry_in_pane(&self, pane_id: PaneId, path: &Path) -> Option<FileEntry> {
        if let Some(listing) = self.listings.get(&pane_id) {
            if let Some(e) = listing.entries.iter().find(|e| e.path() == path) {
                return Some(e.clone());
            }
        }
        for entries in self.subdir_cache.values() {
            if let Some(e) = entries.iter().find(|e| e.path() == path) {
                return Some(e.clone());
            }
        }
        None
    }

    fn display_rows_for_pane(&self, pane_id: PaneId) -> Vec<DisplayRow> {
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
            return Vec::new();
        };
        let tab = pane.active_tab();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let rows = build_display_rows(
            &filtered,
            tab.group_by(),
            tab.sort_order(),
            now_ms,
            tab.collapsed_groups(),
        );
        if tab.view_mode() == ViewMode::TreeDetails {
            expand_tree_rows(rows, tab.expanded_dirs(), &self.subdir_cache)
        } else {
            rows
        }
    }

    fn column_display_rows(&self, pane_id: PaneId, col_ix: usize) -> Vec<DisplayRow> {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return Vec::new();
        };
        let tab = pane.active_tab();
        let entries: Vec<FileEntry> = if col_ix == 0 {
            let name_filter = NameFilter::parse(&self.filter_query);
            self.listings
                .get(&pane_id)
                .map(|l| {
                    l.entries
                        .iter()
                        .filter(|e| name_filter.is_empty() || name_filter.matches(e))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        } else if let Some(dir) = tab.column_chain().get(col_ix - 1) {
            self.subdir_cache.get(dir).cloned().unwrap_or_default()
        } else {
            Vec::new()
        };
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        build_display_rows(
            &entries,
            tab.group_by(),
            tab.sort_order(),
            now_ms,
            tab.collapsed_groups(),
        )
    }

    pub(crate) fn column_entry_paths(&self, pane_id: PaneId, col_ix: usize) -> Vec<PathBuf> {
        self.column_display_rows(pane_id, col_ix)
            .into_iter()
            .filter_map(|row| match row {
                DisplayRow::Entry { entry: e, .. } => Some(e.path().to_path_buf()),
                DisplayRow::GroupHeader { .. } => None,
            })
            .collect()
    }

    pub(crate) fn active_column_for_pane(&self, pane_id: PaneId) -> usize {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return 0;
        };
        let tab = pane.active_tab();
        let col_count = tab.column_chain().len() + 1;
        if let Some(cur) = tab.focused_path() {
            for c in (0..col_count).rev() {
                if self
                    .column_entry_paths(pane_id, c)
                    .iter()
                    .any(|p| p.as_path() == cur)
                {
                    return c;
                }
            }
        }
        tab.active_column().min(tab.column_chain().len())
    }

    fn build_photo_layout_for_pane(&self, pane_id: PaneId) -> crate::photos::PhotoLayout {
        use crate::photos::{PhotoLayout, PhotoSection, TARGET_ROW_H};
        let display_rows = self.display_rows_for_pane(pane_id);
        let pane_w = self
            .pane_widths
            .get(&pane_id)
            .map(|c| c.get())
            .unwrap_or(1024.0);
        let inner_w = (pane_w - 24.0).max(200.0);
        let mut sections: Vec<PhotoSection> = Vec::new();
        for row in display_rows {
            match row {
                DisplayRow::GroupHeader {
                    key,
                    label,
                    count,
                    collapsed,
                } => {
                    sections.push(PhotoSection {
                        header: Some((key, label, count, collapsed)),
                        items: Vec::new(),
                    });
                }
                DisplayRow::Entry { entry, .. } => {
                    if let Some(sec) = sections.last_mut() {
                        sec.items.push(entry);
                    } else {
                        sections.push(PhotoSection {
                            header: None,
                            items: vec![entry],
                        });
                    }
                }
            }
        }
        let aspects_ref = &self.photo_aspects;
        PhotoLayout::build(sections, inner_w, TARGET_ROW_H, |entry| {
            aspects_ref.get(entry.path()).copied().unwrap_or(1.0)
        })
    }

    /// Build the exact grouped tile rows and 4px unit offsets for `Icons` / `LargeIcons` view
    /// so vertical navigation and `scroll_to_item` match `views.rs` pixel-for-pixel.
    fn grid_tile_rows_for_pane(
        &self,
        pane_id: PaneId,
        mode: ViewMode,
    ) -> Vec<(usize, Vec<PathBuf>)> {
        const GRID_UNIT: f32 = 4.0;
        let icon_px: f32 = if mode == ViewMode::LargeIcons {
            96.0
        } else {
            48.0
        };
        let header_units: usize = 9;
        let tile_row_units: usize = (((icon_px + 54.0) / GRID_UNIT).ceil() as usize).max(16);
        let cols = self.grid_columns_for_pane(pane_id, mode);
        let display_rows = self.display_rows_for_pane(pane_id);

        let mut out: Vec<(usize, Vec<PathBuf>)> = Vec::new();
        let mut total_units = 0usize;
        let mut chunk: Vec<PathBuf> = Vec::with_capacity(cols);
        for row in display_rows {
            match row {
                DisplayRow::GroupHeader { .. } => {
                    if !chunk.is_empty() {
                        out.push((total_units, std::mem::take(&mut chunk)));
                        total_units += tile_row_units;
                    }
                    total_units += header_units;
                }
                DisplayRow::Entry { entry, .. } => {
                    chunk.push(entry.path().to_path_buf());
                    if chunk.len() == cols {
                        out.push((total_units, std::mem::take(&mut chunk)));
                        total_units += tile_row_units;
                    }
                }
            }
        }
        if !chunk.is_empty() {
            out.push((total_units, chunk));
        }
        out
    }

    pub(crate) fn navigate_selection(
        &mut self,
        dir: NavDir,
        nav_mode: SelectionNavMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const PAGE_STEP: isize = 20;
        let pane_id = self.workspace.active_pane_id();
        let (mode, focused, column_chain, expanded_dirs) = {
            let tab = self.workspace.active_pane().active_tab();
            (
                tab.view_mode(),
                tab.focused_path().map(Path::to_path_buf),
                tab.column_chain().to_vec(),
                tab.expanded_dirs().clone(),
            )
        };

        // Columns view: navigate within the active column; Left/Right traverse columns without
        // collapsing open columns on file moves or Left traversal.
        if mode == ViewMode::Columns {
            let active_col = self.active_column_for_pane(pane_id);

            if nav_mode == SelectionNavMode::Replace && dir == NavDir::Right {
                if let Some(cur) = focused.as_ref() {
                    let is_dir = self
                        .find_entry_in_pane(pane_id, cur)
                        .is_some_and(|e| e.is_dir());
                    if is_dir {
                        if column_chain.get(active_col) != Some(cur) {
                            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                                pane.active_tab_mut()
                                    .set_column_selection(active_col, Some(cur.clone()));
                            }
                            self.ensure_subdir_loaded(pane_id, cur.clone(), cx);
                            self.scroll_miller_to_right(pane_id, window);
                            cx.notify();
                        }
                        let next_col = active_col + 1;
                        let next_rows = self.column_display_rows(pane_id, next_col);
                        if let Some((row_ix, first)) =
                            next_rows.iter().enumerate().find_map(|(i, r)| match r {
                                DisplayRow::Entry { entry, .. } => {
                                    Some((i, entry.path().to_path_buf()))
                                }
                                DisplayRow::GroupHeader { .. } => None,
                            })
                        {
                            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                                let tab = pane.active_tab_mut();
                                tab.set_active_column(next_col);
                                tab.set_selected_path(Some(first));
                            }
                            if let Some(h) = self.col_scroll_handles.get(&(pane_id, next_col)) {
                                h.scroll_to_item(row_ix, ScrollStrategy::Nearest);
                            }
                            self.schedule_preview_upgrade(cx);
                            cx.notify();
                        }
                        return;
                    }
                }
                return;
            }

            if nav_mode == SelectionNavMode::Replace && dir == NavDir::Left {
                if active_col > 0 {
                    let parent_col = active_col - 1;
                    if let Some(parent_path) = column_chain.get(parent_col).cloned() {
                        if let Some(pane) = self.workspace.pane_mut(pane_id) {
                            let tab = pane.active_tab_mut();
                            tab.set_active_column(parent_col);
                            tab.set_selected_path(Some(parent_path.clone()));
                        }
                        let parent_rows = self.column_display_rows(pane_id, parent_col);
                        if let Some(row_ix) = parent_rows.iter().position(|r| match r {
                            DisplayRow::Entry { entry, .. } => entry.path() == parent_path,
                            DisplayRow::GroupHeader { .. } => false,
                        }) {
                            if let Some(h) = self.col_scroll_handles.get(&(pane_id, parent_col)) {
                                h.scroll_to_item(row_ix, ScrollStrategy::Nearest);
                            }
                        }
                        self.schedule_preview_upgrade(cx);
                        cx.notify();
                    }
                }
                return;
            }

            if matches!(dir, NavDir::Left | NavDir::Right) {
                return;
            }

            let col_rows = self.column_display_rows(pane_id, active_col);
            let col_entries: Vec<(usize, PathBuf)> = col_rows
                .iter()
                .enumerate()
                .filter_map(|(i, r)| match r {
                    DisplayRow::Entry { entry, .. } => Some((i, entry.path().to_path_buf())),
                    DisplayRow::GroupHeader { .. } => None,
                })
                .collect();
            if col_entries.is_empty() {
                return;
            }
            let col_paths: Vec<PathBuf> = col_entries.iter().map(|(_, p)| p.clone()).collect();
            let cur_ix = focused
                .as_deref()
                .and_then(|f| col_paths.iter().position(|p| p.as_path() == f));
            let last = col_paths.len() - 1;
            let next_ix = match dir {
                NavDir::Down => cur_ix.map_or(0, |i| (i + 1).min(last)),
                NavDir::Up => cur_ix.map_or(last, |i| i.saturating_sub(1)),
                NavDir::Home => 0,
                NavDir::End => last,
                NavDir::PageDown => cur_ix.map_or(0, |i| (i + PAGE_STEP as usize).min(last)),
                NavDir::PageUp => cur_ix.map_or(last, |i| i.saturating_sub(PAGE_STEP as usize)),
                NavDir::Left | NavDir::Right => return,
            };
            let (scroll_row, target) = col_entries[next_ix].clone();
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                tab.set_active_column(active_col);
                match nav_mode {
                    SelectionNavMode::Replace => tab.set_selected_path(Some(target)),
                    SelectionNavMode::Extend => tab.select_range(&col_paths, &target),
                    SelectionNavMode::FocusOnly => tab.set_focused_path(Some(target)),
                }
            }
            if let Some(h) = self.col_scroll_handles.get(&(pane_id, active_col)) {
                h.scroll_to_item(scroll_row, ScrollStrategy::Nearest);
            }
            if nav_mode != SelectionNavMode::FocusOnly {
                self.schedule_preview_upgrade(cx);
            }
            cx.notify();
            return;
        }

        // Tree Details: rustyfiles navtree semantics for Left/Right.
        if mode == ViewMode::TreeDetails && matches!(dir, NavDir::Left | NavDir::Right) {
            if nav_mode != SelectionNavMode::Replace {
                return;
            }
            let rows = self.display_rows_for_pane(pane_id);
            let cur_row_ix = focused.as_deref().and_then(|f| {
                rows.iter().position(|r| match r {
                    DisplayRow::Entry { entry, .. } => entry.path() == f,
                    DisplayRow::GroupHeader { .. } => false,
                })
            });
            if dir == NavDir::Right {
                let Some(row_ix) = cur_row_ix else {
                    if let Some((i, first)) = rows.iter().enumerate().find_map(|(i, r)| match r {
                        DisplayRow::Entry { entry, .. } => Some((i, entry.path().to_path_buf())),
                        DisplayRow::GroupHeader { .. } => None,
                    }) {
                        if let Some(pane) = self.workspace.pane_mut(pane_id) {
                            pane.active_tab_mut().set_selected_path(Some(first));
                        }
                        if let Some(h) = self.scroll_handles.get(&pane_id) {
                            h.scroll_to_item(i, ScrollStrategy::Nearest);
                        }
                        self.schedule_preview_upgrade(cx);
                        cx.notify();
                    }
                    return;
                };
                if let DisplayRow::Entry { entry, depth } = &rows[row_ix] {
                    let cur_path = entry.path().to_path_buf();
                    let cur_depth = *depth;
                    if entry.is_dir() && !expanded_dirs.contains(&cur_path) {
                        self.toggle_tree_dir(pane_id, cur_path, cx);
                        return;
                    }
                    if expanded_dirs.contains(&cur_path) {
                        if let Some(DisplayRow::Entry {
                            entry: child,
                            depth: child_depth,
                        }) = rows.get(row_ix + 1)
                        {
                            if *child_depth == cur_depth + 1 {
                                let child_path = child.path().to_path_buf();
                                if let Some(pane) = self.workspace.pane_mut(pane_id) {
                                    pane.active_tab_mut().set_selected_path(Some(child_path));
                                }
                                if let Some(h) = self.scroll_handles.get(&pane_id) {
                                    h.scroll_to_item(row_ix + 1, ScrollStrategy::Nearest);
                                }
                                self.schedule_preview_upgrade(cx);
                                cx.notify();
                            }
                        }
                    }
                }
                return;
            }
            // NavDir::Left in TreeDetails: collapse if expanded, else jump to parent row.
            let Some(row_ix) = cur_row_ix else {
                return;
            };
            if let DisplayRow::Entry { entry, depth } = &rows[row_ix] {
                let cur_path = entry.path().to_path_buf();
                let cur_depth = *depth;
                if expanded_dirs.contains(&cur_path) {
                    self.toggle_tree_dir(pane_id, cur_path, cx);
                    return;
                }
                if cur_depth > 0 {
                    if let Some((parent_ix, parent_path)) =
                        rows[..row_ix].iter().enumerate().rev().find_map(|(i, r)| {
                            match r {
                                DisplayRow::Entry {
                                    entry: p,
                                    depth: d,
                                } if *d == cur_depth - 1 => Some((i, p.path().to_path_buf())),
                                _ => None,
                            }
                        })
                    {
                        if let Some(pane) = self.workspace.pane_mut(pane_id) {
                            pane.active_tab_mut().set_selected_path(Some(parent_path));
                        }
                        if let Some(h) = self.scroll_handles.get(&pane_id) {
                            h.scroll_to_item(parent_ix, ScrollStrategy::Nearest);
                        }
                        self.schedule_preview_upgrade(cx);
                        cx.notify();
                    }
                }
            }
            return;
        }

        // Details: Left/Right are no-ops (matching rustyfiles).
        if mode == ViewMode::Details && matches!(dir, NavDir::Left | NavDir::Right) {
            return;
        }

        // Pictures view: rustyfiles PhotoLayout::vertical + exact 4px-unit scrolling.
        if mode == ViewMode::Pictures {
            let layout = self.build_photo_layout_for_pane(pane_id);
            let paths = self.visible_entry_paths(pane_id);
            if paths.is_empty() {
                return;
            }
            let cur_ix = focused
                .as_deref()
                .and_then(|f| paths.iter().position(|p| p.as_path() == f));
            let last = paths.len() - 1;
            let target = match dir {
                NavDir::Home => paths[0].clone(),
                NavDir::End => paths[last].clone(),
                NavDir::Left => paths[cur_ix.map_or(last, |i| i.saturating_sub(1))].clone(),
                NavDir::Right => paths[cur_ix.map_or(0, |i| (i + 1).min(last))].clone(),
                NavDir::Up | NavDir::Down => {
                    let down = dir == NavDir::Down;
                    match focused.as_deref() {
                        Some(cur) => layout
                            .vertical(cur, down)
                            .unwrap_or_else(|| cur.to_path_buf()),
                        None => paths[if down { 0 } else { last }].clone(),
                    }
                }
                NavDir::PageDown => {
                    paths[cur_ix.map_or(0, |i| (i + PAGE_STEP as usize).min(last))].clone()
                }
                NavDir::PageUp => {
                    paths[cur_ix.map_or(last, |i| i.saturating_sub(PAGE_STEP as usize))].clone()
                }
            };
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                match nav_mode {
                    SelectionNavMode::Replace => tab.set_selected_path(Some(target.clone())),
                    SelectionNavMode::Extend => tab.select_range(&paths, &target),
                    SelectionNavMode::FocusOnly => tab.set_focused_path(Some(target.clone())),
                }
            }
            if let (Some(unit), Some(handle)) = (
                layout.unit_of(&target),
                self.grid_scroll_handles.get(&pane_id),
            ) {
                handle.scroll_to_item(unit, ScrollStrategy::Nearest);
            }
            if nav_mode != SelectionNavMode::FocusOnly {
                self.schedule_preview_upgrade(cx);
            }
            cx.notify();
            return;
        }

        // Icons / LargeIcons: rustyfiles grid_vertical across groups + exact 4px-unit scrolling.
        if matches!(mode, ViewMode::Icons | ViewMode::LargeIcons) {
            let tile_rows = self.grid_tile_rows_for_pane(pane_id, mode);
            let paths: Vec<PathBuf> = tile_rows
                .iter()
                .flat_map(|(_, row)| row.iter().cloned())
                .collect();
            if paths.is_empty() {
                return;
            }
            let cur_ix = focused
                .as_deref()
                .and_then(|f| paths.iter().position(|p| p.as_path() == f));
            let last = paths.len() - 1;
            let target = match dir {
                NavDir::Home => paths[0].clone(),
                NavDir::End => paths[last].clone(),
                NavDir::Left => paths[cur_ix.map_or(last, |i| i.saturating_sub(1))].clone(),
                NavDir::Right => paths[cur_ix.map_or(0, |i| (i + 1).min(last))].clone(),
                NavDir::Up | NavDir::Down => {
                    let down = dir == NavDir::Down;
                    let cur_pos = focused.as_deref().and_then(|cur| {
                        tile_rows.iter().enumerate().find_map(|(r, (_, items))| {
                            items
                                .iter()
                                .position(|p| p.as_path() == cur)
                                .map(|c| (r, c))
                        })
                    });
                    match cur_pos {
                        Some((r, col)) => {
                            let next_r = if down {
                                (r + 1).min(tile_rows.len() - 1)
                            } else {
                                r.saturating_sub(1)
                            };
                            let row = &tile_rows[next_r].1;
                            row[col.min(row.len() - 1)].clone()
                        }
                        None => paths[if down { 0 } else { last }].clone(),
                    }
                }
                NavDir::PageDown => {
                    paths[cur_ix.map_or(0, |i| (i + PAGE_STEP as usize).min(last))].clone()
                }
                NavDir::PageUp => {
                    paths[cur_ix.map_or(last, |i| i.saturating_sub(PAGE_STEP as usize))].clone()
                }
            };
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                match nav_mode {
                    SelectionNavMode::Replace => tab.set_selected_path(Some(target.clone())),
                    SelectionNavMode::Extend => tab.select_range(&paths, &target),
                    SelectionNavMode::FocusOnly => tab.set_focused_path(Some(target.clone())),
                }
            }
            if let Some((unit, _)) = tile_rows
                .iter()
                .find(|(_, items)| items.iter().any(|p| p == &target))
            {
                if let Some(handle) = self.grid_scroll_handles.get(&pane_id) {
                    handle.scroll_to_item(*unit, ScrollStrategy::Nearest);
                }
            }
            if nav_mode != SelectionNavMode::FocusOnly {
                self.schedule_preview_upgrade(cx);
            }
            cx.notify();
            return;
        }

        // Details & TreeDetails vertical navigation with exact DisplayRow scrolling.
        let rows = self.display_rows_for_pane(pane_id);
        let entries: Vec<(usize, PathBuf)> = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| match r {
                DisplayRow::Entry { entry, .. } => Some((i, entry.path().to_path_buf())),
                DisplayRow::GroupHeader { .. } => None,
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = entries.iter().map(|(_, p)| p.clone()).collect();
        let cur_ix = focused
            .as_deref()
            .and_then(|f| paths.iter().position(|p| p.as_path() == f));
        let last = paths.len() - 1;
        let next_ix = match dir {
            NavDir::Home => 0,
            NavDir::End => last,
            NavDir::Down => cur_ix.map_or(0, |i| (i + 1).min(last)),
            NavDir::Up => cur_ix.map_or(last, |i| i.saturating_sub(1)),
            NavDir::PageDown => cur_ix.map_or(0, |i| (i + PAGE_STEP as usize).min(last)),
            NavDir::PageUp => cur_ix.map_or(last, |i| i.saturating_sub(PAGE_STEP as usize)),
            NavDir::Left | NavDir::Right => return,
        };
        let (scroll_row, target) = entries[next_ix].clone();
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            let tab = pane.active_tab_mut();
            match nav_mode {
                SelectionNavMode::Replace => tab.set_selected_path(Some(target)),
                SelectionNavMode::Extend => tab.select_range(&paths, &target),
                SelectionNavMode::FocusOnly => tab.set_focused_path(Some(target)),
            }
        }
        if let Some(handle) = self.scroll_handles.get(&pane_id) {
            handle.scroll_to_item(scroll_row, ScrollStrategy::Nearest);
        }
        if nav_mode != SelectionNavMode::FocusOnly {
            self.schedule_preview_upgrade(cx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_focused_selection(&mut self, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        let changed = self
            .workspace
            .pane_mut(pane_id)
            .is_some_and(|p| p.active_tab_mut().toggle_focused_selection());
        if changed {
            self.schedule_preview_upgrade(cx);
            cx.notify();
        }
    }

    pub(crate) fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        let entry = {
            let tab = self.workspace.active_pane().active_tab();
            if tab.focus_walk() {
                tab.focused_path()
                    .and_then(|p| self.find_entry_in_pane(pane_id, p))
                    .or_else(|| self.selected_entry().cloned())
            } else {
                self.selected_entry().cloned()
            }
        };
        let Some(entry) = entry else {
            return;
        };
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
        let mut seen: HashSet<&Path> = HashSet::new();
        if let Some(listing) = self.listings.get(&pane_id) {
            for entry in &listing.entries {
                if selected.contains(entry.path()) && seen.insert(entry.path()) {
                    total_bytes += entry.size_bytes_value().unwrap_or(0);
                }
            }
        }
        if seen.len() < count {
            for entries in self.subdir_cache.values() {
                for entry in entries {
                    if selected.contains(entry.path()) && seen.insert(entry.path()) {
                        total_bytes += entry.size_bytes_value().unwrap_or(0);
                    }
                }
            }
        }
        (count, total_bytes)
    }

    pub(crate) fn is_pinned_to_quick_access(&self, path: &Path) -> bool {
        let target = path.to_string_lossy();
        self.quick_access
            .iter()
            .any(|item| item.path().to_string_lossy().eq_ignore_ascii_case(&target))
    }

    pub(crate) fn can_pin_paths_to_quick_access(paths: &[PathBuf]) -> bool {
        paths.iter().any(|p| p.is_dir())
    }

    pub(crate) fn is_favorite(&self, path: &Path) -> bool {
        self.favorites_paths
            .contains(&path.to_string_lossy().to_ascii_lowercase())
    }

    pub(crate) fn refresh_favorites(&self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let (tx, rx) = std::sync::mpsc::sync_channel::<HashSet<String>>(1);
        fe_win::sta::run(move |_| {
            let paths = fe_win::list_virtual_location(VirtualLocation::Favorites)
                .unwrap_or_default()
                .into_iter()
                .map(|e| e.path().to_string_lossy().to_ascii_lowercase())
                .collect();
            let _ = tx.send(paths);
        });
        cx.spawn(async move |_, cx| {
            if let Some(paths) = cx.background_spawn(async move { rx.recv().ok() }).await {
                let _ = this.update(cx, |shell, _| {
                    shell.favorites_paths = paths;
                });
            }
        })
        .detach();
    }

    fn reload_favorites_panes(&mut self, cx: &mut Context<Self>) {
        let fav_path = VirtualLocation::Favorites.path();
        self.home_widget_entries.remove(&fav_path);
        self.home_widget_loading.remove(&fav_path);
        self.ensure_home_widget_loaded(&HomeWidgetSource::Favorites, cx);
        for pane_id in self.workspace.pane_ids() {
            if self
                .workspace
                .pane(pane_id)
                .is_some_and(|p| p.active_tab().path() == fav_path.as_path())
            {
                self.reload_pane(pane_id, cx);
            }
        }
    }

    pub(crate) fn add_to_favorites(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut to_add = Vec::new();
        for path in paths {
            if path.is_dir() {
                continue;
            }
            let key = path.to_string_lossy().to_ascii_lowercase();
            if self.favorites_paths.insert(key) {
                to_add.push(path);
            }
        }
        if to_add.is_empty() {
            return;
        }
        cx.notify();
        if self.dry_run {
            return;
        }
        let this = cx.entity().downgrade();
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        fe_win::sta::run(move |_| {
            for path in &to_add {
                if let Err(err) = fe_win::add_to_favorites(path) {
                    log::warn!("add_to_favorites({path:?}) failed: {err}");
                }
            }
            let _ = tx.send(());
        });
        cx.spawn(async move |_, cx| {
            if cx.background_spawn(async move { rx.recv().ok() }).await.is_some() {
                let _ = this.update(cx, |shell, cx| {
                    shell.reload_favorites_panes(cx);
                });
            }
        })
        .detach();
    }

    pub(crate) fn remove_from_favorites(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut to_remove = Vec::new();
        for path in paths {
            let key = path.to_string_lossy().to_ascii_lowercase();
            if self.favorites_paths.remove(&key) {
                to_remove.push(path);
            }
        }
        if to_remove.is_empty() {
            return;
        }
        cx.notify();
        if self.dry_run {
            return;
        }
        let this = cx.entity().downgrade();
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        fe_win::sta::run(move |_| {
            for path in &to_remove {
                if let Err(err) = fe_win::remove_from_favorites(path) {
                    log::warn!("remove_from_favorites({path:?}) failed: {err}");
                }
            }
            let _ = tx.send(());
        });
        cx.spawn(async move |_, cx| {
            if cx.background_spawn(async move { rx.recv().ok() }).await.is_some() {
                let _ = this.update(cx, |shell, cx| {
                    shell.reload_favorites_panes(cx);
                });
            }
        })
        .detach();
    }

    pub(crate) fn refresh_quick_access(&self, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<QuickAccessItem>>(1);
        fe_win::sta::run(move |_| {
            let _ = tx.send(fe_win::quick_access_items());
        });
        cx.spawn(async move |_, cx| {
            if let Some(items) = cx.background_spawn(async move { rx.recv().ok() }).await {
                let _ = this.update(cx, |shell, cx| {
                    shell.quick_access = items;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn pin_to_quick_access(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let end = self.quick_access.len();
        self.pin_to_quick_access_at(paths, end, cx);
    }

    pub(crate) fn pin_to_quick_access_at(
        &mut self,
        paths: Vec<PathBuf>,
        insert_at: usize,
        cx: &mut Context<Self>,
    ) {
        let mut slot = insert_at.min(self.quick_access.len());
        let mut to_pin = Vec::new();
        let mut changed = false;

        for path in paths {
            if !path.is_dir() {
                continue;
            }
            let target = path.to_string_lossy();
            if let Some(existing_idx) = self
                .quick_access
                .iter()
                .position(|item| item.path().to_string_lossy().eq_ignore_ascii_case(&target))
            {
                if existing_idx != slot && existing_idx + 1 != slot {
                    let item = self.quick_access.remove(existing_idx);
                    let dest = if slot > existing_idx { slot - 1 } else { slot }
                        .min(self.quick_access.len());
                    self.quick_access.insert(dest, item);
                    slot = dest + 1;
                    changed = true;
                }
                continue;
            }

            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| {
                    let s = path.to_string_lossy();
                    let trimmed = s.trim_end_matches(['\\', '/']);
                    if trimmed.is_empty() {
                        s.into_owned()
                    } else {
                        trimmed.to_string()
                    }
                });
            let dest = slot.min(self.quick_access.len());
            self.quick_access
                .insert(dest, QuickAccessItem::new(name, path.clone()));
            slot = dest + 1;
            to_pin.push(path);
            changed = true;
        }

        if !changed {
            return;
        }
        cx.notify();
        if self.dry_run || to_pin.is_empty() {
            return;
        }
        fe_win::sta::run(move |_| {
            for path in &to_pin {
                if let Err(err) = fe_win::pin_to_quick_access(path) {
                    log::warn!("pin_to_quick_access({path:?}) failed: {err}");
                }
            }
        });
    }

    pub(crate) fn reorder_quick_access(
        &mut self,
        from: usize,
        to_slot: usize,
        cx: &mut Context<Self>,
    ) {
        if from >= self.quick_access.len() || from == to_slot || from + 1 == to_slot {
            return;
        }
        let item = self.quick_access.remove(from);
        let insert_at = if to_slot > from { to_slot - 1 } else { to_slot }
            .min(self.quick_access.len());
        self.quick_access.insert(insert_at, item);
        cx.notify();
    }

    pub(crate) fn remove_from_quick_access(&mut self, path: &Path, cx: &mut Context<Self>) {
        let target = path.to_string_lossy();
        let before = self.quick_access.len();
        self.quick_access
            .retain(|item| !item.path().to_string_lossy().eq_ignore_ascii_case(&target));
        if self.quick_access.len() == before {
            return;
        }
        cx.notify();
        if self.dry_run {
            return;
        }
        let path_owned = path.to_path_buf();
        fe_win::sta::run(move |_| {
            if let Err(err) = fe_win::unpin_from_quick_access(&path_owned) {
                log::warn!("unpin_from_quick_access({path_owned:?}) failed: {err}");
            }
        });
    }

    pub(crate) fn update_sidebar_resize(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let raw_width = f32::from(pos.x);
        if self.workspace.sidebar_expanded() {
            if raw_width < SIDEBAR_COLLAPSE_THRESHOLD {
                self.workspace.set_sidebar_expanded(false);
                self.sidebar_width = SIDEBAR_MIN_WIDTH;
            } else {
                self.sidebar_width = raw_width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
            }
        } else if raw_width >= SIDEBAR_EXPAND_THRESHOLD {
            self.workspace.set_sidebar_expanded(true);
            self.sidebar_width = raw_width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
        }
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
                                .icon(gpui_kit::assets::IconName::Columns2)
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
                                .icon(gpui_kit::assets::IconName::Rows2)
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

        let expanded = self.workspace.sidebar_expanded();
        let sidebar_hidden = self.workspace.sidebar_hidden();
        let right_visible = self.workspace.right_panel_visible();
        let left_width = if expanded {
            self.sidebar_width
        } else {
            SIDEBAR_RAIL_WIDTH
        };

        let floating_status = if self.workspace.status_bar_visible()
            && self.workspace.status_bar_style() == StatusBarStyle::Floating
        {
            self.render_floating_status_bar(cx)
        } else {
            None
        };

        let panes_with_overlay = div()
            .relative()
            .size_full()
            .child(panes_area)
            .when_some(floating_status, |el, pill| el.child(pill));

        let right_child: AnyElement = if right_visible {
            self.refresh_right_panel_metadata(cx);
            self.render_right_panel(cx).into_any_element()
        } else {
            div().into_any_element()
        };

        let center_and_right = h_resizable("shell-split")
            .with_state(&self.shell_split)
            .child(
                resizable_panel()
                    .size_range(px(260.0)..px(6000.0))
                    .child(panes_with_overlay),
            )
            .child(
                resizable_panel()
                    .visible(right_visible)
                    .fixed()
                    .size(px(300.0))
                    .size_range(px(240.0)..px(520.0))
                    .child(right_child),
            );

        let handle = resize_handle("left-sidebar-resize-handle", Axis::Horizontal)
            .inside(HandleEdge::Trailing)
            .on_drag(SidebarResizeDrag, |drag, _, _, cx| cx.new(|_| drag.clone()));

        div()
            .flex()
            .flex_row()
            .size_full()
            .on_drag_move::<SidebarResizeDrag>(cx.listener(
                |this, ev: &DragMoveEvent<SidebarResizeDrag>, _, cx| {
                    this.update_sidebar_resize(ev.event.position, cx);
                },
            ))
            .when(!sidebar_hidden, |row| {
                row.child(
                    div()
                        .relative()
                        .w(px(left_width))
                        .h_full()
                        .flex_shrink_0()
                        .child(self.render_sidebar(cx))
                        .child(handle),
                )
            })
            .child(div().flex_1().min_w_0().h_full().child(center_and_right))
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
        if let Some(seq) = self.cut_clipboard_seq {
            if fe_win::clipboard::sequence() != seq {
                self.cut_paths.clear();
                self.cut_clipboard_seq = None;
            }
        }
        let classic_status_bar_visible = self.workspace.status_bar_visible()
            && self.workspace.status_bar_style() == StatusBarStyle::Classic;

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
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _window, cx| {
                if this.home_resize.is_some() {
                    this.update_home_widget_resize(ev.position, cx);
                } else if this.marquee.is_some() {
                    this.update_marquee(ev.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                    this.finish_home_widget_resize(cx);
                    if this.marquee.is_some() {
                        this.finish_marquee(cx);
                    }
                    if this.dragging_tab.is_some() {
                        this.finish_tab_drag(ev.position, window, cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                    this.finish_home_widget_resize(cx);
                    if this.marquee.is_some() {
                        this.finish_marquee(cx);
                    }
                    if this.dragging_tab.is_some() {
                        this.finish_tab_drag(ev.position, window, cx);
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
                this.workspace.toggle_sidebar();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerHome, _, cx| {
                this.workspace.toggle_explorer_home();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerFavorites, _, cx| {
                this.workspace.toggle_explorer_favorites();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerRecent, _, cx| {
                this.workspace.toggle_explorer_recent();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerFrequent, _, cx| {
                this.workspace.toggle_explorer_frequent();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerRecycleBin, _, cx| {
                this.workspace.toggle_explorer_recycle_bin();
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
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                {
                    return;
                }
                this.go_up(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                this.drives = fe_win::list_drives();
                this.refresh_quick_access(cx);
                this.refresh_favorites(cx);
                this.refresh_home_widgets(cx);
                this.reload_all_panes(cx);
            }))
            .on_action(cx.listener(|this, _: &FocusAddressBar, window, cx| {
                let pane_id = this.workspace.active_pane_id();
                this.open_address_bar(pane_id, window, cx);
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
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                if this.search_editing {
                    this.move_search_selection(1, cx);
                    return;
                }
                if this.address_bar.is_some() {
                    return;
                }
                if let Some(rename) = &this.inline_rename {
                    rename.editor.move_cursor_end(cx);
                    return;
                }
                this.navigate_selection(NavDir::Down, SelectionNavMode::Replace, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrev, window, cx| {
                if this.search_editing {
                    this.move_search_selection(-1, cx);
                    return;
                }
                if this.address_bar.is_some() {
                    return;
                }
                if let Some(rename) = &this.inline_rename {
                    rename.editor.move_cursor_start(cx);
                    return;
                }
                this.navigate_selection(NavDir::Up, SelectionNavMode::Replace, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectRight, window, cx| {
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Right, SelectionNavMode::Replace, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLeft, window, cx| {
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Left, SelectionNavMode::Replace, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, window, cx| {
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Home, SelectionNavMode::Replace, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLast, window, cx| {
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::End, SelectionNavMode::Replace, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPageUp, window, cx| {
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::PageUp, SelectionNavMode::Replace, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPageDown, window, cx| {
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::PageDown, SelectionNavMode::Replace, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendNext, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Down, SelectionNavMode::Extend, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendPrev, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Up, SelectionNavMode::Extend, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendRight, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Right, SelectionNavMode::Extend, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendLeft, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Left, SelectionNavMode::Extend, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendFirst, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Home, SelectionNavMode::Extend, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendLast, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::End, SelectionNavMode::Extend, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendPageUp, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::PageUp, SelectionNavMode::Extend, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendPageDown, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::PageDown, SelectionNavMode::Extend, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusNext, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Down, SelectionNavMode::FocusOnly, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusPrev, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Up, SelectionNavMode::FocusOnly, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusRight, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Right, SelectionNavMode::FocusOnly, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusLeft, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Left, SelectionNavMode::FocusOnly, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusFirst, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::Home, SelectionNavMode::FocusOnly, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusLast, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::End, SelectionNavMode::FocusOnly, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusPageUp, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::PageUp, SelectionNavMode::FocusOnly, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusPageDown, window, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.navigate_selection(NavDir::PageDown, SelectionNavMode::FocusOnly, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFocusedSelection, _, cx| {
                if this.inline_rename.is_some() {
                    cx.propagate();
                    return;
                }
                this.toggle_focused_selection(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSelected, window, cx| {
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                {
                    cx.propagate();
                    return;
                }
                this.open_selected(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                {
                    cx.propagate();
                    return;
                }
                let pane_id = this.workspace.active_pane_id();
                let paths = if this.workspace.active_pane().active_tab().view_mode()
                    == ViewMode::Columns
                {
                    let col = this.active_column_for_pane(pane_id);
                    this.column_entry_paths(pane_id, col)
                } else {
                    this.visible_entry_paths(pane_id)
                };
                if let Some(pane) = this.workspace.pane_mut(pane_id) {
                    pane.active_tab_mut().select_all(&paths);
                }
                this.schedule_preview_upgrade(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ClearSelection, window, cx| {
                if this.search_editing {
                    this.close_search_popup(false, window, cx);
                    return;
                }
                if this.inline_rename.is_some() {
                    this.cancel_inline_rename(window, cx);
                    return;
                }
                if !this.cut_paths.is_empty() {
                    this.cut_paths.clear();
                    this.cut_clipboard_seq = None;
                    cx.notify();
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
                if this.search_editing {
                    if !this.search_input_has_selection(cx) {
                        if let Some(item) = this.selected_search_item() {
                            this.cut_paths_to_clipboard(vec![item.path], window, cx);
                            return;
                        }
                    }
                    cx.propagate();
                    return;
                }
                this.cut_selection(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CopySelection, window, cx| {
                if this.search_editing {
                    if !this.search_input_has_selection(cx) {
                        if let Some(item) = this.selected_search_item() {
                            this.copy_paths_to_clipboard(vec![item.path], window, cx);
                            return;
                        }
                    }
                    cx.propagate();
                    return;
                }
                this.copy_selection(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PasteItems, window, cx| {
                if this.search_editing {
                    cx.propagate();
                    return;
                }
                this.paste_items(window, cx);
            }))
            .on_action(cx.listener(|this, _: &DeleteSelection, window, cx| {
                if this.search_editing {
                    if !this.search_input_has_selection(cx) && this.search_input_cursor_at_end(cx) {
                        if let Some(item) = this.selected_search_item() {
                            this.close_search_popup(false, window, cx);
                            this.request_delete_paths(vec![item.path], false, window, cx);
                            return;
                        }
                    }
                    cx.propagate();
                    return;
                }
                this.request_delete(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PermanentDeleteSelection, window, cx| {
                if this.search_editing {
                    if let Some(item) = this.selected_search_item() {
                        this.close_search_popup(false, window, cx);
                        this.request_delete_paths(vec![item.path], true, window, cx);
                        return;
                    }
                    return;
                }
                this.request_delete(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &UndoAction, window, cx| {
                this.undo_last_op(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RedoAction, window, cx| {
                this.redo_last_op(window, cx);
            }))
            .on_action(cx.listener(|this, _: &RenameSelection, window, cx| {
                if this.search_editing {
                    if let Some(item) = this.selected_search_item() {
                        this.close_search_popup(false, window, cx);
                        this.prompt_rename_search_item(item.path, window, cx);
                    }
                    return;
                }
                // Defer past any closing dropdown/popup menu so menu focus
                // restoration does not immediately blur and cancel inline rename.
                cx.defer_in(window, |this, window, cx| {
                    this.start_rename(window, cx);
                });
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
                if this.search_editing {
                    if let Some(item) = this.selected_search_item() {
                        fe_win::properties(&item.path);
                    }
                    return;
                }
                this.show_properties();
            }))
            .on_action(cx.listener(|this, _: &CopyAsPath, window, cx| {
                if this.search_editing {
                    if let Some(item) = this.selected_search_item() {
                        this.copy_paths_as_text(vec![item.path], window, cx);
                    }
                    return;
                }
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
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_workspace_body(window, cx)),
                    ),
            )
            .when(classic_status_bar_visible, |this| {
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
