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
    /// Returns `None` if any dragged path is virtual (e.g. inside an archive).
    pub(crate) fn to_external_payload(&self) -> Option<ExternalDragPayload> {
        if self.paths.is_empty()
            || self
                .paths
                .iter()
                .any(|p| archive_view::split_inside(p).is_some())
        {
            return None;
        }
        let entries = self.paths.iter().map(|p| (p.clone(), p.is_dir()));
        Some(ExternalDragPayload::Files(FileDragPaths::new(entries)))
    }
}

/// Floating preview badge rendered close to the cursor while dragging items.
pub(crate) struct DragPreview {
    primary_name: String,
    count: usize,
    is_dir: bool,
    icon: Option<Arc<RenderImage>>,
    cursor_offset: Point<Pixels>,
}

impl DragPreview {
    pub(crate) fn from_dragged(dragged: &DraggedItems, cursor_offset: Point<Pixels>) -> Self {
        Self {
            primary_name: dragged.primary_name.clone(),
            count: dragged.paths.len(),
            is_dir: dragged.is_dir,
            icon: dragged.icon.clone(),
            cursor_offset,
        }
    }
}

impl Render for DragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_copy = window.modifiers().control;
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

/// Resolve whether dropping `sources` onto `dest_dir` with `modifiers` should Copy or Move.
/// Holding Ctrl forces Copy; Shift does not override the default.
pub(crate) fn resolve_transfer(sources: &[PathBuf], dest_dir: &Path, modifiers: Modifiers) -> Transfer {
    fe_win::dnd::default_transfer(sources, dest_dir, modifiers.control, false)
}

/// Whether `sources` can be dropped into `dest_dir` given the current keyboard `modifiers`.
pub(crate) fn can_drop_paths_into_dir(
    sources: &[PathBuf],
    dest_dir: &Path,
    modifiers: Modifiers,
) -> bool {
    if sources.is_empty()
        || archive_view::split_inside(dest_dir).is_some()
        || sources
            .iter()
            .any(|p| archive_view::split_inside(p).is_some())
    {
        return false;
    }
    let kind = resolve_transfer(sources, dest_dir, modifiers);
    !fe_win::dnd::is_invalid_drop_as(sources, dest_dir, kind)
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
        self.schedule_preview_upgrade(cx);
        cx.notify();
    }

    /// Finalize a marquee gesture on mouse-up. If the pointer never moved past the drag threshold,
    /// clears the selection (standard empty-space click behavior).
    pub(crate) fn finish_marquee(&mut self, cx: &mut Context<Self>) {
        let Some(marquee) = self.marquee.take() else {
            return;
        };
        if !marquee.active && marquee.mode == MarqueeMode::Replace {
            if let Some(pane) = self.workspace.pane_mut(marquee.pane_id) {
                if pane.active_tab().selected_count() > 0 {
                    pane.active_tab_mut().clear_selection();
                    self.schedule_preview_upgrade(cx);
                }
            }
        }
        cx.notify();
    }

    /// Cancel an active marquee gesture (e.g. on Escape) and restore the initial selection.
    pub(crate) fn cancel_marquee(&mut self, cx: &mut Context<Self>) -> bool {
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
        let modifiers = window.modifiers();
        if !can_drop_paths_into_dir(&sources, &dest_dir, modifiers) {
            return;
        }
        let kind = resolve_transfer(&sources, &dest_dir, modifiers);
        self.run_transfer(kind, sources, dest_dir, window, cx);
    }
}
