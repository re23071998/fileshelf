//! GPUI drag-and-drop visuals, transfer resolution, and outbound external drag payload.
//!
//! Supports:
//! - In-app dragging of single or multi-selected items across panes, folders, breadcrumbs, and
//!   sidebar destinations (Move on same volume, Copy across volumes; Ctrl forces Copy, Shift
//!   forces Move).
//! - Dropping external files from Windows Explorer / other apps (`ExternalPaths`) into any folder,
//!   breadcrumb, sidebar item, or pane.
//! - Dragging real on-disk files out of the window to Windows Explorer / Desktop / other apps via
//!   GPUI's `ExternalDragPayload::Files`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use fe_core::PaneId;
use fe_win::Transfer;
use gpui_kit::component::{ActiveTheme, Icon, IconName, h_flex};
use gpui_kit::*;

use crate::archive_view;
use crate::shell::ExplorerShell;

/// Payload carried by an in-app GPUI drag of one or more file/folder entries.
#[derive(Clone)]
pub(crate) struct DraggedItems {
    pub paths: Vec<PathBuf>,
    pub primary_name: String,
    pub is_dir: bool,
    pub icon: Option<Arc<RenderImage>>,
}

impl DraggedItems {
    /// Build a drag payload for `item_path`. If `item_path` is part of the current selection,
    /// drags the entire selection; otherwise drags only `item_path`.
    pub(crate) fn from_selection(
        selected: &HashSet<PathBuf>,
        item_path: &Path,
        item_name: String,
        is_dir: bool,
        _source_pane: PaneId,
        icon: Option<Arc<RenderImage>>,
    ) -> Self {
        let paths = if selected.contains(item_path) && selected.len() > 1 {
            let mut list: Vec<PathBuf> = selected.iter().cloned().collect();
            list.sort();
            list
        } else {
            vec![item_path.to_path_buf()]
        };
        Self {
            paths,
            primary_name: item_name,
            is_dir,
            icon,
        }
    }

    /// Build an outbound platform drag payload when the pointer leaves the window.
    /// For items inside an archive, starts a deferred OLE drag (`drag_out_deferred`) on the drag
    /// STA lane so members are extracted on demand when dropped in Explorer/Desktop.
    pub(crate) fn to_external_payload(&self) -> Option<ExternalDragPayload> {
        if self.paths.is_empty() {
            return None;
        }
        let archive_members: Vec<(PathBuf, PathBuf)> = self
            .paths
            .iter()
            .filter_map(|p| archive_view::split_inside(p))
            .collect();
        if !archive_members.is_empty() {
            if archive_members.len() == self.paths.len() {
                let archive = archive_members[0].0.clone();
                if archive_members.iter().all(|(a, _)| a == &archive) {
                    let inners: Vec<PathBuf> =
                        archive_members.into_iter().map(|(_, i)| i).collect();
                    let ready = std::thread::spawn(move || {
                        archive_view::extract_members_to_temp(&archive, &inners)
                    });
                    fe_win::sta::run_drag(move |owner| {
                        let _ = fe_win::dnd::drag_out_deferred(owner, 0, ready);
                    });
                }
            }
            return None;
        }
        let entries = self.paths.iter().map(|p| (p.clone(), p.is_dir()));
        Some(ExternalDragPayload::Files(FileDragPaths::new(entries)))
    }
}

/// Drag payload for reordering tabs within a pane, moving tabs across split panes/windows,
/// or tearing off a tab into a new window.
#[derive(Clone, Debug)]
pub(crate) struct DraggedTab {
    pub source_window: WindowId,
    pub source_shell: WeakEntity<ExplorerShell>,
    pub pane_id: PaneId,
    pub tab_id: u64,
    pub path: PathBuf,
    pub title: String,
}

/// Floating pill rendered near the cursor while dragging a tab (placed identically to file DnD).
pub(crate) struct TabDragPreview {
    title: String,
    cursor_offset: Point<Pixels>,
}

impl TabDragPreview {
    pub(crate) fn new(title: String, cursor_offset: Point<Pixels>) -> Self {
        Self {
            title,
            cursor_offset,
        }
    }
}

impl Render for TabDragPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if cx
            .try_global::<TabDragPopupHost>()
            .is_some_and(|h| h.active.is_some())
        {
            return div().into_any_element();
        }
        h_flex()
            .relative()
            .left(self.cursor_offset.x + px(12.0))
            .top(self.cursor_offset.y + px(10.0))
            .px(px(8.0))
            .py(px(5.0))
            .gap(px(6.0))
            .items_center()
            .rounded(px(6.0))
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_md()
            .text_size(px(12.0))
            .text_color(cx.theme().popover_foreground)
            .child(
                Icon::new(IconName::Folder)
                    .size(px(15.0))
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .max_w(px(220.0))
                    .truncate()
                    .child(self.title.clone()),
            )
            .into_any_element()
    }
}

/// Floating OS-level popup view rendered for the entire tab drag (both inside and outside windows).
pub(crate) struct TabDragPopupView {
    title: String,
}

impl Render for TabDragPopupView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .size_full()
            .px(px(8.0))
            .py(px(5.0))
            .gap(px(6.0))
            .items_center()
            .rounded(px(6.0))
            .bg(cx.theme().popover.opacity(1.0))
            .border_1()
            .border_color(cx.theme().border)
            .text_size(px(12.0))
            .text_color(cx.theme().popover_foreground)
            .child(
                Icon::new(IconName::Folder)
                    .size(px(15.0))
                    .text_color(cx.theme().muted_foreground),
            )
            .child(div().flex_1().min_w_0().truncate().child(self.title.clone()))
    }
}

