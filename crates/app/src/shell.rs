use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel as channel;
use fe_core::{
    ActivitySection, BottomTab, DriveInfo, FileEntry, PaneId, QuickAccessItem, SortField,
    WorkspaceState, sort_entries,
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
use gpui_kit::*;

use crate::actions::{
    CloseTab, FocusAddressBar, GoBack, GoForward, GoUp, NewTab, OpenCommandPalette, Refresh,
    ToggleBottomPanel, ToggleHiddenFiles, ToggleSidebar, ToggleSplitPane,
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
    pub(crate) focus_handle: FocusHandle,
    pub(crate) address_input: Entity<InputState>,
    pub(crate) search_input: Entity<InputState>,
    pub(crate) sidebar_split: Entity<ResizableState>,
    pub(crate) pane_split: Entity<ResizableState>,
    pub(crate) vertical_split: Entity<ResizableState>,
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
        let workspace = WorkspaceState::new(start_dir.clone());
        let drives = fe_win::list_drives();
        let quick_access = fe_win::quick_access_items();
        let focus_handle = cx.focus_handle();

        let (wake_tx, wake_rx) = channel::unbounded::<WakeEvent>();
        let icon_wake_tx = wake_tx.clone();
        let icon_pool = IconPool::new(2, move || {
            let _ = icon_wake_tx.try_send(WakeEvent::IconsReady);
        });

        let address_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Enter a Windows path (e.g. C:\\Users)")
                .default_value(start_dir.to_string_lossy().to_string())
        });
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter files in current folder...")
        });

        let sidebar_split = cx.new(|_| ResizableState::default());
        let pane_split = cx.new(|_| ResizableState::default());
        let vertical_split = cx.new(|_| ResizableState::default());

        let address_sub =
            cx.subscribe_in(&address_input, window, |this, state, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let raw = state.read(cx).value().trim().to_string();
                    if !raw.is_empty() {
                        let target = PathBuf::from(&raw);
                        if target.is_dir() {
                            let pane = this.workspace.active_pane_id();
                            this.navigate_pane(pane, target, window, cx);
                            window.focus(&this.focus_handle, cx);
                        } else {
                            window.push_notification(format!("Folder not found: {raw}"), cx);
                        }
                    }
                }
            });

        let search_sub = cx.subscribe_in(&search_input, window, |this, state, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_query = state.read(cx).value().to_string();
                cx.notify();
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
                        shell.reload_pane(pane_id, cx);
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        });

        let mut scroll_handles = HashMap::new();
        scroll_handles.insert(PaneId::Primary, UniformListScrollHandle::new());
        scroll_handles.insert(PaneId::Secondary, UniformListScrollHandle::new());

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
            focus_handle,
            address_input,
            search_input,
            sidebar_split,
            pane_split,
            vertical_split,
            wake_tx,
            watches: HashMap::new(),
            _wake_task: wake_task,
            _load_tasks: HashMap::new(),
            _subscriptions: vec![address_sub, search_sub],
        };

        shell.reload_pane_and_watch(PaneId::Primary, cx);
        shell
    }

    pub(crate) fn sync_address_bar(&self, window: &mut Window, cx: &mut Context<Self>) {
        let path_str = self
            .workspace
            .active_pane()
            .active_tab()
            .path()
            .to_string_lossy()
            .to_string();
        self.address_input.update(cx, |input, cx| {
            input.set_value(path_str, window, cx);
        });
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
        self.reload_pane_and_watch(PaneId::Primary, cx);
        if self.workspace.is_split() {
            self.reload_pane_and_watch(PaneId::Secondary, cx);
        }
    }

    pub(crate) fn navigate_pane(
        &mut self,
        pane_id: PaneId,
        target: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let changed = self
            .workspace
            .pane_mut(pane_id)
            .map(|pane| pane.active_tab_mut().navigate(target))
            .unwrap_or(false);
        if changed {
            self.sync_address_bar(window, cx);
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if self.workspace.active_pane_mut().active_tab_mut().go_back() {
            self.sync_address_bar(window, cx);
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if self
            .workspace
            .active_pane_mut()
            .active_tab_mut()
            .go_forward()
        {
            self.sync_address_bar(window, cx);
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        if self.workspace.active_pane_mut().active_tab_mut().go_up() {
            self.sync_address_bar(window, cx);
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn select_tab(
        &mut self,
        pane_id: PaneId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let changed = self
            .workspace
            .pane_mut(pane_id)
            .map(|pane| pane.select_tab(index))
            .unwrap_or(false);
        self.sync_address_bar(window, cx);
        if changed {
            self.reload_pane_and_watch(pane_id, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn open_new_tab_in(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = self
            .workspace
            .pane(pane_id)
            .map(|pane| pane.active_tab().path().to_path_buf())
            .unwrap_or_else(fe_win::default_start_dir);
        self.workspace.open_new_tab(pane_id, path);
        self.sync_address_bar(window, cx);
        self.reload_pane_and_watch(pane_id, cx);
    }

    pub(crate) fn close_tab_in(
        &mut self,
        pane_id: PaneId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closed = self
            .workspace
            .pane_mut(pane_id)
            .map(|pane| pane.close_tab(index))
            .unwrap_or(false);
        if closed {
            self.sync_address_bar(window, cx);
            self.reload_pane_and_watch(pane_id, cx);
        }
    }

    pub(crate) fn toggle_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace.toggle_split();
        self.sync_address_bar(window, cx);
        if self.workspace.is_split() {
            self.reload_pane_and_watch(PaneId::Secondary, cx);
        } else {
            self.watches.remove(&PaneId::Secondary);
            self.listings.remove(&PaneId::Secondary);
            self._load_tasks.remove(&PaneId::Secondary);
            cx.notify();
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_changed = self.workspace.active_pane_id() != pane_id;
        self.workspace.set_active_pane(pane_id);
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().set_selected_path(Some(path));
        }
        if pane_changed {
            self.sync_address_bar(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn select_activity(&mut self, section: ActivitySection, cx: &mut Context<Self>) {
        self.workspace.select_activity(section);
        cx.notify();
    }

    pub(crate) fn set_bottom_tab(&mut self, tab: BottomTab, cx: &mut Context<Self>) {
        self.workspace.set_bottom_tab(tab);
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
            let shell_split = shell.clone();
            let shell_panel = shell.clone();
            let shell_tab = shell.clone();
            let shell_hidden = shell.clone();
            let shell_refresh = shell.clone();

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
                                .label("View: Toggle Primary Sidebar (Ctrl+B)")
                                .on_click(move |_, _, cx| {
                                    shell_sidebar.update(cx, |this, cx| {
                                        this.workspace.toggle_sidebar();
                                        cx.notify();
                                    });
                                }),
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-toggle-split")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::LayoutDashboard)
                                .label("View: Toggle Split Pane (Ctrl+\\)")
                                .on_click(move |_, window, cx| {
                                    shell_split.update(cx, |this, cx| {
                                        this.toggle_split(window, cx);
                                    });
                                }),
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-toggle-panel")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::PanelBottom)
                                .label("View: Toggle Bottom Panel (Ctrl+J)")
                                .on_click(move |_, _, cx| {
                                    shell_panel.update(cx, |this, cx| {
                                        this.workspace.toggle_bottom_panel();
                                        cx.notify();
                                    });
                                }),
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-new-tab")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::Plus)
                                .label("Tabs: New Tab in Active Pane (Ctrl+T)")
                                .on_click(move |_, window, cx| {
                                    shell_tab.update(cx, |this, cx| {
                                        let pane = this.workspace.active_pane_id();
                                        this.open_new_tab_in(pane, window, cx);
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
                        ))
                        .child(DialogClose::new().child(
                            Button::new("cmd-refresh")
                                .ghost()
                                .w_full()
                                .justify_start()
                                .icon(IconName::RefreshCw)
                                .label("Files: Refresh Directory (F5)")
                                .on_click(move |_, _, cx| {
                                    shell_refresh.update(cx, |this, cx| {
                                        this.drives = fe_win::list_drives();
                                        this.reload_all_panes(cx);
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

    fn render_workspace_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let panes_area = if self.workspace.is_split() {
            h_resizable("pane-split")
                .with_state(&self.pane_split)
                .child(
                    resizable_panel()
                        .size_range(px(240.0)..px(4000.0))
                        .child(self.render_pane(PaneId::Primary, cx)),
                )
                .child(
                    resizable_panel()
                        .size_range(px(240.0)..px(4000.0))
                        .child(self.render_pane(PaneId::Secondary, cx)),
                )
                .into_any_element()
        } else {
            self.render_pane(PaneId::Primary, cx).into_any_element()
        };

        let center_column = if self.workspace.bottom_panel_visible() {
            v_resizable("vertical-split")
                .with_state(&self.vertical_split)
                .child(
                    resizable_panel()
                        .size_range(px(180.0)..px(4000.0))
                        .child(panes_area),
                )
                .child(
                    resizable_panel()
                        .size(px(180.0))
                        .size_range(px(120.0)..px(480.0))
                        .child(self.render_bottom_panel(cx)),
                )
                .into_any_element()
        } else {
            panes_area
        };

        if self.workspace.sidebar_visible() {
            h_resizable("sidebar-split")
                .with_state(&self.sidebar_split)
                .child(
                    resizable_panel()
                        .size(px(240.0))
                        .size_range(px(170.0)..px(420.0))
                        .child(self.render_sidebar(cx)),
                )
                .child(
                    resizable_panel()
                        .size_range(px(360.0)..px(4000.0))
                        .child(center_column),
                )
                .into_any_element()
        } else {
            center_column
        }
    }
}

impl Focusable for ExplorerShell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ExplorerShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("explorer-shell")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.workspace.toggle_sidebar();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleBottomPanel, _, cx| {
                this.workspace.toggle_bottom_panel();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleSplitPane, window, cx| {
                this.toggle_split(window, cx);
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
            .on_action(cx.listener(|this, _: &FocusAddressBar, window, cx| {
                this.address_input.update(cx, |input, cx| {
                    input.focus(window, cx);
                });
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
                    .child(self.render_activity_bar(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.render_workspace_body(cx)),
                    ),
            )
            .child(self.render_status_bar(cx))
    }
}
