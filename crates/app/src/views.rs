use fe_core::{
    ActivitySection, BottomTab, EntryKind, PaneId, SortField, SortOrder, breadcrumb_segments,
    format_bytes,
};
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    status_bar::StatusBar,
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::shell::{ExplorerShell, icon_cache_key};

impl ExplorerShell {
    pub(crate) fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = self.workspace.active_pane().active_tab();
        let can_back = active_tab.can_go_back();
        let can_forward = active_tab.can_go_forward();
        let can_up = active_tab.can_go_up();
        let sidebar_open = self.workspace.sidebar_visible();
        let bottom_open = self.workspace.bottom_panel_visible();
        let is_split = self.workspace.is_split();

        TitleBar::new().child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .pr_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Icon::new(IconName::FolderOpen)
                                .small()
                                .text_color(cx.theme().primary),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .pr_2()
                                .child("file-explorer-re"),
                        )
                        .child(
                            Button::new("nav-back")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ArrowLeft)
                                .disabled(!can_back)
                                .tooltip("Back (Alt+Left)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.go_back(window, cx);
                                })),
                        )
                        .child(
                            Button::new("nav-forward")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ArrowRight)
                                .disabled(!can_forward)
                                .tooltip("Forward (Alt+Right)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.go_forward(window, cx);
                                })),
                        )
                        .child(
                            Button::new("nav-up")
                                .ghost()
                                .xsmall()
                                .icon(IconName::ArrowUp)
                                .disabled(!can_up)
                                .tooltip("Up One Level (Alt+Up)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.go_up(window, cx);
                                })),
                        )
                        .child(
                            Button::new("nav-refresh")
                                .ghost()
                                .xsmall()
                                .icon(IconName::RefreshCw)
                                .tooltip("Refresh (F5)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.drives = fe_win::list_drives();
                                    this.reload_all_panes(cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .max_w(px(540.0))
                        .min_w(px(200.0))
                        .child(Input::new(&self.address_input).xsmall()),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new("title-command-palette")
                                .ghost()
                                .xsmall()
                                .icon(IconName::Search)
                                .tooltip("Command Palette (Ctrl+Shift+P)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_command_palette(window, cx);
                                })),
                        )
                        .child(
                            Button::new("title-toggle-sidebar")
                                .ghost()
                                .xsmall()
                                .selected(sidebar_open)
                                .icon(if sidebar_open {
                                    IconName::PanelLeftClose
                                } else {
                                    IconName::PanelLeftOpen
                                })
                                .tooltip("Toggle Primary Sidebar (Ctrl+B)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.workspace.toggle_sidebar();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("title-toggle-split")
                                .ghost()
                                .xsmall()
                                .selected(is_split)
                                .icon(IconName::LayoutDashboard)
                                .tooltip("Toggle Split Pane (Ctrl+\\)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_split(window, cx);
                                })),
                        )
                        .child(
                            Button::new("title-toggle-bottom")
                                .ghost()
                                .xsmall()
                                .selected(bottom_open)
                                .icon(if bottom_open {
                                    IconName::PanelBottomOpen
                                } else {
                                    IconName::PanelBottom
                                })
                                .tooltip("Toggle Bottom Panel (Ctrl+J)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.workspace.toggle_bottom_panel();
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    pub(crate) fn render_activity_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.workspace.activity();
        let sidebar_open = self.workspace.sidebar_visible();

        let items = [
            (
                "activity-explorer",
                ActivitySection::Explorer,
                IconName::Folder,
                "Explorer",
            ),
            (
                "activity-search",
                ActivitySection::Search,
                IconName::Search,
                "Search & Filter",
            ),
            (
                "activity-bookmarks",
                ActivitySection::Bookmarks,
                IconName::Star,
                "Pinned & Quick Access",
            ),
            (
                "activity-operations",
                ActivitySection::Operations,
                IconName::Inbox,
                "File Operations",
            ),
        ];

        let top_buttons: Vec<AnyElement> = items
            .into_iter()
            .map(|(id, section, icon, tip)| {
                let is_selected = sidebar_open && active == section;
                self.render_activity_button(id, section, icon, tip, is_selected, cx)
                    .into_any_element()
            })
            .collect();

        v_flex()
            .w(px(46.0))
            .h_full()
            .flex_shrink_0()
            .justify_between()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .py_2()
            .child(v_flex().items_center().gap_1().children(top_buttons))
            .child(
                v_flex().items_center().gap_1().child(
                    self.render_activity_button(
                        "activity-settings",
                        ActivitySection::Settings,
                        IconName::Settings,
                        "Settings",
                        sidebar_open && active == ActivitySection::Settings,
                        cx,
                    ),
                ),
            )
    }

    fn render_activity_button(
        &self,
        id: &'static str,
        section: ActivitySection,
        icon: IconName,
        tooltip: &'static str,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .h(px(38.0))
            .items_center()
            .relative()
            .justify_center()
            .when(selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.0))
                        .bottom(px(6.0))
                        .w(px(2.0))
                        .bg(cx.theme().primary),
                )
            })
            .child(
                Button::new(id)
                    .ghost()
                    .small()
                    .selected(selected)
                    .icon(icon)
                    .tooltip(tooltip)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_activity(section, cx);
                    })),
            )
    }

    pub(crate) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let heading = match self.workspace.activity() {
            ActivitySection::Explorer => "EXPLORER",
            ActivitySection::Search => "SEARCH",
            ActivitySection::Bookmarks => "BOOKMARKS",
            ActivitySection::Operations => "OPERATIONS",
            ActivitySection::Settings => "SETTINGS",
        };

        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(
                h_flex()
                    .h(px(32.0))
                    .px_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground)
                            .child(heading),
                    ),
            )
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .child(match self.workspace.activity() {
                        ActivitySection::Explorer => self.render_sidebar_explorer(cx).into_any_element(),
                        ActivitySection::Search => self.render_sidebar_search(cx).into_any_element(),
                        ActivitySection::Bookmarks => self.render_sidebar_bookmarks(cx).into_any_element(),
                        ActivitySection::Operations => self.render_sidebar_operations(cx).into_any_element(),
                        ActivitySection::Settings => self.render_sidebar_settings(cx).into_any_element(),
                    }),
            )
    }

    fn render_sidebar_explorer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_path = self.workspace.active_pane().active_tab().path().to_path_buf();

        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground)
                            .child("QUICK ACCESS"),
                    )
                    .children(self.quick_access.iter().map(|item| {
                        let path = item.path().to_path_buf();
                        let is_active = active_path == path;
                        let id = ElementId::Name(format!("qa-{}", item.name()).into());
                        h_flex()
                            .id(id)
                            .w_full()
                            .px_2()
                            .py_1()
                            .gap_2()
                            .rounded(cx.theme().radius)
                            .items_center()
                            .text_sm()
                            .when(is_active, |this| {
                                this.bg(cx.theme().sidebar_accent)
                                    .text_color(cx.theme().sidebar_accent_foreground)
                            })
                            .hover(|style| style.bg(cx.theme().list_hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let pane = this.workspace.active_pane_id();
                                this.navigate_pane(pane, path.clone(), window, cx);
                            }))
                            .child(
                                Icon::new(IconName::Folder)
                                    .small()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(div().truncate().child(item.name().to_string()))
                    })),
            )
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground)
                            .child("THIS PC"),
                    )
                    .children(self.drives.iter().map(|drive| {
                        let root = drive.root().to_path_buf();
                        let is_active = active_path == root;
                        let id = ElementId::Name(
                            format!("drive-{}", root.to_string_lossy()).into(),
                        );
                        let subtitle = if drive.total_bytes() > 0 {
                            format!(
                                "{} free of {}",
                                format_bytes(drive.free_bytes()),
                                format_bytes(drive.total_bytes())
                            )
                        } else {
                            "Removable / Unready".to_string()
                        };

                        v_flex()
                            .id(id)
                            .w_full()
                            .px_2()
                            .py_1p5()
                            .gap_0p5()
                            .rounded(cx.theme().radius)
                            .when(is_active, |this| {
                                this.bg(cx.theme().sidebar_accent)
                                    .text_color(cx.theme().sidebar_accent_foreground)
                            })
                            .hover(|style| style.bg(cx.theme().list_hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let pane = this.workspace.active_pane_id();
                                this.navigate_pane(pane, root.clone(), window, cx);
                            }))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .text_sm()
                                    .child(
                                        Icon::new(IconName::HardDrive)
                                            .small()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .child(div().truncate().child(drive.display_name())),
                            )
                            .child(
                                div()
                                    .pl_6()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(subtitle),
                            )
                    })),
            )
    }

    fn render_sidebar_search(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .p_1()
            .child(Input::new(&self.search_input).small().cleanable(true))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if self.filter_query.is_empty() {
                        "Type to filter items in the active pane. Indexed search arrives in Phase 1."
                            .to_string()
                    } else {
                        format!("Filtering active pane by \"{}\"", self.filter_query)
                    }),
            )
    }

    fn render_sidebar_bookmarks(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .p_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Pinned Folders"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Custom pinned workspaces and bookmarks will be stored in settings in Phase 1."),
            )
    }

    fn render_sidebar_operations(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_2()
            .p_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child("No active transfers"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Copy, move, and delete jobs via Windows IFileOperation will appear here in Phase 2."),
            )
    }

    fn render_sidebar_settings(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_3()
            .p_1()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .child(div().text_sm().child("Show hidden files"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Shortcut: Ctrl+H"),
                            ),
                    )
                    .child(
                        Switch::new("setting-show-hidden")
                            .checked(self.show_hidden)
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.set_show_hidden(*checked, cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground)
                            .child("WINDOWS 11 INTEGRATION"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Default File Explorer & Open/Save COM dialog registration will be enabled in Phases 3-4."),
                    ),
            )
    }

    pub(crate) fn render_pane(&self, pane_id: PaneId, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return v_flex().size_full().into_any_element();
        };
        let is_active_pane = self.workspace.active_pane_id() == pane_id;
        let active_tab = pane.active_tab();
        let active_tab_index = pane.active_tab_index();
        let tab_count = pane.tabs().len();
        let sort_field = active_tab.sort_field();
        let sort_order = active_tab.sort_order();
        let selected_path = active_tab.selected_path().map(ToOwned::to_owned);
        let breadcrumbs = breadcrumb_segments(active_tab.path());

        let listing = self.listings.get(&pane_id);
        let filter_lower = self.filter_query.trim().to_ascii_lowercase();

        let filtered_entries: Vec<_> = listing
            .map(|list| {
                list.entries
                    .iter()
                    .filter(|entry| {
                        filter_lower.is_empty()
                            || entry.name().to_ascii_lowercase().contains(&filter_lower)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let pane_key = match pane_id {
            PaneId::Primary => "primary",
            PaneId::Secondary => "secondary",
        };
        let scroll_handle = self.scroll_handles.get(&pane_id).cloned();

        v_flex()
            .id(ElementId::Name(format!("pane-{pane_key}").into()))
            .size_full()
            .bg(cx.theme().background)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if this.workspace.active_pane_id() != pane_id {
                        this.workspace.set_active_pane(pane_id);
                        this.sync_address_bar(window, cx);
                        cx.notify();
                    }
                }),
            )
            // 1. VS Code-style Tab Strip
            .child(
                h_flex()
                    .h(px(34.0))
                    .w_full()
                    .bg(cx.theme().tab_bar)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .items_center()
                    .overflow_hidden()
                    .children(pane.tabs().iter().enumerate().map(|(ix, tab)| {
                        let is_selected = ix == active_tab_index;
                        let tab_id = tab.id();
                        h_flex()
                            .id(ElementId::Name(format!("tab-{pane_key}-{tab_id}").into()))
                            .h_full()
                            .px_3()
                            .gap_2()
                            .items_center()
                            .border_r_1()
                            .border_color(cx.theme().border)
                            .when(is_selected, |this| {
                                this.bg(cx.theme().tab_active)
                                    .text_color(cx.theme().tab_active_foreground)
                                    .border_t_2()
                                    .border_color(if is_active_pane {
                                        cx.theme().primary
                                    } else {
                                        cx.theme().border
                                    })
                            })
                            .when(!is_selected, |this| {
                                this.bg(cx.theme().tab)
                                    .text_color(cx.theme().tab_foreground)
                                    .hover(|style| style.bg(cx.theme().secondary_hover))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.select_tab(pane_id, ix, window, cx);
                            }))
                            .child(
                                Icon::new(IconName::Folder)
                                    .xsmall()
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .max_w(px(160.0))
                                    .truncate()
                                    .child(tab.title()),
                            )
                            .when(tab_count > 1, |this| {
                                this.child(
                                    Button::new(ElementId::Name(
                                        format!("close-tab-{pane_key}-{tab_id}").into(),
                                    ))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.close_tab_in(pane_id, ix, window, cx);
                                    })),
                                )
                            })
                    }))
                    .child(
                        div().px_1().child(
                            Button::new(ElementId::Name(format!("new-tab-{pane_key}").into()))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Plus)
                                .tooltip("New Tab (Ctrl+T)")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_new_tab_in(pane_id, window, cx);
                                })),
                        ),
                    ),
            )
            // 2. Breadcrumb Strip
            .child(
                h_flex()
                    .h(px(26.0))
                    .w_full()
                    .px_3()
                    .gap_1()
                    .items_center()
                    .bg(cx.theme().background)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .overflow_hidden()
                    .children(breadcrumbs.into_iter().enumerate().flat_map(|(ix, seg)| {
                        let seg_path = seg.path().to_path_buf();
                        let label = seg.label().to_string();
                        let mut parts: Vec<AnyElement> = Vec::new();
                        if ix > 0 {
                            parts.push(
                                Icon::new(IconName::ChevronRight)
                                    .xsmall()
                                    .text_color(cx.theme().muted_foreground)
                                    .into_any_element(),
                            );
                        }
                        parts.push(
                            div()
                                .id(ElementId::Name(
                                    format!("crumb-{pane_key}-{}", seg_path.to_string_lossy())
                                        .into(),
                                ))
                                .px_1()
                                .rounded(cx.theme().radius)
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .hover(|style| {
                                    style
                                        .bg(cx.theme().list_hover)
                                        .text_color(cx.theme().foreground)
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.navigate_pane(pane_id, seg_path.clone(), window, cx);
                                }))
                                .child(label)
                                .into_any_element(),
                        );
                        parts
                    })),
            )
            // 3. Column Header Bar
            .child(
                h_flex()
                    .h(px(28.0))
                    .w_full()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .bg(cx.theme().table_head)
                    .text_color(cx.theme().table_head_foreground)
                    .border_b_1()
                    .border_color(cx.theme().table_row_border)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(self.render_sort_header(
                        pane_id,
                        "Name",
                        SortField::Name,
                        sort_field,
                        sort_order,
                        None,
                        cx,
                    ))
                    .child(self.render_sort_header(
                        pane_id,
                        "Date Modified",
                        SortField::Modified,
                        sort_field,
                        sort_order,
                        Some(px(140.0)),
                        cx,
                    ))
                    .child(self.render_sort_header(
                        pane_id,
                        "Type",
                        SortField::Type,
                        sort_field,
                        sort_order,
                        Some(px(110.0)),
                        cx,
                    ))
                    .child(self.render_sort_header(
                        pane_id,
                        "Size",
                        SortField::Size,
                        sort_field,
                        sort_order,
                        Some(px(90.0)),
                        cx,
                    )),
            )
            // 4. Virtualized File Rows
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(cx.theme().table)
                    .child(if listing.is_some_and(|l| l.loading) && filtered_entries.is_empty() {
                        div()
                            .p_4()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Loading folder...")
                            .into_any_element()
                    } else if let Some(err) = listing.and_then(|l| l.error.as_ref()) {
                        div()
                            .p_4()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(err.clone())
                            .into_any_element()
                    } else if filtered_entries.is_empty() {
                        div()
                            .p_4()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("This folder is empty.")
                            .into_any_element()
                    } else {
                        let count = filtered_entries.len();
                        let entries_for_list = filtered_entries;
                        let selected_for_list = selected_path;
                        let mut list = uniform_list(
                            ElementId::Name(format!("file-list-{pane_key}").into()),
                            count,
                            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                                range
                                    .map(|ix| {
                                        let entry = &entries_for_list[ix];
                                        let entry_path = entry.path().to_path_buf();
                                        let is_dir = entry.is_dir();
                                        let is_selected = selected_for_list
                                            .as_deref()
                                            .is_some_and(|sel| sel == entry.path());

                                        let cache_key = icon_cache_key(entry);
                                        let shell_icon = match this.icon_cache.get(&cache_key) {
                                            Some(cached) => cached.clone(),
                                            None => {
                                                this.icon_pool.request(
                                                    cache_key,
                                                    entry_path.clone(),
                                                    24,
                                                );
                                                None
                                            }
                                        };

                                        let icon_el: AnyElement = if let Some(render_img) =
                                            shell_icon
                                        {
                                            img(render_img)
                                                .size(px(16.0))
                                                .flex_shrink_0()
                                                .into_any_element()
                                        } else {
                                            let fallback = match entry.kind() {
                                                EntryKind::Directory => IconName::Folder,
                                                EntryKind::Symlink => IconName::ExternalLink,
                                                EntryKind::File => IconName::File,
                                            };
                                            Icon::new(fallback)
                                                .small()
                                                .text_color(if is_dir {
                                                    cx.theme().primary
                                                } else {
                                                    cx.theme().muted_foreground
                                                })
                                                .into_any_element()
                                        };

                                        let size_text = entry
                                            .size_bytes_value()
                                            .map(format_bytes)
                                            .unwrap_or_default();
                                        let row_id = ElementId::Name(
                                            format!(
                                                "row-{pane_key}-{}",
                                                entry.path().to_string_lossy()
                                            )
                                            .into(),
                                        );

                                        h_flex()
                                            .id(row_id)
                                            .h(px(26.0))
                                            .w_full()
                                            .px_3()
                                            .gap_2()
                                            .items_center()
                                            .text_sm()
                                            .when(is_selected, |this| {
                                                this.bg(cx.theme().table_active)
                                                    .text_color(cx.theme().foreground)
                                            })
                                            .when(!is_selected, |this| {
                                                this.hover(|style| {
                                                    style.bg(cx.theme().table_hover)
                                                })
                                            })
                                            .on_click(cx.listener(
                                                move |this, event: &ClickEvent, window, cx| {
                                                    if event.click_count() >= 2 {
                                                        if is_dir {
                                                            this.navigate_pane(
                                                                pane_id,
                                                                entry_path.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        } else {
                                                            fe_win::open_path(&entry_path);
                                                        }
                                                    } else {
                                                        this.select_entry(
                                                            pane_id,
                                                            entry_path.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                },
                                            ))
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(icon_el)
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .when(entry.is_hidden(), |this| {
                                                                this.text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                            })
                                                            .child(entry.name().to_string()),
                                                    )
                                                    .when(entry.is_cloud_placeholder(), |this| {
                                                        this.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .child("(cloud)"),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .w(px(140.0))
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .truncate()
                                                    .child(
                                                        entry.modified_label_value().to_string(),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .w(px(110.0))
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .truncate()
                                                    .child(entry.type_label()),
                                            )
                                            .child(
                                                div()
                                                    .w(px(90.0))
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .text_right()
                                                    .child(size_text),
                                            )
                                    })
                                    .collect()
                            }),
                        )
                        .size_full();
                        if let Some(handle) = scroll_handle {
                            list = list.track_scroll(&handle);
                        }
                        list.into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn render_sort_header(
        &self,
        pane_id: PaneId,
        label: &'static str,
        field: SortField,
        active_field: SortField,
        active_order: SortOrder,
        fixed_width: Option<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pane_key = match pane_id {
            PaneId::Primary => "primary",
            PaneId::Secondary => "secondary",
        };
        let is_active = field == active_field;
        let sort_icon = match active_order {
            SortOrder::Asc => IconName::SortAscending,
            SortOrder::Desc => IconName::SortDescending,
        };

        h_flex()
            .id(ElementId::Name(format!("sort-{pane_key}-{label}").into()))
            .gap_1()
            .items_center()
            .when_some(fixed_width, |this, w| this.w(w).flex_shrink_0())
            .when(fixed_width.is_none(), |this| this.flex_1().min_w_0())
            .when(field == SortField::Size, |this| this.justify_end())
            .hover(|style| style.text_color(cx.theme().foreground))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_sort(pane_id, field, cx);
            }))
            .child(label)
            .when(is_active, |this| {
                this.child(Icon::new(sort_icon).xsmall())
            })
    }

    pub(crate) fn render_bottom_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = self.workspace.bottom_tab();
        let tabs = [
            ("bottom-ops", BottomTab::Operations, "OPERATIONS"),
            ("bottom-preview", BottomTab::Preview, "PREVIEW"),
            ("bottom-term", BottomTab::Terminal, "TERMINAL"),
        ];

        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .h(px(30.0))
                    .px_3()
                    .justify_between()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .children(tabs.into_iter().map(|(id, tab, label)| {
                                let selected = active_tab == tab;
                                div()
                                    .id(id)
                                    .text_xs()
                                    .font_weight(if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if selected {
                                        cx.theme().foreground
                                    } else {
                                        cx.theme().muted_foreground
                                    })
                                    .hover(|style| style.text_color(cx.theme().foreground))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_bottom_tab(tab, cx);
                                    }))
                                    .child(label)
                            })),
                    )
                    .child(
                        Button::new("bottom-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip("Close Panel (Ctrl+J)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.workspace.toggle_bottom_panel();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(match active_tab {
                        BottomTab::Operations => {
                            "No running file operations. Copy/move/delete progress will stream here in Phase 2."
                                .to_string()
                        }
                        BottomTab::Preview => match self.selected_entry() {
                            Some(entry) => format!(
                                "{}  |  {}  |  {}  |  Modified {}",
                                entry.path().display(),
                                entry.type_label(),
                                entry
                                    .size_bytes_value()
                                    .map(format_bytes)
                                    .unwrap_or_else(|| "Folder".to_string()),
                                entry.modified_label_value()
                            ),
                            None => "Select a file or folder to inspect its details.".to_string(),
                        },
                        BottomTab::Terminal => format!(
                            "Working directory: {} (Embedded PowerShell / Windows Terminal launch planned for Phase 2.)",
                            self.workspace.active_pane().active_tab().path().display()
                        ),
                    }),
            )
    }

    pub(crate) fn render_status_bar(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let pane_id = self.workspace.active_pane_id();
        let active_path = self.workspace.active_pane().active_tab().path();
        let item_count = self
            .listings
            .get(&pane_id)
            .map(|l| l.entries.len())
            .unwrap_or(0);

        let selection_summary = self
            .selected_entry()
            .map(|entry| {
                if let Some(size) = entry.size_bytes_value() {
                    format!("1 selected ({})", format_bytes(size))
                } else {
                    "1 folder selected".to_string()
                }
            })
            .unwrap_or_else(|| "No selection".to_string());

        let free_space = self
            .drive_for_path(active_path)
            .map(|d| format!("{} free", format_bytes(d.free_bytes())))
            .unwrap_or_default();

        StatusBar::new()
            .left(format!("{item_count} items"))
            .left(selection_summary)
            .right(free_space)
            .right(if self.show_hidden {
                "Hidden: On"
            } else {
                "Hidden: Off"
            })
            .right("Live Watch · Win11")
    }
}