#[derive(Default)]
struct TabDragPopupHost {
    active: Option<WindowHandle<TabDragPopupView>>,
    generation: u64,
    _task: Option<Task<()>>,
}

impl Global for TabDragPopupHost {}

fn hwnd_of(window: &Window) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}

/// Start tracking a tab drag with a click-through floating popup window that follows the cursor
/// everywhere (inside and outside windows) and is destroyed as soon as the drag finishes.
pub(crate) fn start_tab_drag_popup(
    title: String,
    display_id: Option<DisplayId>,
    cx: &mut App,
) {
    stop_tab_drag_popup(cx);
    if cx.try_global::<TabDragPopupHost>().is_none() {
        cx.set_global(TabDragPopupHost::default());
    }
    let generation = {
        let host = cx.global_mut::<TabDragPopupHost>();
        host.generation = host.generation.wrapping_add(1);
        host.generation
    };

    let pill_w: f32 = ((title.chars().count() as f32) * 7.2 + 44.0).clamp(96.0, 220.0);
    let pill_h: f32 = 30.0;
    let pill = size(px(pill_w), px(pill_h));

    let task = cx.spawn(async move |cx| {
        let ready: Option<(WindowHandle<TabDragPopupView>, isize)> = cx.update(|cx| {
            if cx
                .try_global::<TabDragPopupHost>()
                .is_none_or(|h| h.generation != generation)
            {
                return None;
            }
            let make_opts = |disp| WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.0), px(0.0)),
                    pill,
                ))),
                display_id: disp,
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            };
            let t1 = title.clone();
            let t2 = title.clone();
            let handle = cx
                .open_window_sync(make_opts(display_id), move |_, cx| {
                    cx.new(|_| TabDragPopupView { title: t1 })
                })
                .or_else(|_| {
                    cx.open_window_sync(make_opts(None), move |_, cx| {
                        cx.new(|_| TabDragPopupView { title: t2 })
                    })
                })
                .ok()?;
            let hwnd = handle
                .update(cx, |_, window, _| hwnd_of(window))
                .ok()
                .filter(|&h| h != 0)?;
            cx.global_mut::<TabDragPopupHost>().active = Some(handle);
            Some((handle, hwnd))
        });

        let Some((handle, hwnd)) = ready else {
            return;
        };

        // Compute initial physical size on the cursor's monitor and immediately shed
        // CreateWindowExW's SM_CXMINTRACK clamp before the popup is ever shown.
        let (init_cx, init_cy) = fe_win::cursor_screen_pos().unwrap_or((0, 0));
        let init_scale = fe_win::scale_at_screen(init_cx, init_cy);
        let init_w = (pill_w * init_scale).ceil().max(1.0) as i32;
        let init_h = (pill_h * init_scale).ceil().max(1.0) as i32;
        if !fe_win::make_drag_popup(hwnd, init_w, init_h) {
            let _ = cx.update(|cx| {
                if cx.has_global::<TabDragPopupHost>() {
                    let host = cx.global_mut::<TabDragPopupHost>();
                    if host.active == Some(handle) {
                        host.active = None;
                    }
                }
                let _ = handle.update(cx, |_, win, _| win.remove_window());
            });
            return;
        }
        // Let GPUI process WM_GPUI_REPLAY_BOUNDS and paint one frame at the exact pill size.
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |_, win, _| win.refresh());
        });
        cx.background_executor()
            .timer(std::time::Duration::from_millis(17))
            .await;

        let mut shown = false;
        let mut last_cursor: Option<(i32, i32)> = None;
        loop {
            let Some((cx_px, cy_px)) = fe_win::cursor_screen_pos() else {
                break;
            };
            let scale = fe_win::scale_at_screen(cx_px, cy_px);

            let active = cx.update(|cx| {
                let ok = cx
                    .try_global::<TabDragPopupHost>()
                    .is_some_and(|h| h.generation == generation)
                    && cx.has_active_drag();
                if ok {
                    let hit = crate::windows::find_tab_drop_slot_at((cx_px, cy_px), None, cx)
                        .map(|(h, _, pid, slot)| (h.window_id(), pid, slot));
                    crate::windows::set_tab_drop_indicator(hit, None, cx);
                }
                ok
            });
            if !active {
                break;
            }

            if !shown || last_cursor != Some((cx_px, cy_px)) {
                let x = cx_px + (12.0 * scale).round() as i32;
                let y = cy_px + (10.0 * scale).round() as i32;
                let w = (pill_w * scale).ceil().max(1.0) as i32;
                let h = (pill_h * scale).ceil().max(1.0) as i32;
                fe_win::move_drag_popup(hwnd, x, y, w, h);
                shown = true;
                last_cursor = Some((cx_px, cy_px));
            }

            cx.background_executor()
                .timer(std::time::Duration::from_millis(12))
                .await;
        }
        fe_win::hide_drag_popup(hwnd);
        let _ = cx.update(|cx| {
            crate::windows::set_tab_drop_indicator(None, None, cx);
            if cx.has_global::<TabDragPopupHost>() {
                let host = cx.global_mut::<TabDragPopupHost>();
                if host.active == Some(handle) {
                    host.active = None;
                }
            }
            let _ = handle.update(cx, |_, win, _| win.remove_window());
        });
    });

    cx.global_mut::<TabDragPopupHost>()._task = Some(task);
}

