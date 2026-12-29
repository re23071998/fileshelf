use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel as channel;
use fe_core::{
    AppSettings, DEFAULT_BUDGET_BYTES, DisplayRow, DriveInfo, FileEntry, FolderViewSettings,
    FolderViewUpdateScope, GroupBy, HomeLayout, HomeMode, HomeWidgetId, HomeWidgetSource,
    MAX_RIGHT_PANEL_WIDTH, MIN_RIGHT_PANEL_WIDTH, NameFilter, PaneId, QuickAccessCustomization,
    QuickAccessItem, SavedWindow,
    SortField, SortOrder, SplitDirection, SplitNode, StatusBarStyle, ThumbLru, UndoStack, ViewMode,
    VirtualLocation, WorkspaceState, attrs, build_display_rows, expand_tree_rows,
    normalize_folder_key, sort_entries,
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
    FocusPrev, FocusRight, FocusSearch, GoBack, GoForward, GoUp, GroupAscending, GroupByCreated,
    GroupByModified, GroupByName, GroupByNone, GroupBySize, GroupByType, GroupDescending,
    InvertSelection, MergeAllWindows,
    MoveTabToNewWindow, NewEmptyFile, NewFolder, NewFolderFromSelection, NewTab, NewWindow,
    NextTab, OpenInTerminal, OpenSelected, PasteItems,
    PermanentDeleteSelection, PrevTab, RedoAction, Refresh, RenameNext, RenamePrev,
    RenameSelection, SelectAll, SelectFirst, SelectLast, SelectLeft, SelectNext, SelectPageDown,
    SelectPageUp, SelectPrev, SelectRight, SetAsGlobalViewDefault, ShowProperties, SortAscending,
    SortByCreated,
    SortByModified, SortByName, SortBySize, SortByType, SortDescending, ToggleBottomPanel,
    ToggleDotfiles, ToggleDryRun, ToggleExplorerFavorites, ToggleExplorerFrequent,
    ToggleExplorerHome, ToggleExplorerQuickAccess, ToggleExplorerRecent, ToggleExplorerRecycleBin,
    ToggleExplorerThisPc,
    ToggleFileExtensions, ToggleFocusedSelection, ToggleHiddenFiles, TogglePathBar,
    ToggleRightPanel, ToggleSidebar, ToggleSplitHorizontal, ToggleSplitVertical, ToggleStatusBar,
    ToggleTabBar, ToggleUseGlobalViewSettings, UndoAction, ViewAsColumns, ViewAsDetails,
    ViewAsIcons, ViewAsLargeIcons, ViewAsPictures, ViewAsSmallIcons, ViewAsTreeDetails,
};

pub(crate) const TREE_EXPAND_ALL_MAX_DEPTH: usize = 4;
const TREE_EXPAND_ALL_MAX_DIRS: usize = 250;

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
    pub(crate) quick_access_custom: HashMap<String, QuickAccessCustomization>,
    pub(crate) quick_access_customize:
        Option<crate::quick_access_customize::QuickAccessCustomizeState>,
    pub(crate) quick_access_loaded: bool,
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
    pub(crate) shortcut_media: HashMap<PathBuf, fe_win::ShortcutMediaKind>,
    pub(crate) scroll_handles: HashMap<PaneId, UniformListScrollHandle>,
    pub(crate) grid_scroll_handles: HashMap<PaneId, UniformListScrollHandle>,
    pub(crate) col_scroll_handles: HashMap<(PaneId, usize), UniformListScrollHandle>,
    pub(crate) miller_scroll_handles: HashMap<PaneId, ScrollHandle>,
    pub(crate) pane_widths: HashMap<PaneId, Rc<Cell<f32>>>,
    pub(crate) preview_width: Rc<Cell<f32>>,
    pub(crate) filter_query: String,
    pub(crate) search_editing: bool,
    pub(crate) temp_search_views: HashMap<PathBuf, crate::search_popup::TempSearchView>,
    pub(crate) next_temp_search_id: u64,
    pub(crate) undo_stack: UndoStack,
    pub(crate) cut_paths: HashSet<PathBuf>,
    pub(crate) cut_clipboard_seq: Option<u32>,
    pub(crate) dry_run: bool,
    pub(crate) dry_run_clipboard: Option<(Vec<PathBuf>, fe_win::Transfer)>,
    pub(crate) dry_run_note: Option<String>,
    pub(crate) inline_rename: Option<crate::rename::InlineRename>,
    pub(crate) pending_slow_rename: Option<(PaneId, PathBuf, Task<()>)>,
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
    pub(crate) open_title_menu: Option<(usize, Entity<PopupMenu>, Subscription)>,
    pub(crate) open_crumb_dropdown: Option<(PaneId, PathBuf)>,
    pub(crate) open_icon_cache: HashMap<String, Option<Arc<RenderImage>>>,
    pub(crate) open_with_cache: HashMap<String, Vec<crate::context_menu::CachedOpenWithApp>>,
    pub(crate) recycle_items: HashMap<PathBuf, fe_win::RecycleItem>,
    pub(crate) right_panel: crate::right_panel::RightPanelState,
    pub(crate) picker: Option<Rc<crate::picker::PickSession>>,
    pub(crate) window_hwnd: isize,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) search_input: Entity<InputState>,
    pub(crate) search_popup: crate::search_popup::SearchPopupState,
    pub(crate) shell_split: Entity<ResizableState>,
    pub(crate) branch_splits: HashMap<u64, Entity<ResizableState>>,
    pub(crate) sidebar_width: f32,
    pub(crate) right_panel_width: f32,
    wake_tx: channel::Sender<WakeEvent>,
    watches: HashMap<PaneId, DirWatch>,
    _wake_task: Task<()>,
    _drive_poll_task: Task<()>,
    load_cancels: HashMap<PaneId, Arc<AtomicBool>>,
    _load_tasks: HashMap<PaneId, Task<()>>,
    _subdir_tasks: HashMap<PathBuf, Task<()>>,
    _expand_all_tasks: HashMap<PaneId, Task<()>>,
    last_selection_at: Instant,
    _preview_upgrade_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for ExplorerShell {
    fn drop(&mut self) {
        if self.picker.is_none() && self.window_hwnd != 0 {
            fe_win::shell_windows::unregister_window(self.window_hwnd);
        }
    }
}

