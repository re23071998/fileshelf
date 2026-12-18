use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel as channel;
use fe_core::{
    ActivitySection, DriveInfo, FileEntry, PaneId, QuickAccessItem, SortField, SplitDirection,
    SplitNode, WorkspaceState, sort_entries,
};
use fe_win::{BgraImage, DirWatch, IconPool};
use gpui_kit::component::{
    ActiveTheme, IconName, WindowExt,
    button::{Button, ButtonVariants as _},
    dialog::{DialogClose, DialogFooter},
    input::{InputEvent, InputState},
    resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::{
    CloseTab, FocusSearch, GoBack, GoForward, GoUp, NewTab, OpenCommandPalette, Refresh,
    ToggleBottomPanel, ToggleExplorerQuickAccess, ToggleExplorerThisPc, ToggleHiddenFiles,
    ToggleRightPanel, ToggleSidebar, ToggleSplitHorizontal, ToggleSplitVertical, ToggleStatusBar,
};

#[derive(Clone, Copy, Debug)]
enum WakeEvent {
    IconsReady,
    DirChanged(PaneId),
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
    pub(crate) icon_pool: IconPool,
    pub(crate) icon_cache: HashMap<String, Option<Arc<RenderImage>>>,
    pub(crate) scroll_handles: HashMap<PaneId, UniformListScrollHandle>,
    pub(crate) show_hidden: bool,
    pub(crate) filter_query: String,
    pub(crate) search_editing: bool,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) search_input: Entity<InputState>,
    pub(crate) shell_split: Entity<ResizableState>,
    pub(crate) branch_splits: HashMap<u64, Entity<ResizableState>>,
    wake_tx: channel::Sender<WakeEvent>,
    watches: HashMap<PaneId, DirWatch>,
    _wake_task: Task<()>,
    _load_tasks: HashMap<PaneId, Task<()>>,
    _subscriptions: Vec<Subscription>,
}

fn bgra_to_render_image(bgra: BgraImage) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(bgra.width, bgra.height, bgra.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

pub(crate) fn icon_cache_key(entry: &FileEntry) -> String {
    if entry.is_dir() {
        return "__folder__".to_string();
    }
    let ext = entry.extension();
    if fe_win::has_unique_icon(ext) {
        return format!("path:{}", entry.path().to_string_lossy());
    }
    match ext {
        Some(ext) if !ext.is_empty() => format!("ext:{ext}"),
        _ => "__file__".to_string(),
    }
}

impl ExplorerShell {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let start_dir = fe_win::default_start_dir();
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

        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search files or path..."));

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
                                let img = item.image.and_then(bgra_to_render_image);
                                shell.icon_cache.insert(item.key, img);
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

        let mut scroll_handles = HashMap::new();
        scroll_handles.insert(initial_pane, UniformListScrollHandle::new());

        let mut shell = Self {
            workspace,
            drives,
            quick_access,
            listings: HashMap::new(),
            icon_pool,
            icon_cache: HashMap::new(),
            scroll_handles,
            show_hidden: false,
            filter_query: String::new(),
            search_editing: false,
            focus_handle,
            search_input,
            shell_split,
            branch_splits: HashMap::new(),
            wake_tx,
            watches: HashMap::new(),
            _wake_task: wake_task,
            _load_tasks: HashMap::new(),
            _subscriptions: vec![search_sub],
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
        let tx = self.wake_tx.clone();
        if let Ok(watch) = fe_win::watch_dir(&dir, Duration::from_millis(180), move || {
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

        let entry = self.listings.entry(pane_id).or_default();
        entry.loading = true;
        entry.error = None;
        cx.notify();

        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    fe_win::list_directory(&dir, sort_field, sort_order, show_hidden)
                })
                .await;

            let _ = this.update(cx, |shell, cx| {
                if shell.workspace.pane(pane_id).is_none() {
                    return;
                }
                let listing = shell.listings.entry(pane_id).or_default();
                listing.loading = false;
                match result {
                    Ok(entries) => {
                        listing.entries = entries;
                        listing.error = None;
                    }
                    Err(err) => {
                        listing.entries.clear();
                        listing.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        });

        self._load_tasks.insert(pane_id, task);
    }

    pub(crate) fn reload_all_panes(&mut self, cx: &mut Context<Self>) {
        for pane_id in self.workspace.pane_ids() {
            self.reload_pane_and_watch(pane_id, cx);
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
            self._load_tasks.remove(&pane_id);
            self.sync_branch_states(true, cx);
            cx.notify();
        } else if tab_closed {
            self.reload_pane_and_watch(pane_id, cx);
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
            cx.notify();
        }
    }

    pub(crate) fn select_entry(
        &mut self,
        pane_id: PaneId,
        path: PathBuf,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_selected_path(Some(path));
        }
        cx.notify();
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

    pub(crate) fn selected_entry(&self) -> Option<&FileEntry> {
        let pane_id = self.workspace.active_pane_id();
        let selected = self.workspace.active_pane().active_tab().selected_path()?;
        self.listings
            .get(&pane_id)?
            .entries
            .iter()
            .find(|entry| entry.path() == selected)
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

    fn render_split_node(&self, node: &SplitNode, cx: &mut Context<Self>) -> AnyElement {
        match node {
            SplitNode::Leaf(pane_id) => self.render_pane(*pane_id, cx).into_any_element(),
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
                            .child(self.render_split_node(child, cx)),
                    );
                }
                group.into_any_element()
            }
        }
    }

    fn render_workspace_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let root_clone = self.workspace.split_root().clone();
        let panes_area = self.render_split_node(&root_clone, cx);

        let left_visible = self.workspace.sidebar_visible();
        let right_visible = self.workspace.right_panel_visible();

        if !left_visible && !right_visible {
            return panes_area;
        }

        let mut group = h_resizable("shell-split").with_state(&self.shell_split);
        if left_visible {
            group = group.child(
                resizable_panel()
                    .size(px(220.0))
                    .size_range(px(160.0)..px(420.0))
                    .child(self.render_sidebar(cx)),
            );
        }
        group = group.child(
            resizable_panel()
                .size_range(px(260.0)..px(6000.0))
                .child(panes_area),
        );
        if right_visible {
            group = group.child(
                resizable_panel()
                    .size(px(260.0))
                    .size_range(px(200.0)..px(460.0))
                    .child(self.render_right_panel(cx)),
            );
        }
        group.into_any_element()
    }
}

impl Focusable for ExplorerShell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ExplorerShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status_bar_visible = self.workspace.status_bar_visible();
        let left_sidebar_visible = self.workspace.left_sidebar_visible();

        v_flex()
            .id("explorer-shell")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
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
            .on_action(cx.listener(|this, _: &ToggleRightPanel, _, cx| {
                this.workspace.toggle_right_panel();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleStatusBar, _, cx| {
                this.workspace.toggle_status_bar();
                cx.notify();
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
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                let pane = this.workspace.active_pane_id();
                this.open_new_tab_in(pane, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                let pane = this.workspace.active_pane_id();
                let ix = this.workspace.active_pane().active_tab_index();
                this.close_tab_in(pane, ix, window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| {
                this.go_back(window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoForward, window, cx| {
                this.go_forward(window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoUp, window, cx| {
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
                            .child(self.render_workspace_body(cx)),
                    ),
            )
            .when(status_bar_visible, |this| {
                this.child(self.render_status_bar(cx))
            })
    }
}