/// Immediately cancel, hide, and close the floating tab drag popup window.
pub(crate) fn stop_tab_drag_popup(cx: &mut App) {
    let handle = if cx.has_global::<TabDragPopupHost>() {
        let host = cx.global_mut::<TabDragPopupHost>();
        host.generation = host.generation.wrapping_add(1);
        host._task = None;
        host.active.take()
    } else {
        None
    };
    if let Some(handle) = handle {
        let _ = handle.update(cx, |_, win, _| win.remove_window());
    }
}

/// Floating preview badge rendered close to the cursor while dragging items.
pub(crate) struct DragPreview {
    primary_name: String,
    count: usize,
    is_dir: bool,
    always_copy: bool,
    icon: Option<Arc<RenderImage>>,
    cursor_offset: Point<Pixels>,
}

impl DragPreview {
    pub(crate) fn from_dragged(dragged: &DraggedItems, cursor_offset: Point<Pixels>) -> Self {
        let always_copy = dragged
            .paths
            .iter()
            .any(|p| archive_view::split_inside(p).is_some());
        Self {
            primary_name: dragged.primary_name.clone(),
            count: dragged.paths.len(),
            is_dir: dragged.is_dir,
            always_copy,
            icon: dragged.icon.clone(),
            cursor_offset,
        }
    }
}

impl Render for DragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_copy = self.always_copy || window.modifiers().control;
        let mode_label = if is_copy { "Copy" } else { "Move" };

        let mode_badge = div()
            .w(px(38.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .py(px(1.0))
            .rounded(px(4.0))
            .bg(cx.theme().secondary)
            .text_color(cx.theme().secondary_foreground)
            .text_size(px(10.0))
            .font_weight(FontWeight::SEMIBOLD)
            .child(mode_label);

        let icon_el: AnyElement = if let Some(render_img) = self.icon.clone() {
            img(render_img)
                .size(px(16.0))
                .object_fit(ObjectFit::Contain)
                .flex_shrink_0()
                .into_any_element()
        } else {
            Icon::new(if self.is_dir {
                IconName::Folder
            } else {
                IconName::File
            })
            .size(px(15.0))
            .text_color(cx.theme().muted_foreground)
            .into_any_element()
        };

        let mut badge = h_flex()
            .relative()
            .left(self.cursor_offset.x + px(12.0))
            .top(self.cursor_offset.y + px(10.0))
            .px(px(8.0))
            .py(px(5.0))
            .gap(px(6.0))
            .items_center()
            .rounded(px(6.0))
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .shadow_md()
            .text_size(px(12.0))
            .text_color(cx.theme().popover_foreground)
            .child(mode_badge)
            .child(icon_el)
            .child(
                div()
                    .max_w(px(220.0))
                    .truncate()
                    .child(self.primary_name.clone()),
            );

        if self.count > 1 {
            badge = badge.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded_full()
                    .bg(cx.theme().primary)
                    .text_color(cx.theme().primary_foreground)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.count.to_string()),
            );
        }

        badge
    }
}