pub(crate) fn bgra_to_render_image(bgra: BgraImage) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(bgra.width, bgra.height, bgra.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

pub(crate) fn image_cache_key(entry: &FileEntry, size: u32, prefer_thumb: bool) -> (String, ImageKind) {
    let path = entry.path();
    let in_archive = crate::archive_view::is_inside_archive_by_name(path);
    if !entry.is_dir()
        && !in_archive
        && prefer_thumb
        && !entry.is_cloud_placeholder()
        && (fe_win::supports_thumbnail(entry.extension()) || entry.is_shortcut())
    {
        return (
            format!("thumb:{}@{size}", path.to_string_lossy()),
            ImageKind::Thumbnail,
        );
    }
    if entry.is_dir() {
        // Real filesystem folders (not drive roots, virtual locations, or archive virtual dirs)
        // can show Windows' native folder-with-contents thumbnail when `prefer_thumb` is set.
        if prefer_thumb
            && !in_archive
            && !entry.is_cloud_placeholder()
            && path.parent().is_some()
            && VirtualLocation::from_path(path).is_none()
        {
            return (
                format!("dirthumb:{}@{size}", path.to_string_lossy()),
                ImageKind::FolderThumbnail,
            );
        }
        // In Windows, folders with READONLY or SYSTEM attributes can define a custom icon
        // via desktop.ini (Desktop, Downloads, Documents, Contacts, etc.), so cache them
        // per-path rather than sharing the generic plain-folder cache slot.
        if !in_archive && (entry.attrs_value() & (attrs::READONLY | attrs::SYSTEM)) != 0 {
            return (
                format!("dir:{}@{size}", path.to_string_lossy()),
                ImageKind::Icon,
            );
        }
        return (format!("__folder__@{size}"), ImageKind::Icon);
    }
    let ext = entry.extension();
    if !in_archive && fe_win::has_unique_icon(ext) {
        return (
            format!("path:{}@{size}", path.to_string_lossy()),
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
        let app_settings = crate::settings::app_settings(cx);
        let default_home = match app_settings.home_mode {
            HomeMode::Dashboard | HomeMode::QuickAccess => VirtualLocation::QuickAccess.path(),
            HomeMode::UserLocation => app_settings
                .custom_home_dir
                .clone()
                .unwrap_or_else(|| VirtualLocation::QuickAccess.path()),
        };
        let start_dir = initial_dir.unwrap_or(default_home);
        let workspace = WorkspaceState::new(start_dir);
        Self::new_with_workspace(workspace, app_settings, None, dry_run, window, cx)
    }

    pub fn new_picker(
        start_dir: PathBuf,
        extra_tabs: Vec<PathBuf>,
        session: Rc<crate::picker::PickSession>,
        dry_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app_settings = crate::settings::app_settings(cx);
        let mut workspace = WorkspaceState::new(start_dir);
        let pane_id = workspace.active_pane_id();
        for dir in extra_tabs {
            workspace.open_new_tab(pane_id, dir);
        }
        if let Some(pane) = workspace.pane_mut(pane_id) {
            pane.select_tab(0);
        }
        Self::new_with_workspace(workspace, app_settings, Some(session), dry_run, window, cx)
    }

    pub fn new_restored(
        saved: SavedWindow,
        dry_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app_settings = crate::settings::app_settings(cx);
        let fallback_dir = match app_settings.home_mode {
            HomeMode::Dashboard | HomeMode::QuickAccess => VirtualLocation::QuickAccess.path(),
            HomeMode::UserLocation => app_settings
                .custom_home_dir
                .clone()
                .unwrap_or_else(|| VirtualLocation::QuickAccess.path()),
        };
        let workspace =
            WorkspaceState::from_saved_split(saved.root, saved.active_pane_index, fallback_dir);
        Self::new_with_workspace(workspace, app_settings, None, dry_run, window, cx)
    }

    fn new_with_workspace(
        mut workspace: WorkspaceState,
        mut app_settings: AppSettings,
        picker: Option<Rc<crate::picker::PickSession>>,
        dry_run: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Keep the status bar enabled while "Show status bar" is removed from the View menu.
        app_settings.status_bar_visible = true;
        workspace.apply_panel_settings(&app_settings);
        let pane_ids = workspace.pane_ids();
        let drives = fe_win::list_drives();
        let quick_access = fe_win::fallback_quick_access_items();
        let focus_handle = cx.focus_handle();

        let (wake_tx, wake_rx) = channel::unbounded::<WakeEvent>();
        let icon_wake_tx = wake_tx.clone();
        let icon_pool = IconPool::new(4, move || {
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
                                if let Some(rest) = item.key.strip_prefix("thumb:") {
                                    if let Some(at) = rest.rfind('@') {
                                        let thumb_path = PathBuf::from(&rest[..at]);
                                        if let Some(kind) = item.shortcut_media {
                                            shell.shortcut_media.insert(thumb_path.clone(), kind);
                                        }
                                        if let Some(bgra) = item.image.as_ref() {
                                            if bgra.width > 0 && bgra.height > 0 {
                                                let aspect =
                                                    bgra.width as f32 / bgra.height as f32;
                                                shell.photo_aspects.insert(thumb_path, aspect);
                                            }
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
        let mut grid_scroll_handles = HashMap::new();
        let mut miller_scroll_handles = HashMap::new();
        let mut pane_widths = HashMap::new();
        for pane_id in &pane_ids {
            scroll_handles.insert(*pane_id, UniformListScrollHandle::new());
            grid_scroll_handles.insert(*pane_id, UniformListScrollHandle::new());
            miller_scroll_handles.insert(*pane_id, ScrollHandle::new());
            pane_widths.insert(*pane_id, Rc::new(Cell::new(1024.0)));
        }

        let is_picker = picker.is_some();
        let bounds_sub = cx.observe_window_bounds(window, move |_, _, cx| {
            if !is_picker {
                crate::settings::schedule_session_save(cx);
            }
        });
        cx.observe_window_appearance(window, |_, window, cx| {
            crate::sync_system_theme(window, false, cx);
        })
        .detach();

        let win_id = window.window_handle().window_id();
        let shell_weak_close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            if is_picker {
                if let Some(shell_entity) = shell_weak_close.upgrade() {
                    let session = shell_entity.read(cx).picker.clone();
                    if let Some(s) = session
                        && !s.is_closing()
                    {
                        crate::picker::cancel_session(&s, window, cx);
                        return false;
                    }
                }
                crate::picker::remember_picker_size(window, cx);
            } else {
                crate::settings::save_session_on_window_close(win_id, window.window_bounds(), cx);
            }
            true
        });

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
            quick_access_custom: app_settings.quick_access_custom.clone(),
            quick_access_customize: None,
            quick_access_loaded: false,
            favorites_paths: HashSet::new(),
            home_layout: app_settings.home_layout,
            home_editing: false,
            custom_home_dir: app_settings.custom_home_dir,
            home_mode: match app_settings.home_mode {
                HomeMode::Dashboard => HomeMode::QuickAccess,
                other => other,
            },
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
            shortcut_media: HashMap::new(),
            scroll_handles,
            grid_scroll_handles,
            col_scroll_handles: HashMap::new(),
            miller_scroll_handles,
            pane_widths,
            preview_width: Rc::new(Cell::new((app_settings.right_panel_width - 26.0).max(120.0))),
            filter_query: String::new(),
            search_editing: false,
            temp_search_views: HashMap::new(),
            next_temp_search_id: 0,
            undo_stack: UndoStack::default(),
            cut_paths: HashSet::new(),
            cut_clipboard_seq: None,
            dry_run,
            dry_run_clipboard: None,
            dry_run_note: dry_run.then(|| "Simulation active — no disk changes".to_string()),
            inline_rename: None,
            pending_slow_rename: None,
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
            open_title_menu: None,
            open_crumb_dropdown: None,
            open_icon_cache: HashMap::new(),
            open_with_cache: HashMap::new(),
            recycle_items: HashMap::new(),
            right_panel: crate::right_panel::RightPanelState::default(),
            picker,
            window_hwnd: crate::picker::hwnd_of(window),
            focus_handle,
            search_input,
            search_popup: crate::search_popup::SearchPopupState::default(),
            shell_split,
            branch_splits: HashMap::new(),
            sidebar_width: app_settings.sidebar_width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH),
            right_panel_width: app_settings
                .right_panel_width
                .clamp(MIN_RIGHT_PANEL_WIDTH, MAX_RIGHT_PANEL_WIDTH),
            wake_tx,
            watches: HashMap::new(),
            _wake_task: wake_task,
            _drive_poll_task: drive_poll_task,
            load_cancels: HashMap::new(),
            _load_tasks: HashMap::new(),
            _subdir_tasks: HashMap::new(),
            _expand_all_tasks: HashMap::new(),
            last_selection_at: Instant::now() - Duration::from_secs(1),
            _preview_upgrade_task: None,
            _subscriptions: vec![search_sub, drag_esc_sub, bounds_sub],
        };

        shell.sync_branch_states(true, cx);
        for pane_id in pane_ids {
            shell.reload_pane_and_watch(pane_id, cx);
        }
        shell.refresh_quick_access(cx);
        shell.refresh_favorites(cx);
        shell
    }

    pub(crate) fn collect_app_settings(&self, cx: &App) -> AppSettings {
        let mut settings = crate::settings::app_settings(cx);
        self.workspace.copy_panel_settings_to(&mut settings);
        settings.sidebar_width = self.sidebar_width;
        settings.right_panel_width = self.right_panel_width;
        settings.home_mode = self.home_mode;
        settings.custom_home_dir = self.custom_home_dir.clone();
        settings.home_layout = self.home_layout.clone();
        settings.quick_access_custom = self.quick_access_custom.clone();
        settings.clamp_in_place();
        settings
    }

    pub(crate) fn persist_app_settings(&self, debounced: bool, cx: &mut Context<Self>) {
        let snapshot = self.collect_app_settings(cx);
        if debounced {
            crate::settings::update_app_settings_debounced(cx, |s| *s = snapshot);
        } else {
            crate::settings::update_app_settings(cx, |s| *s = snapshot);
        }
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
        self.refresh_open_subdirs(pane_id, cx);
        if self.picker.is_none()
            && self.window_hwnd != 0
            && pane_id == self.workspace.active_pane_id()
        {
            if let Some(pane) = self.workspace.pane(pane_id) {
                let p = pane.active_tab().path();
                if VirtualLocation::from_path(p).is_none()
                    && crate::archive_view::split(p).is_none()
                    && p.is_dir()
                {
                    fe_win::shell_windows::update_window(self.window_hwnd, p.to_path_buf());
                }
            }
        }
        crate::settings::schedule_session_save(cx);
    }

    fn sync_pane_tab_view_settings(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        let Some((path, session_global)) = self.workspace.pane(pane_id).map(|p| {
            let tab = p.active_tab();
            (tab.path().to_path_buf(), tab.session_global_view())
        }) else {
            return;
        };
        let resolved = crate::settings::touch_and_resolve_view_settings(&path, cx);
        let effective = if crate::settings::is_using_global_view(&path, cx) {
            session_global.unwrap_or(resolved)
        } else {
            resolved
        };
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().apply_view_settings(effective);
        }
    }

    pub(crate) fn reload_pane(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        self.icon_pool.cancel_pending_thumbnails();
        self.sync_pane_tab_view_settings(pane_id, cx);
        let Some(pane) = self.workspace.pane(pane_id) else {
            return;
        };
        let tab = pane.active_tab();
        let dir = tab.path().to_path_buf();
        let sort_field = tab.sort_field();
        let sort_order = tab.sort_order();
        let show_hidden = tab.show_hidden();
        let show_dotfiles = tab.show_dotfiles();
        let is_sort_locked =
            VirtualLocation::from_path(&dir).is_some_and(VirtualLocation::is_sort_locked);
        let is_quick_access =
            VirtualLocation::from_path(&dir) == Some(VirtualLocation::QuickAccess);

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

        let temp_search_view = if VirtualLocation::from_path(&dir) == Some(VirtualLocation::SearchResults) {
            self.temp_search_views.get(&dir).cloned()
        } else {
            None
        };

        let (tx, rx) = channel::unbounded::<ListStreamMsg>();
        let cancel_bg = cancel.clone();
        std::thread::spawn(move || {
            if let Some(virt) = VirtualLocation::from_path(&dir) {
                if virt == VirtualLocation::SearchResults {
                    if let Some(view) = temp_search_view {
                        crate::search_popup::stream_temp_search_entries(
                            &view,
                            show_hidden,
                            show_dotfiles,
                            &cancel_bg,
                            |batch| {
                                let _ = tx.send(ListStreamMsg::Batch(batch));
                            },
                        );
                    }
                    let _ = tx.send(ListStreamMsg::Done(Ok(true)));
                    return;
                }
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
                            if !is_sort_locked {
                                sort_entries(&mut listing.entries, sort_field, sort_order);
                            }
                            listing.error = None;
                            if is_quick_access {
                                if shell.quick_access_loaded {
                                    shell.sync_quick_access_panes(false);
                                } else {
                                    shell.apply_quick_access_custom_names_to_panes();
                                }
                            }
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
            HomeMode::Dashboard | HomeMode::QuickAccess => VirtualLocation::QuickAccess.path(),
            HomeMode::UserLocation => self
                .custom_home_dir
                .clone()
                .unwrap_or_else(|| VirtualLocation::QuickAccess.path()),
        }
    }

    pub(crate) fn set_custom_home_dir(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if VirtualLocation::from_path(&dir) == Some(VirtualLocation::Home) {
            return;
        }
        self.custom_home_dir = Some(dir);
        self.home_mode = HomeMode::UserLocation;
        self.persist_app_settings(false, cx);
        cx.notify();
    }

    pub(crate) fn set_home_mode(
        &mut self,
        mode: HomeMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mode = match mode {
            HomeMode::Dashboard => HomeMode::QuickAccess,
            other => other,
        };
        if mode == HomeMode::UserLocation && self.custom_home_dir.is_none() {
            return;
        }
        self.home_mode = mode;
        self.persist_app_settings(false, cx);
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
        let global_view = crate::settings::global_view_settings(cx);
        let show_hidden = global_view.show_hidden;
        let show_dotfiles = global_view.show_dotfiles;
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

    pub(crate) fn refresh_all(&mut self, cx: &mut Context<Self>) {
        self.drives = fe_win::list_drives();
        self.icon_cache.clear();
        self.icon_lru = ThumbLru::new(DEFAULT_BUDGET_BYTES);
        self.photo_aspects.clear();
        self.shortcut_media.clear();
        self.open_icon_cache.clear();
        self.open_with_cache.clear();
        self.subdir_cache.clear();
        self.subdir_loading.clear();
        self._subdir_tasks.clear();
        self._expand_all_tasks.clear();
        self.right_panel.target = None;
        self.refresh_quick_access(cx);
        self.refresh_favorites(cx);
        self.refresh_home_widgets(cx);
        self.reload_all_panes(cx);
        self.refresh_right_panel_metadata(cx);
        cx.notify();
    }

    pub(crate) fn reload_all_panes(&mut self, cx: &mut Context<Self>) {
        let mut active_subdirs: HashSet<PathBuf> = HashSet::new();
        for pane_id in self.workspace.pane_ids() {
            if let Some(pane) = self.workspace.pane(pane_id) {
                for tab in pane.tabs() {
                    active_subdirs.extend(tab.expanded_dirs().iter().cloned());
                    active_subdirs.extend(tab.column_chain().iter().cloned());
                }
            }
        }
        self.subdir_cache.retain(|p, _| active_subdirs.contains(p));
        self.subdir_loading.retain(|p| active_subdirs.contains(p));
        self._subdir_tasks.retain(|p, _| active_subdirs.contains(p));

        for pane_id in self.workspace.pane_ids() {
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    /// Select newly pasted or dropped items in any pane currently showing `dest_dir`
    /// (matching Windows File Explorer's default post-paste/drop behavior).
    pub(crate) fn allows_multi_select(&self) -> bool {
        match self.picker.as_ref() {
            None => true,
            Some(p) => p.req.multi && p.req.mode != fileshelf_dialog::proto::Mode::Save,
        }
    }

    pub(crate) fn select_paths_in_dir(
        &mut self,
        dest_dir: &Path,
        mut paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        if !self.allows_multi_select() {
            paths.truncate(1);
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
        let show_hidden = pane.active_tab().show_hidden();
        let show_dotfiles = pane.active_tab().show_dotfiles();

        self.subdir_loading.insert(dir.clone());
        if !force || !self.subdir_cache.contains_key(&dir) {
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
                                    for tab in pane.tabs_mut() {
                                        tab.prune_subdir(&dir_for_task);
                                    }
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
        crate::settings::schedule_session_save(cx);
        cx.notify();
    }

    fn tree_dir_targets_for_action(&self, pane_id: PaneId, anchor_dir: &Path) -> Vec<PathBuf> {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return vec![anchor_dir.to_path_buf()];
        };
        let selected = pane.active_tab().selected_paths();
        if selected.len() > 1 && selected.contains(anchor_dir) {
            let dirs: Vec<PathBuf> = self
                .display_rows_for_pane(pane_id)
                .into_iter()
                .filter_map(|row| match row {
                    DisplayRow::Entry { entry, .. }
                        if entry.is_dir() && selected.contains(entry.path()) =>
                    {
                        Some(entry.path().to_path_buf())
                    }
                    _ => None,
                })
                .collect();
            if !dirs.is_empty() {
                return dirs;
            }
        }
        vec![anchor_dir.to_path_buf()]
    }

    pub(crate) fn toggle_tree_dir_action(
        &mut self,
        pane_id: PaneId,
        dir: PathBuf,
        deep: bool,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let was_expanded = self
            .workspace
            .pane(pane_id)
            .is_some_and(|p| p.active_tab().expanded_dirs().contains(&dir));
        let targets = self.tree_dir_targets_for_action(pane_id, &dir);

        if deep {
            if was_expanded {
                self.collapse_tree_subtrees(pane_id, targets, cx);
            } else {
                self.expand_tree_subtrees(pane_id, targets, TREE_EXPAND_ALL_MAX_DEPTH, cx);
            }
            return;
        }

        if was_expanded {
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                for target in &targets {
                    tab.collapse_dir(target);
                }
            }
            crate::settings::schedule_session_save(cx);
            cx.notify();
        } else if targets.len() == 1 {
            let target = targets.into_iter().next().unwrap();
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                pane.active_tab_mut().expand_dir(target.clone());
            }
            self.ensure_subdir_loaded(pane_id, target, cx);
            crate::settings::schedule_session_save(cx);
            cx.notify();
        } else {
            self.expand_tree_subtrees(pane_id, targets, 1, cx);
        }
    }

    pub(crate) fn collapse_tree_subtrees(
        &mut self,
        pane_id: PaneId,
        dirs: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        self._expand_all_tasks.remove(&pane_id);
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            let tab = pane.active_tab_mut();
            for dir in &dirs {
                tab.collapse_dir_subtree(dir);
            }
        }
        crate::settings::schedule_session_save(cx);
        cx.notify();
    }

    pub(crate) fn expand_tree_subtrees(
        &mut self,
        pane_id: PaneId,
        root_dirs: Vec<PathBuf>,
        max_depth: usize,
        cx: &mut Context<Self>,
    ) {
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

        self.workspace.set_active_pane(pane_id);
        if max_depth == 0 || root_dirs.is_empty() {
            return;
        }
        let Some(pane) = self.workspace.pane(pane_id) else {
            return;
        };
        let tab = pane.active_tab();
        let tab_root_path = tab.path().to_path_buf();
        let sort_field = tab.sort_field();
        let sort_order = tab.sort_order();
        let show_hidden = tab.show_hidden();
        let show_dotfiles = tab.show_dotfiles();

        let task = cx.spawn(async move |this, cx| {
            let expanded = cx
                .background_spawn(async move {
                    let mut queue = std::collections::VecDeque::new();
                    for root_dir in root_dirs {
                        queue.push_back((root_dir, 1usize));
                    }
                    let mut results: Vec<(PathBuf, Vec<FileEntry>)> = Vec::new();
                    let mut visited: HashSet<PathBuf> = HashSet::new();

                    while let Some((dir, depth)) = queue.pop_front() {
                        if results.len() >= TREE_EXPAND_ALL_MAX_DIRS {
                            break;
                        }
                        if !visited.insert(dir.clone()) {
                            continue;
                        }
                        let listed = if let Some((archive, inner)) = crate::archive_view::split(&dir)
                        {
                            crate::archive_view::list_inside(&archive, &inner).map(|mut entries| {
                                if !show_dotfiles {
                                    entries.retain(|e| !e.is_dotfile());
                                }
                                sort_entries(&mut entries, sort_field, sort_order);
                                entries
                            })
                        } else {
                            fe_win::list_directory(
                                &dir,
                                sort_field,
                                sort_order,
                                show_hidden,
                                show_dotfiles,
                            )
                        };

                        if let Ok(entries) = listed {
                            if depth < max_depth {
                                for entry in &entries {
                                    if entry.is_dir()
                                        && (entry.attrs_value() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
                                    {
                                        queue.push_back((entry.path().to_path_buf(), depth + 1));
                                    }
                                }
                            }
                            results.push((dir, entries));
                        }
                    }
                    results
                })
                .await;

            let _ = this.update(cx, |shell, cx| {
                shell._expand_all_tasks.remove(&pane_id);
                let still_same_root = shell
                    .workspace
                    .pane(pane_id)
                    .is_some_and(|p| p.active_tab().path() == tab_root_path);
                if !still_same_root {
                    return;
                }
                let any_expanded = !expanded.is_empty();
                for (dir, entries) in expanded {
                    shell.subdir_cache.insert(dir.clone(), entries);
                    if let Some(pane) = shell.workspace.pane_mut(pane_id) {
                        pane.active_tab_mut().expand_dir(dir);
                    }
                }
                if any_expanded {
                    crate::settings::schedule_session_save(cx);
                }
                cx.notify();
            });
        });

        self._expand_all_tasks.insert(pane_id, task);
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
        let before = self.snapshot_selection(pane_id);

        let allows_multi = self.allows_multi_select();

        // Ctrl+click toggles selection without collapsing open columns.
        if modifiers.control || modifiers.platform {
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                tab.set_active_column(column_index);
                if allows_multi {
                    tab.toggle_select(path);
                } else if tab.selected_paths().len() == 1 && tab.selected_paths().contains(&path) {
                    tab.set_selected_path(None);
                } else {
                    tab.set_selected_path(Some(path));
                }
            }
            self.record_selection_undo(pane_id, before);
            self.schedule_preview_upgrade(cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }

        // Shift+click range-selects within this column without collapsing open columns.
        if modifiers.shift && allows_multi {
            let ordered = self.column_entry_paths(pane_id, column_index);
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                tab.set_active_column(column_index);
                tab.select_range(&ordered, &path);
            }
            self.record_selection_undo(pane_id, before);
            self.schedule_preview_upgrade(cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }

        let was_only_selected = before
            .as_ref()
            .is_some_and(|(_, paths, _)| paths.len() == 1 && paths[0] == path);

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
        self.record_selection_undo(pane_id, before);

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
            self.ensure_subdir_loaded(pane_id, path.clone(), cx);
            crate::settings::schedule_session_save(cx);
        }
        if was_only_selected && self.inline_rename.is_none() {
            self.schedule_slow_rename(pane_id, path, window, cx);
        } else {
            self.pending_slow_rename = None;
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
        crate::settings::schedule_session_save(cx);
        cx.notify();
    }

    fn cleanup_closed_pane(&mut self, pane_id: PaneId) {
        self.watches.remove(&pane_id);
        self.listings.remove(&pane_id);
        self.scroll_handles.remove(&pane_id);
        self.grid_scroll_handles.remove(&pane_id);
        self.col_scroll_handles.retain(|&(pid, _), _| pid != pane_id);
        self.miller_scroll_handles.remove(&pane_id);
        self.pane_widths.remove(&pane_id);
        self.pane_body_bounds.remove(&pane_id);
        self.pane_tab_bar_bounds.remove(&pane_id);
        self.pane_tab_bounds.remove(&pane_id);
        self.pane_item_bounds.remove(&pane_id);
        self.load_cancels.remove(&pane_id);
        self._load_tasks.remove(&pane_id);
        self._expand_all_tasks.remove(&pane_id);
        if self.address_bar.as_ref().is_some_and(|b| b.pane_id == pane_id) {
            self.address_bar = None;
        }
        if self
            .open_crumb_dropdown
            .as_ref()
            .is_some_and(|(pid, _)| *pid == pane_id)
        {
            self.open_crumb_dropdown = None;
        }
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
            self.cleanup_closed_pane(pane_id);
            self.sync_branch_states(true, cx);
            self.schedule_preview_upgrade(cx);
            crate::settings::schedule_session_save(cx);
            cx.notify();
        } else if tab_closed {
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn close_other_tabs_in(
        &mut self,
        pane_id: PaneId,
        keep_index: usize,
        cx: &mut Context<Self>,
    ) {
        let (any_closed, active_changed) = self.workspace.close_other_tabs(pane_id, keep_index);
        if active_changed {
            self.reload_pane_and_watch(pane_id, cx);
        } else if any_closed {
            crate::settings::schedule_session_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn close_tabs_to_right_in(
        &mut self,
        pane_id: PaneId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let (any_closed, active_changed) = self.workspace.close_tabs_to_right(pane_id, index);
        if active_changed {
            self.reload_pane_and_watch(pane_id, cx);
        } else if any_closed {
            crate::settings::schedule_session_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn close_tabs_to_left_in(
        &mut self,
        pane_id: PaneId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let (any_closed, active_changed) = self.workspace.close_tabs_to_left(pane_id, index);
        if active_changed {
            self.reload_pane_and_watch(pane_id, cx);
        } else if any_closed {
            crate::settings::schedule_session_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn close_pane_by_id(&mut self, pane_id: PaneId, cx: &mut Context<Self>) {
        if self.workspace.close_pane(pane_id) {
            self.cleanup_closed_pane(pane_id);
            self.sync_branch_states(true, cx);
            self.schedule_preview_upgrade(cx);
            crate::settings::schedule_session_save(cx);
            cx.notify();
        }
    }

    pub(crate) fn close_other_panes(&mut self, keep_pane: PaneId, cx: &mut Context<Self>) {
        let removed = self.workspace.close_other_panes(keep_pane);
        if !removed.is_empty() {
            for pid in removed {
                self.cleanup_closed_pane(pid);
            }
            self.sync_branch_states(true, cx);
            self.schedule_preview_upgrade(cx);
            crate::settings::schedule_session_save(cx);
            cx.notify();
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

    pub(crate) fn apply_view_settings_update(
        &mut self,
        target_path: &Path,
        scope: FolderViewUpdateScope,
        cx: &mut Context<Self>,
    ) {
        let target_key = normalize_folder_key(target_path);
        let new_settings = scope.settings();
        let pane_ids = self.workspace.pane_ids();
        let mut panes_to_reload = Vec::new();
        let mut panes_to_resort = Vec::new();
        let mut global_listing_changed = false;

        for pane_id in pane_ids {
            let Some(pane) = self.workspace.pane_mut(pane_id) else {
                continue;
            };
            let active_idx = pane.active_tab_index();
            for (idx, tab) in pane.tabs_mut().iter_mut().enumerate() {
                if VirtualLocation::from_path(tab.path()) == Some(VirtualLocation::Home) {
                    continue;
                }
                let matches = match scope {
                    FolderViewUpdateScope::Global(_) => {
                        crate::settings::is_using_global_view(tab.path(), cx)
                            && tab.session_global_view().is_none()
                    }
                    FolderViewUpdateScope::PerFolder(_) => {
                        normalize_folder_key(tab.path()) == target_key
                    }
                };
                if !matches {
                    continue;
                }
                let prev = tab.view_settings();
                tab.apply_view_settings(new_settings);
                if idx == active_idx {
                    if prev.show_hidden != new_settings.show_hidden
                        || prev.show_dotfiles != new_settings.show_dotfiles
                    {
                        panes_to_reload.push(pane_id);
                        if matches!(scope, FolderViewUpdateScope::Global(_)) {
                            global_listing_changed = true;
                        }
                    } else if prev.sort_field != new_settings.sort_field
                        || prev.sort_order != new_settings.sort_order
                    {
                        panes_to_resort.push((pane_id, new_settings.sort_field, new_settings.sort_order));
                    }
                }
            }
        }

        for pane_id in panes_to_reload {
            self.reload_pane(pane_id, cx);
            self.refresh_open_subdirs(pane_id, cx);
        }
        for (pane_id, field, order) in panes_to_resort {
            let is_sort_locked = self
                .workspace
                .pane(pane_id)
                .and_then(|p| VirtualLocation::from_path(p.active_tab().path()))
                .is_some_and(VirtualLocation::is_sort_locked);
            if !is_sort_locked {
                if let Some(listing) = self.listings.get_mut(&pane_id) {
                    sort_entries(&mut listing.entries, field, order);
                }
            }
            for entries in self.subdir_cache.values_mut() {
                sort_entries(entries, field, order);
            }
        }
        if global_listing_changed {
            self.refresh_home_widgets(cx);
        }
        cx.notify();
    }

    pub(crate) fn update_active_folder_view_live(
        &mut self,
        persist: bool,
        f: impl FnOnce(&mut FolderViewSettings),
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        let Some(path) = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().path().to_path_buf())
        else {
            return;
        };
        if VirtualLocation::from_path(&path) == Some(VirtualLocation::Home) {
            return;
        }
        let scope = crate::settings::update_folder_view_with_persist(&path, persist, cx, f);
        // If Customize View… updated Global icon sizes/spacings while the active tab has a
        // temporary session_global_view override, mirror the new icon sizes/spacings onto it
        // so live slider drags reflect immediately without wiping the tab's temporary view mode/sort.
        if let FolderViewUpdateScope::Global(global) = scope {
            let mut updated_session_views = false;
            for pid in self.workspace.pane_ids() {
                if let Some(pane) = self.workspace.pane_mut(pid) {
                    for tab in pane.tabs_mut() {
                        if let Some(mut sess) = tab.session_global_view() {
                            sess.large_icons_size = global.large_icons_size;
                            sess.large_icons_spacing = global.large_icons_spacing;
                            sess.icons_size = global.icons_size;
                            sess.icons_spacing = global.icons_spacing;
                            sess.small_icons_spacing = global.small_icons_spacing;
                            tab.set_session_global_view(Some(sess));
                            updated_session_views = true;
                            if crate::settings::is_using_global_view(tab.path(), cx) {
                                tab.apply_view_settings(sess);
                            }
                        }
                    }
                }
            }
            if persist && updated_session_views {
                crate::settings::schedule_session_save(cx);
            }
        }
        self.apply_view_settings_update(&path, scope, cx);
        crate::windows::sync_other_windows_views(cx.entity_id(), &path, scope, cx);
    }

    fn mutate_pane_folder_view(
        &mut self,
        pane_id: PaneId,
        f: impl FnOnce(&mut FolderViewSettings),
        cx: &mut Context<Self>,
    ) -> Option<FolderViewUpdateScope> {
        let path = self.workspace.pane(pane_id)?.active_tab().path().to_path_buf();
        if VirtualLocation::from_path(&path) == Some(VirtualLocation::Home) {
            return None;
        }

        // When Global View Settings is active on this folder, changes apply only to this
        // tab's temporary session view (persisting as you navigate global-mode folders in
        // this tab until the tab/pane/window closes, without altering saved global defaults).
        if crate::settings::is_using_global_view(&path, cx) {
            let pane = self.workspace.pane_mut(pane_id)?;
            let tab = pane.active_tab_mut();
            let prev = tab.view_settings();
            let mut next = tab.session_global_view().unwrap_or(prev);
            f(&mut next);
            next.clamp_in_place();
            tab.set_session_global_view(Some(next));
            tab.apply_view_settings(next);

            if prev.show_hidden != next.show_hidden || prev.show_dotfiles != next.show_dotfiles {
                self.reload_pane(pane_id, cx);
                self.refresh_open_subdirs(pane_id, cx);
            } else if prev.sort_field != next.sort_field || prev.sort_order != next.sort_order {
                let is_sort_locked = VirtualLocation::from_path(&path)
                    .is_some_and(VirtualLocation::is_sort_locked);
                if !is_sort_locked {
                    if let Some(listing) = self.listings.get_mut(&pane_id) {
                        sort_entries(&mut listing.entries, next.sort_field, next.sort_order);
                    }
                }
                for entries in self.subdir_cache.values_mut() {
                    sort_entries(entries, next.sort_field, next.sort_order);
                }
            }
            crate::settings::schedule_session_save(cx);
            cx.notify();
            return Some(FolderViewUpdateScope::Global(next));
        }

        let scope = crate::settings::update_folder_view(&path, cx, f);
        self.apply_view_settings_update(&path, scope, cx);
        crate::windows::sync_other_windows_views(cx.entity_id(), &path, scope, cx);
        Some(scope)
    }

    pub(crate) fn toggle_use_global_view_settings(&mut self, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        let (path, current_settings, session_global) = {
            let tab = self.workspace.active_pane().active_tab();
            (
                tab.path().to_path_buf(),
                tab.view_settings(),
                tab.session_global_view(),
            )
        };
        if VirtualLocation::from_path(&path) == Some(VirtualLocation::Home) {
            return;
        }
        let currently_global = crate::settings::is_using_global_view(&path, cx);
        let next_use_global = !currently_global;
        let resolved = crate::settings::set_use_global_view_with_seed(
            &path,
            next_use_global,
            current_settings,
            cx,
        );
        let effective_for_active = if next_use_global {
            session_global.unwrap_or(resolved)
        } else {
            resolved
        };
        let scope = FolderViewUpdateScope::PerFolder(resolved);
        self.apply_view_settings_update(&path, scope, cx);
        if next_use_global {
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                let tab = pane.active_tab_mut();
                let prev = tab.view_settings();
                tab.apply_view_settings(effective_for_active);
                if prev.show_hidden != effective_for_active.show_hidden
                    || prev.show_dotfiles != effective_for_active.show_dotfiles
                {
                    self.reload_pane(pane_id, cx);
                    self.refresh_open_subdirs(pane_id, cx);
                } else if prev.sort_field != effective_for_active.sort_field
                    || prev.sort_order != effective_for_active.sort_order
                {
                    if let Some(listing) = self.listings.get_mut(&pane_id) {
                        sort_entries(
                            &mut listing.entries,
                            effective_for_active.sort_field,
                            effective_for_active.sort_order,
                        );
                    }
                }
            }
            cx.notify();
        }
        crate::windows::sync_other_windows_views(cx.entity_id(), &path, scope, cx);
    }

    pub(crate) fn set_current_view_as_global_default(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        let (path, settings) = {
            let tab = self.workspace.active_pane().active_tab();
            (tab.path().to_path_buf(), tab.view_settings())
        };
        if VirtualLocation::from_path(&path) == Some(VirtualLocation::Home) {
            return;
        }
        let saved = crate::settings::set_global_view_settings(settings, cx);
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_session_global_view(None);
        }
        crate::settings::schedule_session_save(cx);
        let scope = FolderViewUpdateScope::Global(saved);
        self.apply_view_settings_update(&path, scope, cx);
        crate::windows::sync_other_windows_views(cx.entity_id(), &path, scope, cx);
        window.push_notification("Saved current view as global default.", cx);
    }

    fn is_pane_sort_locked(&self, pane_id: PaneId) -> bool {
        self.workspace
            .pane(pane_id)
            .and_then(|p| VirtualLocation::from_path(p.active_tab().path()))
            .is_some_and(VirtualLocation::is_sort_locked)
    }

    pub(crate) fn toggle_sort(&mut self, pane_id: PaneId, field: SortField, cx: &mut Context<Self>) {
        if self.is_pane_sort_locked(pane_id) {
            return;
        }
        self.workspace.set_active_pane(pane_id);
        self.mutate_pane_folder_view(
            pane_id,
            |s| {
                if s.sort_field == field {
                    s.sort_order = s.sort_order.toggled();
                } else {
                    s.sort_field = field;
                    s.sort_order = SortOrder::Asc;
                }
            },
            cx,
        );
    }

    pub(crate) fn set_sort_field(&mut self, field: SortField, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if self.is_pane_sort_locked(pane_id) {
            return;
        }
        self.mutate_pane_folder_view(pane_id, |s| s.sort_field = field, cx);
    }

    pub(crate) fn set_sort_order(&mut self, order: SortOrder, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if self.is_pane_sort_locked(pane_id) {
            return;
        }
        self.mutate_pane_folder_view(pane_id, |s| s.sort_order = order, cx);
    }

    pub(crate) fn set_group_by(&mut self, group_by: GroupBy, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        self.mutate_pane_folder_view(pane_id, |s| s.group_by = group_by, cx);
    }

    pub(crate) fn set_group_order(&mut self, order: SortOrder, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        self.mutate_pane_folder_view(pane_id, |s| s.group_order = order, cx);
    }

    pub(crate) fn set_view_mode(
        &mut self,
        mode: ViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        if self
            .mutate_pane_folder_view(pane_id, |s| s.view_mode = mode, cx)
            .is_some()
            && mode == ViewMode::Columns
        {
            self.scroll_miller_to_right(pane_id, window);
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
            .filter(|e| {
                (filter.is_empty() || filter.matches(e))
                    && self.picker.as_ref().is_none_or(|p| p.allows_entry(e))
            })
            .cloned()
            .collect();

        let Some(pane) = self.workspace.pane(pane_id) else {
            return filtered.into_iter().map(|e| e.path().to_path_buf()).collect();
        };
        let tab = pane.active_tab();
        let view_mode = tab.view_mode();
        let group_by = tab.group_by();
        let group_order = tab.group_order();
        let collapsed = tab.collapsed_groups();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        let rows = build_display_rows(&filtered, group_by, group_order, now_ms, collapsed);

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
                            if self.is_picture_media_entry(&entry) {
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
        if !matches!(
            mode,
            ViewMode::LargeIcons | ViewMode::Icons | ViewMode::SmallIcons
        ) {
            return 1;
        }
        let metrics = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().view_settings().icon_grid_metrics(mode))
            .unwrap_or_else(|| FolderViewSettings::default().icon_grid_metrics(mode));
        let tile_w = metrics.tile_w;
        let min_gap = metrics.min_gap;
        let pane_w = self
            .pane_widths
            .get(&pane_id)
            .map(|c| c.get())
            .unwrap_or(1024.0);
        let inner_w = (pane_w - 24.0).max(tile_w);
        (((inner_w + min_gap) / (tile_w + min_gap)).floor() as usize).max(1)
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
        if let Some(p) = self.picker.as_ref() {
            p.touched.set(true);
        }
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

    pub(crate) fn snapshot_selection(
        &self,
        pane_id: PaneId,
    ) -> Option<(PathBuf, Vec<PathBuf>, Option<PathBuf>)> {
        let tab = self.workspace.pane(pane_id)?.active_tab();
        let mut paths: Vec<PathBuf> = tab.selected_paths().iter().cloned().collect();
        paths.sort();
        Some((
            tab.path().to_path_buf(),
            paths,
            tab.selected_path().map(Path::to_path_buf),
        ))
    }

    pub(crate) fn record_selection_undo(
        &mut self,
        pane_id: PaneId,
        before: Option<(PathBuf, Vec<PathBuf>, Option<PathBuf>)>,
    ) {
        let Some((before_dir, before_paths, before_primary)) = before else {
            return;
        };
        let Some((after_dir, after_paths, after_primary)) = self.snapshot_selection(pane_id) else {
            return;
        };
        if before_dir != after_dir || (before_paths == after_paths && before_primary == after_primary) {
            return;
        }
        self.undo_stack.push(fe_core::UndoOp::Selection {
            pane_id: pane_id.0,
            dir: after_dir,
            before: before_paths,
            before_primary,
            after: after_paths,
            after_primary,
        });
    }

    pub(crate) fn restore_selection_from_undo(
        &mut self,
        preferred_pane: PaneId,
        dir: &Path,
        paths: &[PathBuf],
        primary: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let target_pane = if self
            .workspace
            .pane(preferred_pane)
            .is_some_and(|p| p.active_tab().path() == dir)
        {
            Some(preferred_pane)
        } else {
            self.workspace.pane_ids().into_iter().find(|&pid| {
                self.workspace
                    .pane(pid)
                    .is_some_and(|p| p.active_tab().path() == dir)
            })
        };
        let Some(pane_id) = target_pane else {
            return;
        };
        self.workspace.set_active_pane(pane_id);
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            let set: HashSet<PathBuf> = paths.iter().cloned().collect();
            let resolved_primary = primary.or_else(|| paths.first().cloned());
            pane.active_tab_mut()
                .set_selected_paths(set, resolved_primary);
        }
        self.schedule_preview_upgrade(cx);
        cx.notify();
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
        let before = self.snapshot_selection(pane_id);
        let plain_click = !modifiers.control && !modifiers.platform && !modifiers.shift;
        let was_only_selected = plain_click
            && before
                .as_ref()
                .is_some_and(|(_, paths, _)| paths.len() == 1 && paths[0] == path);
        let allows_multi = self.allows_multi_select();
        let ordered = if modifiers.shift && allows_multi {
            self.visible_entry_paths(pane_id)
        } else {
            Vec::new()
        };
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            let tab = pane.active_tab_mut();
            if modifiers.control || modifiers.platform {
                if allows_multi {
                    tab.toggle_select(path.clone());
                } else if tab.selected_paths().len() == 1 && tab.selected_paths().contains(&path) {
                    tab.set_selected_path(None);
                } else {
                    tab.set_selected_path(Some(path.clone()));
                }
            } else if modifiers.shift && allows_multi {
                tab.select_range(&ordered, &path);
            } else {
                tab.set_selected_path(Some(path.clone()));
            }
        }
        self.record_selection_undo(pane_id, before);
        if was_only_selected && self.inline_rename.is_none() {
            self.schedule_slow_rename(pane_id, path, window, cx);
        } else {
            self.pending_slow_rename = None;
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
            .filter(|e| {
                (filter.is_empty() || filter.matches(e))
                    && self.picker.as_ref().is_none_or(|p| p.allows_entry(e))
            })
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
            tab.group_order(),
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
                        .filter(|e| {
                            (name_filter.is_empty() || name_filter.matches(e))
                                && self.picker.as_ref().is_none_or(|p| p.allows_entry(e))
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        } else if let Some(dir) = tab.column_chain().get(col_ix - 1) {
            self.subdir_cache
                .get(dir)
                .map(|list| {
                    list.iter()
                        .filter(|e| self.picker.as_ref().is_none_or(|p| p.allows_entry(e)))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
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
            tab.group_order(),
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
        PhotoLayout::build(
            sections,
            inner_w,
            TARGET_ROW_H,
            |entry| self.is_picture_media_entry(entry),
            |entry| aspects_ref.get(entry.path()).copied().unwrap_or(1.0),
        )
    }

    pub(crate) fn is_picture_media_entry(&self, entry: &FileEntry) -> bool {
        !entry.is_dir()
            && (fe_win::is_picture_media(entry.extension())
                || self.shortcut_media.contains_key(entry.path()))
    }

    pub(crate) fn is_video_entry(&self, entry: &FileEntry) -> bool {
        !entry.is_dir()
            && (fe_win::is_video_ext(entry.extension())
                || self.shortcut_media.get(entry.path())
                    == Some(&fe_win::ShortcutMediaKind::Video))
    }

    /// Build the exact grouped tile rows and 4px unit offsets for `Icons` / `LargeIcons` view
    /// so vertical navigation and `scroll_to_item` match `views.rs` pixel-for-pixel.
    fn grid_tile_rows_for_pane(
        &self,
        pane_id: PaneId,
        mode: ViewMode,
    ) -> Vec<(usize, Vec<PathBuf>)> {
        let metrics = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().view_settings().icon_grid_metrics(mode))
            .unwrap_or_else(|| FolderViewSettings::default().icon_grid_metrics(mode));
        let header_units: usize = 9;
        let tile_row_units: usize = metrics.tile_row_units;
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
        let nav_mode = if nav_mode == SelectionNavMode::Extend && !self.allows_multi_select() {
            SelectionNavMode::Replace
        } else {
            nav_mode
        };
        let pane_id = self.workspace.active_pane_id();
        let before = if nav_mode != SelectionNavMode::FocusOnly {
            self.snapshot_selection(pane_id)
        } else {
            None
        };
        self.navigate_selection_inner(dir, nav_mode, window, cx);
        self.record_selection_undo(pane_id, before);
    }

    fn navigate_selection_inner(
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
                            crate::settings::schedule_session_save(cx);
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

        // Tree Details: rustyfiles navtree semantics for Left/Right (batching across selected folders).
        if mode == ViewMode::TreeDetails && matches!(dir, NavDir::Left | NavDir::Right) {
            if nav_mode != SelectionNavMode::Replace {
                return;
            }
            let rows = self.display_rows_for_pane(pane_id);
            let selected_paths = self
                .workspace
                .pane(pane_id)
                .map(|p| p.active_tab().selected_paths().clone())
                .unwrap_or_default();
            let selected_dirs: Vec<PathBuf> = if selected_paths.len() > 1 {
                rows.iter()
                    .filter_map(|r| match r {
                        DisplayRow::Entry { entry, .. }
                            if entry.is_dir() && selected_paths.contains(entry.path()) =>
                        {
                            Some(entry.path().to_path_buf())
                        }
                        _ => None,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let cur_row_ix = focused.as_deref().and_then(|f| {
                rows.iter().position(|r| match r {
                    DisplayRow::Entry { entry, .. } => entry.path() == f,
                    DisplayRow::GroupHeader { .. } => false,
                })
            });
            if dir == NavDir::Right {
                if !selected_dirs.is_empty() {
                    let to_expand: Vec<PathBuf> = selected_dirs
                        .into_iter()
                        .filter(|p| !expanded_dirs.contains(p))
                        .collect();
                    if !to_expand.is_empty() {
                        self.expand_tree_subtrees(pane_id, to_expand, 1, cx);
                        return;
                    }
                }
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
            // NavDir::Left in TreeDetails: collapse selected expanded folders, else collapse focused or jump to parent.
            if !selected_dirs.is_empty() {
                let to_collapse: Vec<PathBuf> = selected_dirs
                    .into_iter()
                    .filter(|p| expanded_dirs.contains(p))
                    .collect();
                if !to_collapse.is_empty() {
                    if let Some(pane) = self.workspace.pane_mut(pane_id) {
                        let tab = pane.active_tab_mut();
                        for path in &to_collapse {
                            tab.collapse_dir(path);
                        }
                    }
                    crate::settings::schedule_session_save(cx);
                    cx.notify();
                    return;
                }
            }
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

        // Icons / LargeIcons / SmallIcons: rustyfiles grid_vertical across groups + exact 4px-unit scrolling.
        if matches!(
            mode,
            ViewMode::Icons | ViewMode::LargeIcons | ViewMode::SmallIcons
        ) {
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
        let before = self.snapshot_selection(pane_id);
        let allows_multi = self.allows_multi_select();
        let changed = self.workspace.pane_mut(pane_id).is_some_and(|p| {
            let tab = p.active_tab_mut();
            if allows_multi {
                tab.toggle_focused_selection()
            } else if let Some(focused) = tab.focused_path().map(Path::to_path_buf) {
                if tab.selected_paths().len() == 1 && tab.selected_paths().contains(&focused) {
                    tab.set_selected_path(None);
                } else {
                    tab.set_selected_path(Some(focused));
                }
                true
            } else {
                false
            }
        });
        if changed {
            self.record_selection_undo(pane_id, before);
            self.schedule_preview_upgrade(cx);
            cx.notify();
        }
    }

    pub(crate) fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.as_ref().is_some_and(|p| p.req.multi)
            && self.selected_paths_in_active_pane().len() > 1
        {
            crate::picker::accept(self, window, cx);
            return;
        }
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
            if self.picker.is_some() {
                crate::picker::accept(self, window, cx);
            }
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

    fn reload_virtual_location_panes(
        &mut self,
        loc: VirtualLocation,
        source: HomeWidgetSource,
        cx: &mut Context<Self>,
    ) {
        let loc_path = loc.path();
        self.home_widget_entries.remove(&loc_path);
        self.home_widget_loading.remove(&loc_path);
        self.ensure_home_widget_loaded(&source, cx);
        for pane_id in self.workspace.pane_ids() {
            if self
                .workspace
                .pane(pane_id)
                .is_some_and(|p| p.active_tab().path() == loc_path.as_path())
            {
                self.reload_pane(pane_id, cx);
            }
        }
    }

    pub(crate) fn remove_from_recent(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || self.dry_run {
            return;
        }
        let this = cx.entity().downgrade();
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        fe_win::sta::run(move |_| {
            for path in &paths {
                if let Err(err) = fe_win::remove_from_recent(path) {
                    log::warn!("remove_from_recent({path:?}) failed: {err}");
                }
            }
            let _ = tx.send(());
        });
        cx.spawn(async move |_, cx| {
            if cx.background_spawn(async move { rx.recv().ok() }).await.is_some() {
                let _ = this.update(cx, |shell, cx| {
                    shell.reload_virtual_location_panes(
                        VirtualLocation::Recent,
                        HomeWidgetSource::Recent,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub(crate) fn remove_from_frequent(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || self.dry_run {
            return;
        }
        let this = cx.entity().downgrade();
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        fe_win::sta::run(move |_| {
            for path in &paths {
                if let Err(err) = fe_win::remove_from_frequent(path) {
                    log::warn!("remove_from_frequent({path:?}) failed: {err}");
                }
            }
            let _ = tx.send(());
        });
        cx.spawn(async move |_, cx| {
            if cx.background_spawn(async move { rx.recv().ok() }).await.is_some() {
                let _ = this.update(cx, |shell, cx| {
                    shell.reload_virtual_location_panes(
                        VirtualLocation::Frequent,
                        HomeWidgetSource::Frequent,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    fn sync_jump_list(&self) {
        if self.dry_run {
            return;
        }
        let items: Vec<(String, PathBuf)> = self
            .quick_access
            .iter()
            .map(|item| (item.name().to_string(), item.path().to_path_buf()))
            .collect();
        fe_win::sta::run(move |_| {
            if let Err(err) = fe_win::jump_list::update(&items) {
                log::warn!("jump_list::update failed: {err}");
            }
        });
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
                    shell.quick_access_loaded = true;
                    shell.sync_quick_access_panes(false);
                    shell.sync_jump_list();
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
        self.sync_jump_list();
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

    fn sync_quick_access_panes(&mut self, prune: bool) {
        let qa_order: Vec<String> = self
            .quick_access
            .iter()
            .map(|q| q.path().to_string_lossy().to_ascii_lowercase())
            .collect();
        for pid in self.workspace.pane_ids() {
            let is_qa = self
                .workspace
                .pane(pid)
                .is_some_and(|p| {
                    VirtualLocation::from_path(p.active_tab().path())
                        == Some(VirtualLocation::QuickAccess)
                });
            if is_qa {
                if let Some(listing) = self.listings.get_mut(&pid) {
                    if prune {
                        listing.entries.retain(|e| {
                            let key = e.path().to_string_lossy().to_ascii_lowercase();
                            qa_order.iter().any(|p| p == &key)
                        });
                    }
                    listing.entries.sort_by_key(|e| {
                        let key = e.path().to_string_lossy().to_ascii_lowercase();
                        qa_order.iter().position(|p| p == &key).unwrap_or(usize::MAX)
                    });
                }
            }
        }
        self.apply_quick_access_custom_names_to_panes();
    }

    pub(crate) fn apply_quick_access_custom_names_to_panes(&mut self) {
        for pid in self.workspace.pane_ids() {
            let is_qa = self.workspace.pane(pid).is_some_and(|p| {
                VirtualLocation::from_path(p.active_tab().path())
                    == Some(VirtualLocation::QuickAccess)
            });
            if !is_qa {
                continue;
            }
            if let Some(listing) = self.listings.get_mut(&pid) {
                for entry in &mut listing.entries {
                    let key = normalize_folder_key(entry.path());
                    let custom = self
                        .quick_access_custom
                        .get(&key)
                        .and_then(|c| c.display_name.as_deref())
                        .map(str::trim)
                        .filter(|name| !name.is_empty());
                    if let Some(name) = custom {
                        entry.set_label(Some(Arc::from(name)));
                    } else if self.quick_access_loaded {
                        let original = self
                            .quick_access
                            .iter()
                            .find(|q| normalize_folder_key(q.path()) == key)
                            .map(|q| q.name());
                        match original {
                            Some(orig) if orig != entry.name() => {
                                entry.set_label(Some(Arc::from(orig)));
                            }
                            _ => {
                                entry.set_label(None);
                            }
                        }
                    }
                }
            }
        }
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
        self.sync_quick_access_panes(false);
        self.sync_jump_list();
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
        let key = normalize_folder_key(path);
        if self
            .quick_access_customize
            .as_ref()
            .is_some_and(|state| state.key == key)
        {
            self.quick_access_customize = None;
        }
        let cleared = self.quick_access_custom.remove(&key).is_some();
        if cleared {
            self.persist_app_settings(true, cx);
            crate::windows::sync_quick_access_custom(&self.quick_access_custom, cx.entity_id(), cx);
        }
        self.sync_quick_access_panes(true);
        self.sync_jump_list();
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
        self.persist_app_settings(true, cx);
        cx.notify();
    }

    pub(crate) fn set_show_hidden(&mut self, show_hidden: bool, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        self.mutate_pane_folder_view(pane_id, |s| s.show_hidden = show_hidden, cx);
    }

    pub(crate) fn set_show_dotfiles(&mut self, show_dotfiles: bool, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        self.mutate_pane_folder_view(pane_id, |s| s.show_dotfiles = show_dotfiles, cx);
    }

    pub(crate) fn set_show_file_extensions(
        &mut self,
        show_file_extensions: bool,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        self.mutate_pane_folder_view(pane_id, |s| s.show_extensions = show_file_extensions, cx);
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

    pub(crate) fn tab_display_title(drives: &[DriveInfo], tab: &fe_core::PaneTab) -> String {
        let tab_path = tab.path().to_string_lossy();
        let tab_norm = tab_path.trim_end_matches(['\\', '/']);
        if let Some(drive) = drives.iter().find(|drive| {
            drive
                .root()
                .to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .eq_ignore_ascii_case(tab_norm)
        }) {
            return drive.display_name();
        }
        tab.title()
    }

    #[allow(dead_code)]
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
            let view_state = shell.read(cx).menu_view_state(cx);

            dialog
                .title("Command palette")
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
                                .label(if view_state.sidebar_open {
                                    "View: Hide navigation pane (Ctrl+B)"
                                } else {
                                    "View: Show navigation pane (Ctrl+B)"
                                })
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
                                .label(if view_state.right_panel_open {
                                    "View: Hide preview & details (Alt+Shift+P)"
                                } else {
                                    "View: Show preview & details (Alt+Shift+P)"
                                })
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
                                .label(if view_state.status_bar_open {
                                    "View: Hide status bar"
                                } else {
                                    "View: Show status bar"
                                })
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
                                    "File operations: Disable dry-run mode (real disk operations)"
                                } else {
                                    "File operations: Enable dry-run mode (simulate without disk writes)"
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
                                .label("View: Split active pane horizontally (Ctrl+\\)")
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
                                .label("View: Split active pane vertically (Ctrl+Shift+\\)")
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
                                .label(if view_state.show_hidden {
                                    "Files: Hide hidden files (Ctrl+H)"
                                } else {
                                    "Files: Show hidden files (Ctrl+H)"
                                })
                                .on_click(move |_, _, cx| {
                                    shell_hidden.update(cx, |this, cx| {
                                        let current = this.workspace.active_pane().active_tab().show_hidden();
                                        this.set_show_hidden(!current, cx);
                                    });
                                }),
                        )),
                )
                .footer(
                    DialogFooter::new().child(
                        Button::new("cmd-close")
                            .primary()
                            .label("Close")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                                window.refresh();
                            }),
                    ),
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
                    .size(px(self.right_panel_width))
                    .size_range(px(MIN_RIGHT_PANEL_WIDTH)..px(MAX_RIGHT_PANEL_WIDTH))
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
        if window.is_window_active() && self.window_hwnd != 0 {
            fe_win::fileops::set_dialog_owner(self.window_hwnd);
        }
        if let Some(seq) = self.cut_clipboard_seq {
            if fe_win::clipboard::sequence() != seq {
                self.cut_paths.clear();
                self.cut_clipboard_seq = None;
            }
        }
        if self.picker.is_some() {
            crate::picker::sync_selection(self, window, cx);
        }
        self.sync_search_dir(window, cx);
        let classic_status_bar_visible = self.picker.is_none()
            && self.workspace.status_bar_visible()
            && self.workspace.status_bar_style() == StatusBarStyle::Classic;

        v_flex()
            .id("explorer-shell")
            .when(self.quick_access_customize.is_none(), |d| {
                d.key_context("ExplorerList")
            })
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
                if ev.keystroke.key.as_str() == "escape" {
                    let picker_open = this
                        .quick_access_customize
                        .as_ref()
                        .is_some_and(|state| state.picker_open);
                    if picker_open {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.cancel_quick_access_icon_picker(window, cx);
                        return;
                    }
                    if this.quick_access_customize.is_some() {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.close_quick_access_customize(window, cx);
                        return;
                    }
                }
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
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerHome, _, cx| {
                this.workspace.toggle_explorer_home();
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerFavorites, _, cx| {
                this.workspace.toggle_explorer_favorites();
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerRecent, _, cx| {
                this.workspace.toggle_explorer_recent();
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerFrequent, _, cx| {
                this.workspace.toggle_explorer_frequent();
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerRecycleBin, _, cx| {
                this.workspace.toggle_explorer_recycle_bin();
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerQuickAccess, _, cx| {
                this.workspace.toggle_explorer_quick_access();
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorerThisPc, _, cx| {
                this.workspace.toggle_explorer_this_pc();
                this.persist_app_settings(false, cx);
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
            .on_action(cx.listener(|this, _: &GroupAscending, _, cx| {
                this.set_group_order(SortOrder::Asc, cx);
            }))
            .on_action(cx.listener(|this, _: &GroupDescending, _, cx| {
                this.set_group_order(SortOrder::Desc, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleRightPanel, _, cx| {
                this.workspace.toggle_right_panel();
                this.schedule_preview_upgrade(cx);
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleStatusBar, _, cx| {
                this.workspace.toggle_status_bar();
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleTabBar, _, cx| {
                this.workspace.toggle_tab_bar();
                this.persist_app_settings(false, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &TogglePathBar, _, cx| {
                this.workspace.toggle_path_bar();
                this.persist_app_settings(false, cx);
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
            .on_action(cx.listener(|this, _: &ViewAsSmallIcons, window, cx| {
                this.set_view_mode(ViewMode::SmallIcons, window, cx);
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
            .on_action(cx.listener(|this, _: &ToggleUseGlobalViewSettings, _, cx| {
                this.toggle_use_global_view_settings(cx);
            }))
            .on_action(cx.listener(|this, _: &SetAsGlobalViewDefault, window, cx| {
                this.set_current_view_as_global_default(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CustomizeView, window, cx| {
                this.open_customize_view_dialog(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBottomPanel, _, cx| {
                this.workspace.toggle_status_bar();
                this.persist_app_settings(false, cx);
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
                if this.quick_access_customize.is_some() {
                    return;
                }
                this.go_back(window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoForward, window, cx| {
                if this.quick_access_customize.is_some() {
                    return;
                }
                this.go_forward(window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoUp, window, cx| {
                if this.inline_rename.is_some()
                    || this.search_editing
                    || this.address_bar.is_some()
                    || this.quick_access_customize.is_some()
                    || this.picker.as_ref().is_some_and(|p| {
                        p.name_input.read(cx).focus_handle(cx).is_focused(window)
                    })
                {
                    return;
                }
                this.go_up(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                this.refresh_all(cx);
            }))
            .on_action(cx.listener(|this, _: &FocusAddressBar, window, cx| {
                let pane_id = this.workspace.active_pane_id();
                this.open_address_bar(pane_id, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.activate_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleHiddenFiles, _, cx| {
                let current = this.workspace.active_pane().active_tab().show_hidden();
                this.set_show_hidden(!current, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleDotfiles, _, cx| {
                let current = this.workspace.active_pane().active_tab().show_dotfiles();
                this.set_show_dotfiles(!current, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFileExtensions, _, cx| {
                let current = this.workspace.active_pane().active_tab().show_extensions();
                this.set_show_file_extensions(!current, cx);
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
                if !this.allows_multi_select() {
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
                let before = this.snapshot_selection(pane_id);
                if let Some(pane) = this.workspace.pane_mut(pane_id) {
                    pane.active_tab_mut().select_all(&paths);
                }
                this.record_selection_undo(pane_id, before);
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
                if this.picker.is_some() {
                    crate::picker::cancel(this, window, cx);
                    return;
                }
                let pane_id = this.workspace.active_pane_id();
                let before = this.snapshot_selection(pane_id);
                if let Some(pane) = this.workspace.pane_mut(pane_id) {
                    pane.active_tab_mut().clear_selection();
                }
                this.record_selection_undo(pane_id, before);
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
            .child(self.render_title_bar(window, cx))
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
            .when_some(crate::picker::render_picker_bar(self, window, cx), |this, bar| {
                this.child(bar)
            })
            .when(self.quick_access_customize.is_some(), |this| {
                this.child(Self::render_quick_access_customize_backdrop(cx))
                    .child(self.render_quick_access_customize(cx))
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