/// Case-insensitive path equality/prefix check on Windows (component-wise) so a dragged folder
/// is never treated as distinct from itself or its descendants when casing differs.
fn path_is_same_or_descendant(candidate: &Path, ancestor: &Path) -> bool {
    if candidate == ancestor || candidate.starts_with(ancestor) {
        return true;
    }
    #[cfg(windows)]
    {
        let mut cand_it = candidate.components();
        for anc_comp in ancestor.components() {
            let Some(cand_comp) = cand_it.next() else {
                return false;
            };
            if !cand_comp
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&anc_comp.as_os_str().to_string_lossy())
            {
                return false;
            }
        }
        true
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Resolve whether dropping `sources` onto `dest_dir` with `modifiers` should Copy or Move.
/// Archive drops (in or out) are always Copy; holding Ctrl forces Copy and Shift forces Move.
pub(crate) fn resolve_transfer(sources: &[PathBuf], dest_dir: &Path, modifiers: Modifiers) -> Transfer {
    if archive_view::split(dest_dir).is_some()
        || sources.iter().any(|p| archive_view::split_inside(p).is_some())
    {
        return Transfer::Copy;
    }
    fe_win::dnd::default_transfer(sources, dest_dir, modifiers.control, modifiers.shift)
}

/// Whether `sources` can be dropped into `dest_dir` given the current keyboard `modifiers`.
pub(crate) fn can_drop_paths_into_dir(
    sources: &[PathBuf],
    dest_dir: &Path,
    modifiers: Modifiers,
) -> bool {
    if sources.is_empty() || fe_core::VirtualLocation::from_path(dest_dir).is_some() {
        return false;
    }
    let src_in_archive = sources.iter().any(|p| archive_view::split_inside(p).is_some());
    if let Some((archive, _)) = archive_view::split(dest_dir) {
        // Dropping disk items into an editable archive is allowed (not archive-to-archive,
        // and not dropping an archive or an ancestor folder onto itself).
        let self_or_ancestor = sources
            .iter()
            .any(|s| path_is_same_or_descendant(&archive, s));
        return !src_in_archive && !self_or_ancestor && fe_archive::edit::is_editable(&archive);
    }
    if src_in_archive {
        // Dropping archive members onto any normal disk folder extracts them as a copy.
        return true;
    }
    if sources.iter().any(|s| path_is_same_or_descendant(dest_dir, s)) {
        return false;
    }
    let kind = resolve_transfer(sources, dest_dir, modifiers);
    !fe_win::dnd::is_invalid_drop_as(sources, dest_dir, kind)
}

/// Whether hovering a drag of `sources` over `dest_dir` should spring-load (auto-open/expand) it.
/// Unlike `can_drop_paths_into_dir`, this allows spring-loading an item's current parent folder
/// (e.g. to navigate into it in another pane and reach a subfolder), while forbidding spring-loading
/// any dragged folder itself, any of its descendants, or an uneditable archive.
pub(crate) fn can_spring_load_folder(sources: &[PathBuf], dest_dir: &Path) -> bool {
    if sources.is_empty() {
        return false;
    }
    if sources.iter().any(|s| path_is_same_or_descendant(dest_dir, s)) {
        return false;
    }
    let src_in_archive = sources.iter().any(|p| archive_view::split_inside(p).is_some());
    if let Some((archive, _)) = archive_view::split(dest_dir) {
        let self_or_ancestor = sources
            .iter()
            .any(|s| path_is_same_or_descendant(&archive, s));
        return !src_in_archive && !self_or_ancestor && fe_archive::edit::is_editable(&archive);
    }
    if src_in_archive && fe_core::VirtualLocation::from_path(dest_dir).is_some() {
        return false;
    }
    true
}

/// Whether in-app `dragged` items can be dropped onto `dest_dir`.
pub(crate) fn can_drop_into_dir(
    dragged: &DraggedItems,
    dest_dir: &Path,
    modifiers: Modifiers,
) -> bool {
    can_drop_paths_into_dir(&dragged.paths, dest_dir, modifiers)
}

/// Highlight style applied to a folder row, tile, sidebar item, or breadcrumb when valid items are
/// dragged over it.
pub(crate) fn drop_target_style(style: StyleRefinement, cx: &App) -> StyleRefinement {
    style
        .bg(cx.theme().accent.opacity(0.22))
        .border_1()
        .border_color(cx.theme().accent)
}

/// Subtle highlight style applied to a pane body when items from another folder are dragged over it.
pub(crate) fn pane_drop_target_style(style: StyleRefinement, cx: &App) -> StyleRefinement {
    style.bg(cx.theme().accent.opacity(0.06))
}

/// How a marquee rectangle combines with the selection that existed when the drag began.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MarqueeMode {
    Replace,
    Add,
    Toggle,
}

/// State for rubber-band / marquee rectangle selection inside a pane.
#[derive(Clone)]
pub(crate) struct MarqueeState {
    pub pane_id: PaneId,
    pub start: Point<Pixels>,
    pub current: Point<Pixels>,
    pub active: bool,
    pub mode: MarqueeMode,
    pub initial_selection: HashSet<PathBuf>,
}

impl MarqueeState {
    /// Normalized window-space rectangle spanning from `start` to `current`.
    pub(crate) fn rect(&self) -> Bounds<Pixels> {
        let min_x = self.start.x.min(self.current.x);
        let min_y = self.start.y.min(self.current.y);
        let max_x = self.start.x.max(self.current.x);
        let max_y = self.start.y.max(self.current.y);
        Bounds::new(point(min_x, min_y), size(max_x - min_x, max_y - min_y))
    }
}

fn bounds_intersect(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    let ax1: f32 = a.origin.x.into();
    let ay1: f32 = a.origin.y.into();
    let ax2: f32 = (a.origin.x + a.size.width).into();
    let ay2: f32 = (a.origin.y + a.size.height).into();

    let bx1: f32 = b.origin.x.into();
    let by1: f32 = b.origin.y.into();
    let bx2: f32 = (b.origin.x + b.size.width).into();
    let by2: f32 = (b.origin.y + b.size.height).into();

    ax1 < bx2 && ax2 > bx1 && ay1 < by2 && ay2 > by1
}

/// Zero-visual overlay element that records an item's window-space bounds during prepaint for
/// marquee hit-testing across all view modes.
pub(crate) fn record_item_bounds(
    store: Rc<RefCell<Vec<(PathBuf, Bounds<Pixels>)>>>,
    path: PathBuf,
) -> AnyElement {
    canvas(
        move |bounds, _, _| {
            store.borrow_mut().push((path.clone(), bounds));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

impl ExplorerShell {
    /// Start a pending marquee selection if `position` is on empty space (not over any rendered
    /// item in `pane_id`).
    pub(crate) fn begin_marquee(
        &mut self,
        pane_id: PaneId,
        position: Point<Pixels>,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) {
        if self.inline_rename.is_some() || cx.has_active_drag() {
            return;
        }
        let hit_item = self
            .pane_item_bounds
            .get(&pane_id)
            .is_some_and(|list| list.borrow().iter().any(|(_, b)| b.contains(&position)));
        if hit_item {
            return;
        }
        let initial_selection = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().selected_paths().clone())
            .unwrap_or_default();
        let mode = if modifiers.control {
            MarqueeMode::Toggle
        } else if modifiers.shift {
            MarqueeMode::Add
        } else {
            MarqueeMode::Replace
        };
        self.marquee = Some(MarqueeState {
            pane_id,
            start: position,
            current: position,
            active: false,
            mode,
            initial_selection,
        });
    }

    /// Update the active marquee rectangle as the pointer moves and live-select intersecting items.
    pub(crate) fn update_marquee(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.allows_multi_select() {
            return;
        }
        if cx.has_active_drag() {
            if self.marquee.take().is_some() {
                cx.notify();
            }
            return;
        }
        let Some(marquee) = self.marquee.as_mut() else {
            return;
        };
        marquee.current = position;
        if !marquee.active {
            let dx: f32 = (marquee.current.x - marquee.start.x).into();
            let dy: f32 = (marquee.current.y - marquee.start.y).into();
            if dx.hypot(dy) < 4.0 {
                return;
            }
            marquee.active = true;
        }

        let pane_id = marquee.pane_id;
        let rect = marquee.rect();
        let mode = marquee.mode;
        let mut selected = match mode {
            MarqueeMode::Replace => HashSet::new(),
            MarqueeMode::Add | MarqueeMode::Toggle => marquee.initial_selection.clone(),
        };
        let mut primary: Option<PathBuf> = None;

        if let Some(items) = self.pane_item_bounds.get(&pane_id) {
            let mut seen = HashSet::new();
            for (path, bounds) in items.borrow().iter() {
                if bounds_intersect(rect, *bounds) && seen.insert(path.clone()) {
                    match mode {
                        MarqueeMode::Replace | MarqueeMode::Add => {
                            if primary.is_none() {
                                primary = Some(path.clone());
                            }
                            selected.insert(path.clone());
                        }
                        MarqueeMode::Toggle => {
                            if !selected.remove(path) {
                                if primary.is_none() {
                                    primary = Some(path.clone());
                                }
                                selected.insert(path.clone());
                            }
                        }
                    }
                }
            }
        }

        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_selected_paths(selected, primary);
        }
        self.update_edge_autoscroll(pane_id, position, cx);
        self.schedule_preview_upgrade(cx);
        cx.notify();
    }

    /// Finalize a marquee gesture on mouse-up. If the pointer never moved past the drag threshold,
    /// clears the selection (standard empty-space click behavior).
    pub(crate) fn finish_marquee(&mut self, cx: &mut Context<Self>) {
        self.auto_scroll_state = None;
        let Some(marquee) = self.marquee.take() else {
            return;
        };
        let dir = self
            .workspace
            .pane(marquee.pane_id)
            .map(|p| p.active_tab().path().to_path_buf());
        let before_paths: Vec<PathBuf> = marquee.initial_selection.iter().cloned().collect();
        let before_primary = before_paths.first().cloned();
        let before = dir.map(|d| (d, before_paths, before_primary));
        if !marquee.active && marquee.mode == MarqueeMode::Replace {
            if let Some(pane) = self.workspace.pane_mut(marquee.pane_id) {
                if pane.active_tab().selected_count() > 0 {
                    pane.active_tab_mut().clear_selection();
                    self.schedule_preview_upgrade(cx);
                }
            }
        }
        self.record_selection_undo(marquee.pane_id, before);
        cx.notify();
    }

    /// Cancel an active marquee gesture (e.g. on Escape) and restore the initial selection.
    pub(crate) fn cancel_marquee(&mut self, cx: &mut Context<Self>) -> bool {
        self.auto_scroll_state = None;
        let Some(marquee) = self.marquee.take() else {
            return false;
        };
        if marquee.active {
            if let Some(pane) = self.workspace.pane_mut(marquee.pane_id) {
                pane.active_tab_mut()
                    .set_selected_paths(marquee.initial_selection, None);
            }
            self.schedule_preview_upgrade(cx);
        }
        cx.notify();
        true
    }

    /// Spring-loaded tab hover: switch to `tab_ix` in `pane_id` after holding a drag over it for
    /// 1 second. Moving off the tab cancels the timer immediately.
    pub(crate) fn handle_drag_move_over_tab(
        &mut self,
        pane_id: PaneId,
        tab_ix: usize,
        tab_path: &Path,
        sources: &[PathBuf],
        inside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !inside {
            if self
                .drag_tab_hover
                .as_ref()
                .is_some_and(|(p, i, _)| *p == pane_id && *i == tab_ix)
            {
                self.drag_tab_hover = None;
            }
            return;
        }
        if !can_spring_load_folder(sources, tab_path) {
            self.drag_tab_hover = None;
            return;
        }
        if self
            .drag_tab_hover
            .as_ref()
            .is_some_and(|(p, i, _)| *p == pane_id && *i == tab_ix)
        {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(1))
                .await;
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.drag_tab_hover = None;
                if cx.has_active_drag() {
                    shell.select_tab(pane_id, tab_ix, window, cx);
                }
            });
        });
        self.drag_tab_hover = Some((pane_id, tab_ix, task));
    }

    /// Nudge the active scrollable container of `pane_id` vertically by `dy` pixels
    /// (`dy > 0` scrolls down, `dy < 0` scrolls up).
    pub(crate) fn nudge_pane_scroll(&self, pane_id: PaneId, dy: f32) -> bool {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return false;
        };
        let tab = pane.active_tab();
        let mode = tab.view_mode();
        let handle_opt = match mode {
            fe_core::ViewMode::Icons
            | fe_core::ViewMode::LargeIcons
            | fe_core::ViewMode::SmallIcons
            | fe_core::ViewMode::Pictures => self.grid_scroll_handles.get(&pane_id),
            fe_core::ViewMode::Columns => {
                let col_ix = self.active_column_for_pane(pane_id);
                self.col_scroll_handles.get(&(pane_id, col_ix))
            }
            _ => self.scroll_handles.get(&pane_id),
        };
        let Some(list_handle) = handle_opt else {
            return false;
        };
        let base = list_handle.0.borrow().base_handle.clone();
        let off = base.offset();
        let max_y = f32::from(base.max_offset().y).max(0.0);
        if max_y <= 0.0 {
            return false;
        }
        let next_y = (f32::from(off.y) - dy).clamp(-max_y, 0.0);
        if (next_y - f32::from(off.y)).abs() < 0.5 {
            return false;
        }
        base.set_offset(point(off.x, px(next_y)));
        true
    }

    /// Auto-scroll `pane_id` while dragging items inside its bounds. Moving outside `pane_id` only
    /// cancels auto-scroll if `pane_id` was the one scrolling (so split panes never hijack or
    /// cancel each other's auto-scroll, and dragging over the tab bar/sidebar never scrolls).
    pub(crate) fn update_drag_edge_autoscroll(
        &mut self,
        pane_id: PaneId,
        position: Point<Pixels>,
        inside: bool,
        cx: &mut Context<Self>,
    ) {
        if !inside {
            if self
                .auto_scroll_state
                .as_ref()
                .is_some_and(|(cur_pane, _, _)| *cur_pane == pane_id)
            {
                self.auto_scroll_state = None;
            }
            return;
        }
        self.update_edge_autoscroll(pane_id, position, cx);
    }

    /// Auto-scroll `pane_id` when dragging items or marquee-selecting near the top/bottom edge.
    pub(crate) fn update_edge_autoscroll(
        &mut self,
        pane_id: PaneId,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(bounds_cell) = self.pane_body_bounds.get(&pane_id) else {
            if self
                .auto_scroll_state
                .as_ref()
                .is_some_and(|(cur_pane, _, _)| *cur_pane == pane_id)
            {
                self.auto_scroll_state = None;
            }
            return;
        };
        let bounds = bounds_cell.get();
        let top = f32::from(bounds.top());
        let bottom = f32::from(bounds.bottom());
        let y = f32::from(position.y);
        const EDGE_PX: f32 = 36.0;

        let speed = if bottom - top <= EDGE_PX * 2.0 {
            0.0
        } else if y < top + EDGE_PX {
            let ratio = ((top + EDGE_PX - y) / EDGE_PX).clamp(0.0, 1.5);
            -(4.0 + ratio * 14.0)
        } else if y > bottom - EDGE_PX {
            let ratio = ((y - (bottom - EDGE_PX)) / EDGE_PX).clamp(0.0, 1.5);
            4.0 + ratio * 14.0
        } else {
            0.0
        };

        if speed.abs() < 0.1 {
            if self
                .auto_scroll_state
                .as_ref()
                .is_some_and(|(cur_pane, _, _)| *cur_pane == pane_id)
            {
                self.auto_scroll_state = None;
            }
            return;
        }

        // Don't spring-load a folder that just scrolled under the pointer during edge auto-scroll.
        if cx.has_active_drag() {
            self.drag_folder_hover = None;
        }

        if let Some((cur_pane, cur_speed, _)) = self.auto_scroll_state.as_ref() {
            if *cur_pane == pane_id {
                cur_speed.set(speed);
                return;
            }
        }

        let speed_cell = std::rc::Rc::new(std::cell::Cell::new(speed));
        let speed_for_task = speed_cell.clone();
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
                let keep_going = this
                    .update(cx, |shell, cx| {
                        let active = cx.has_active_drag()
                            || shell.marquee.as_ref().is_some_and(|m| m.active);
                        if !active {
                            shell.auto_scroll_state = None;
                            return false;
                        }
                        let dy = speed_for_task.get();
                        if shell.nudge_pane_scroll(pane_id, dy) {
                            if let Some(pos) = shell.marquee.as_ref().map(|m| m.current) {
                                shell.update_marquee(pos, cx);
                            } else {
                                shell.drag_folder_hover = None;
                                cx.notify();
                            }
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });
        self.auto_scroll_state = Some((pane_id, speed_cell, task));
    }

    /// Spring-loaded folder hover: after holding a drag over `folder_path` for ~900ms, expand it
    /// in Tree Details, open it as the next column in Columns view, or navigate into it in other views.
    pub(crate) fn handle_drag_move_over_folder(
        &mut self,
        pane_id: PaneId,
        folder_path: PathBuf,
        sources: &[PathBuf],
        inside: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !inside {
            if self
                .drag_folder_hover
                .as_ref()
                .is_some_and(|(p, path, _)| *p == pane_id && path == &folder_path)
            {
                self.drag_folder_hover = None;
            }
            return;
        }
        if !can_spring_load_folder(sources, &folder_path) {
            self.drag_folder_hover = None;
            return;
        }
        if self
            .drag_folder_hover
            .as_ref()
            .is_some_and(|(p, path, _)| *p == pane_id && path == &folder_path)
        {
            return;
        }
        let target = folder_path.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(900))
                .await;
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.drag_folder_hover = None;
                if !cx.has_active_drag() {
                    return;
                }
                let Some(pane) = shell.workspace.pane(pane_id) else {
                    return;
                };
                let tab = pane.active_tab();
                match tab.view_mode() {
                    fe_core::ViewMode::TreeDetails => {
                        if !tab.expanded_dirs().contains(&target) {
                            shell.toggle_tree_dir(pane_id, target, cx);
                        }
                    }
                    fe_core::ViewMode::Columns => {
                        let chain = tab.column_chain();
                        if !chain.contains(&target) {
                            let col_ix = chain
                                .iter()
                                .position(|p| target.parent() == Some(p.as_path()))
                                .map(|i| i + 1)
                                .unwrap_or(0);
                            if let Some(pane) = shell.workspace.pane_mut(pane_id) {
                                pane.active_tab_mut()
                                    .set_column_selection(col_ix, Some(target.clone()));
                            }
                            shell.ensure_subdir_loaded(pane_id, target, cx);
                            shell.scroll_miller_to_right(pane_id, window);
                        }
                    }
                    _ => {
                        shell.navigate_pane(pane_id, target, window, cx);
                    }
                }
            });
        });
        self.drag_folder_hover = Some((pane_id, folder_path, task));
    }

    /// Handle dropping a dragged tab onto a tab or tab strip (reorder within pane, move across
    /// split panes, or move from another explorer window).
    pub(crate) fn handle_tab_drop(
        &mut self,
        dragged: &DraggedTab,
        target_pane: PaneId,
        target_index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        stop_tab_drag_popup(cx);
        let slot_from_indicator = self
            .tab_drop_indicator
            .take()
            .and_then(|(pid, slot)| (pid == target_pane).then_some(slot));
        let src_window_id = window.window_handle().window_id();
        crate::windows::set_tab_drop_indicator(None, Some(src_window_id), cx);

        let effective_index = slot_from_indicator.or(target_index);

        if dragged.source_window == src_window_id {
            if let Some((_, _, _, dropped)) = self.dragging_tab.as_mut() {
                *dropped = true;
            }
            // Adjust insertion slot when moving a tab rightward within the same pane:
            // removing `from_ix` shifts subsequent indices left by 1.
            let adjusted_index = if dragged.pane_id == target_pane {
                effective_index.map(|slot| {
                    let from_ix = self
                        .workspace
                        .pane(target_pane)
                        .and_then(|p| p.tabs().iter().position(|t| t.id() == dragged.tab_id));
                    match from_ix {
                        Some(from) if slot > from => slot.saturating_sub(1),
                        _ => slot,
                    }
                })
            } else {
                effective_index
            };
            if self.workspace.move_tab_to_pane(
                dragged.pane_id,
                dragged.tab_id,
                target_pane,
                adjusted_index,
            ) {
                self.reload_pane_and_watch(target_pane, cx);
                if dragged.pane_id != target_pane && self.workspace.pane(dragged.pane_id).is_some()
                {
                    self.reload_pane_and_watch(dragged.pane_id, cx);
                }
                self.schedule_preview_upgrade(cx);
                cx.notify();
            }
            return;
        }

        // Cross-window drop: open the tab in this window at the requested slot, then remove
        // it from the source window.
        self.workspace.open_new_tab(target_pane, dragged.path.clone());
        if let Some(ix) = effective_index {
            if let Some(pane) = self.workspace.pane(target_pane) {
                let last = pane.tabs().len().saturating_sub(1);
                if ix < last {
                    self.workspace.reorder_tab(target_pane, last, ix);
                }
            }
        }
        self.reload_pane_and_watch(target_pane, cx);
        self.schedule_preview_upgrade(cx);
        cx.notify();

        let src_pane = dragged.pane_id;
        let src_tab = dragged.tab_id;
        let src_win = dragged.source_window;
        if let Some(src_shell) = dragged.source_shell.upgrade() {
            let close_source = src_shell.update(cx, |shell, cx| {
                if let Some((_, _, _, dropped)) = shell.dragging_tab.as_mut() {
                    *dropped = true;
                }
                if shell.workspace.extract_tab(src_pane, src_tab).is_some() {
                    if shell.workspace.pane(src_pane).is_some() {
                        shell.reload_pane_and_watch(src_pane, cx);
                    }
                    shell.schedule_preview_upgrade(cx);
                    cx.notify();
                    false
                } else {
                    true
                }
            });
            if close_source {
                if let Some(h) = cx
                    .windows()
                    .into_iter()
                    .find(|h| h.window_id() == src_win)
                {
                    let _ = h.update(cx, |_, win, _| win.remove_window());
                }
            }
        }
    }

    /// Finalize a tab drag on mouse-up:
    /// - If released over another open explorer window's **tab bar**, transfer the tab into that
    ///   pane's tab bar at the exact hovered slot (closing this window if it was the only tab).
    /// - If released over another explorer window's non-tab-bar area, cancel (do not drop into it).
    /// - If released in the same window below the tab strip (`dy > 36px`) or completely outside
    ///   all explorer windows, tear the tab off into a new explorer window.
    pub(crate) fn finish_tab_drag(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let src_window_id = window.window_handle().window_id();
        stop_tab_drag_popup(cx);
        if self.tab_drop_indicator.take().is_some() {
            cx.notify();
        }
        crate::windows::set_tab_drop_indicator(None, Some(src_window_id), cx);
        let Some((pane_id, tab_id, start_pos, dropped)) = self.dragging_tab.take() else {
            return;
        };
        if dropped || self.picker.is_some() {
            return;
        }

        let dx = f32::from(position.x - start_pos.x);
        let dy = f32::from(position.y - start_pos.y);
        if dx.hypot(dy) <= 4.0 {
            return;
        }

        let src_hwnd = if self.window_hwnd != 0 {
            self.window_hwnd
        } else {
            hwnd_of(window)
        };
        let src_client_rect = fe_win::client_rect_screen(src_hwnd);
        let screen_px = fe_win::cursor_screen_pos().or_else(|| {
            let (left, top, _, _) = src_client_rect?;
            let scale = window.scale_factor().max(0.5);
            Some((
                left + (f32::from(position.x) * scale).round() as i32,
                top + (f32::from(position.y) * scale).round() as i32,
            ))
        });

        if let Some(screen_px) = screen_px {
            // 1. Released over another explorer window's tab bar -> move tab to the exact slot.
            if let Some((dst_handle, dst_shell, target_pane, target_slot)) =
                crate::windows::find_tab_drop_slot_at(screen_px, Some(src_window_id), cx)
            {
                let tab_path = self
                    .workspace
                    .pane(pane_id)
                    .and_then(|p| p.tabs().iter().find(|t| t.id() == tab_id))
                    .map(|t| t.path().to_path_buf());

                if let Some(path) = tab_path {
                    dst_shell.update(cx, |shell, cx| {
                        shell.workspace.open_new_tab(target_pane, path);
                        if let Some(pane) = shell.workspace.pane(target_pane) {
                            let last = pane.tabs().len().saturating_sub(1);
                            if target_slot < last {
                                shell.workspace.reorder_tab(target_pane, last, target_slot);
                            }
                        }
                        shell.reload_pane_and_watch(target_pane, cx);
                        shell.schedule_preview_upgrade(cx);
                        cx.notify();
                    });
                    crate::windows::activate_window(dst_handle, cx);

                    if self.workspace.extract_tab(pane_id, tab_id).is_some() {
                        if self.workspace.pane(pane_id).is_some() {
                            self.reload_pane_and_watch(pane_id, cx);
                        }
                        self.schedule_preview_upgrade(cx);
                        cx.notify();
                    } else {
                        window.remove_window();
                    }
                }
                return;
            }

            // 2. Released over another explorer window's non-tab-bar area -> do not drop into it.
            if crate::windows::find_window_at(screen_px, src_window_id, cx).is_some() {
                return;
            }
        }

        // 3. Released in the same window below the tab strip (dy > 36px) OR completely outside
        // all explorer windows -> tear off into a new explorer window.
        let outside_source = match (screen_px, src_client_rect) {
            (Some((sx, sy)), Some((left, top, right, bottom))) => {
                sx < left || sx >= right || sy < top || sy >= bottom
            }
            _ => {
                let bounds = window.bounds();
                position.x < px(0.0)
                    || position.y < px(0.0)
                    || position.x >= bounds.size.width
                    || position.y >= bounds.size.height
            }
        };
        if dy.abs() > 36.0 || outside_source {
            if let Some(tab) = self.workspace.extract_tab(pane_id, tab_id) {
                let path = tab.path().to_path_buf();
                if self.workspace.pane(pane_id).is_some() {
                    self.reload_pane_and_watch(pane_id, cx);
                }
                crate::open_explorer_window(Some(path), self.dry_run, cx);
                self.schedule_preview_upgrade(cx);
                cx.notify();
            }
        }
    }

    /// Execute a drop of `sources` (from an in-app drag or external OS drag) into `dest_dir`.
    /// Uses Explorer's default rules (Move on same drive, Copy across drives; Ctrl=Copy) and
    /// routes through `run_transfer` (conflict dialogs, progress window, undo, and Dry-Run mode).
    pub(crate) fn handle_item_drop(
        &mut self,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_tab_hover = None;
        self.drag_folder_hover = None;
        self.auto_scroll_state = None;
        let modifiers = window.modifiers();
        if !can_drop_paths_into_dir(&sources, &dest_dir, modifiers) {
            return;
        }
        let kind = resolve_transfer(&sources, &dest_dir, modifiers);
        self.run_transfer(kind, sources, dest_dir, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_load_rejects_dragged_folder_and_descendants() {
        let sources = vec![PathBuf::from(r"C:\Work\Docs")];
        assert!(!can_spring_load_folder(&sources, Path::new(r"C:\Work\Docs")));
        assert!(!can_spring_load_folder(
            &sources,
            Path::new(r"C:\Work\Docs\Sub")
        ));
        assert!(!can_spring_load_folder(
            &sources,
            Path::new(r"c:\work\docs\sub")
        ));
        assert!(can_spring_load_folder(
            &sources,
            Path::new(r"C:\Work\Other")
        ));
        // Spring-loading the parent folder is allowed (e.g. in another pane to reach a sibling).
        assert!(can_spring_load_folder(&sources, Path::new(r"C:\Work")));
    }

    #[test]
    fn drop_validation_rejects_virtual_locations_and_supports_shift_move() {
        let sources = vec![PathBuf::from(r"C:\Work\a.txt")];
        assert!(!can_drop_paths_into_dir(
            &sources,
            &fe_core::VirtualLocation::Home.path(),
            Modifiers::default(),
        ));
        assert!(!can_drop_paths_into_dir(
            &sources,
            &fe_core::VirtualLocation::ThisPc.path(),
            Modifiers::default(),
        ));

        let cross_vol = Path::new(r"D:\Target");
        assert_eq!(
            resolve_transfer(&sources, cross_vol, Modifiers::default()),
            Transfer::Copy
        );
        assert_eq!(
            resolve_transfer(
                &sources,
                cross_vol,
                Modifiers {
                    shift: true,
                    ..Modifiers::default()
                }
            ),
            Transfer::Move
        );
    }
}
