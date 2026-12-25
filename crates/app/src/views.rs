use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fe_core::{
    DisplayRow, EntryKind, FileEntry, NameFilter, PaneId, SortField, SortOrder, SplitDirection,
    ViewMode, VirtualLocation, breadcrumb_segments, build_display_rows, expand_tree_rows,
    format_bytes,
};
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    scroll::Scrollbar,
    status_bar::StatusBar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::actions::{
    ToggleExplorerFavorites, ToggleExplorerFrequent, ToggleExplorerHome, ToggleExplorerQuickAccess,
    ToggleExplorerRecent, ToggleExplorerRecycleBin, ToggleExplorerThisPc,
};
use crate::context_menu::{populate_sort_menu, populate_view_menu};
use crate::dnd::{
    DragPreview, DraggedItems, DraggedTab, TabDragPreview, can_drop_into_dir,
    can_drop_paths_into_dir, drop_target_style, pane_drop_target_style, record_item_bounds,
};
use fe_win::ImageKind;
use crate::photos::{
    GAP as PHOTO_GAP, OTHER_W as PHOTO_OTHER_W, PhotoLayout, PhotoLineKind, PhotoSection,
    TARGET_ROW_H as PHOTO_TARGET_H, UNIT as PHOTO_UNIT,
};
use crate::shell::{
    DraggedQuickAccessItem, ExplorerShell, QuickAccessDragPreview, icon_cache_key, image_cache_key,
};
use crate::title_menus::{
    populate_edit_menu, populate_file_menu, populate_go_menu, populate_help_menu,
    populate_window_menu,
};

// Compact-density UI metrics matched directly to D:\Code\rscode (compact_density() == true)
const TITLE_BAR_HEIGHT: f32 = 35.0;
const MENU_FONT_SIZE: f32 = 13.0;
const MENU_ITEM_PX: f32 = 8.0;
const MENU_ITEM_LINE_HEIGHT: f32 = 22.0;
const MENU_ITEM_RADIUS: f32 = 5.0;

const COMMAND_CENTER_HEIGHT: f32 = 24.0;
const COMMAND_CENTER_RADIUS: f32 = 6.0;
const COMMAND_CENTER_FONT_SIZE: f32 = 12.0;

const TOOLBAR_BUTTON_BOX: f32 = 22.0;
const TOOLBAR_ICON_SIZE: f32 = 16.0;
const TOOLBAR_BUTTON_GAP: f32 = 4.0;
const NAV_TO_SEARCH_GAP: f32 = 10.0;

const RAIL_ITEM_BOX: f32 = 34.0;
const RAIL_ICON_SIZE: f32 = 18.0;
const RAIL_GAP: f32 = 4.0;

const TAB_STRIP_HEIGHT: f32 = 34.0;
const TAB_FONT_SIZE: f32 = 13.0;

const BREADCRUMBS_HEIGHT: f32 = 22.0;
const BREADCRUMBS_FONT_SIZE: f32 = 12.0;

/// Matches gpui-kit's `TitleBar` background used by xvw: a vertical gradient
/// from a 55/45 mix of `title_bar` and `background` at the top to `title_bar`.
fn title_bar_background(title_bar: Hsla, background: Hsla) -> Background {
    let title_bar_rgb = title_bar.to_rgb();
    let background_rgb = background.to_rgb();
    let mixed = Hsla::from(Rgba {
        r: title_bar_rgb.r * 0.55 + background_rgb.r * 0.45,
        g: title_bar_rgb.g * 0.55 + background_rgb.g * 0.45,
        b: title_bar_rgb.b * 0.55 + background_rgb.b * 0.45,
        a: title_bar_rgb.a * 0.55 + background_rgb.a * 0.45,
    });

    linear_gradient(
        180.,
        linear_color_stop(mixed, 0.),
        linear_color_stop(title_bar, 1.),
    )
}

const ROW_HEIGHT: f32 = 22.0;
const ROW_FONT_SIZE: f32 = 13.0;
const ROW_ICON_SIZE: f32 = 16.0;

fn selection_bg(is_active_pane: bool, theme: &gpui_kit::component::Theme) -> Hsla {
    if is_active_pane {
        theme.table_active
    } else {
        theme.secondary_hover
    }
}

fn selection_border(is_active_pane: bool, theme: &gpui_kit::component::Theme) -> Hsla {
    if is_active_pane {
        theme.primary
    } else {
        theme.muted_foreground
    }
}

const HIDDEN_ICON_OPACITY: f32 = 0.55;

fn is_dimmed_entry(entry: &FileEntry) -> bool {
    entry.is_hidden() || entry.is_dotfile()
}

fn is_shortcut_entry(entry: &FileEntry) -> bool {
    entry.is_shortcut() || entry.is_link()
}

fn shortcut_overlay_badge(circle_px: f32, inset_px: f32) -> Div {
    div()
        .absolute()
        .left(px(inset_px))
        .bottom(px(inset_px))
        .size(px(circle_px))
        .rounded_full()
        .bg(gpui_kit::black().opacity(0.55))
        .flex()
        .items_center()
        .justify_center()
        .child(
            Icon::new(AssetIcon::ArrowUpRight)
                .size(px((circle_px * 0.55).round()))
                .text_color(gpui_kit::white()),
        )
}

fn shortcut_inline_badge(bg: Hsla, fg: Hsla) -> Div {
    div()
        .size(px(16.0))
        .flex_shrink_0()
        .rounded_full()
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .child(
            Icon::new(AssetIcon::ArrowUpRight)
                .size(px(10.0))
                .text_color(fg),
        )
}

fn approx_char_width_12px(ch: char) -> f32 {
    match ch {
        ' ' => 3.3,
        'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' => 3.2,
        'j' | 't' | 'f' | 'r' | '-' | '(' | ')' | '[' | ']' | '/' | '\\' => 4.3,
        '_' => 5.8,
        '0'..='9' => 6.6,
        'w' | 'm' | 'W' | 'M' | '@' | '%' => 9.5,
        'A'..='Z' => 7.5,
        c if c.is_ascii() => 6.3,
        _ => 11.5,
    }
}

/// Inserts a line break at a natural filename boundary (space, `_`, `-`, `/`, `.ext`, or camelCase)
/// when a 2-line grid label would otherwise wrap mid-word and leave a 1-2 character orphan.
fn wrap_grid_label(name: &str, max_width_px: f32) -> String {
    let limit = (max_width_px - 4.0).max(24.0);
    let total_w: f32 = name.chars().map(approx_char_width_12px).sum();
    if total_w <= limit {
        return name.to_string();
    }

    let mut best_break: Option<(usize, bool)> = None; // (byte_idx, drop_leading_space)
    let mut width = 0.0f32;
    let mut prev: Option<char> = None;

    for (idx, ch) in name.char_indices() {
        // Break BEFORE `.` (keep extension together) or camelCase uppercase transition.
        if idx > 0 && width <= limit {
            let is_dot_break = ch == '.';
            let is_camel_break = prev.is_some_and(|p| p.is_ascii_lowercase()) && ch.is_ascii_uppercase();
            if is_dot_break || is_camel_break {
                best_break = Some((idx, false));
            }
        }

        width += approx_char_width_12px(ch);
        if width > limit {
            break;
        }

        // Break AFTER space or separator (`_`, `-`, `/`).
        let next_idx = idx + ch.len_utf8();
        if next_idx < name.len() {
            if ch == ' ' {
                best_break = Some((idx, true));
            } else if matches!(ch, '_' | '-' | '/') {
                best_break = Some((next_idx, false));
            }
        }
        prev = Some(ch);
    }

    if let Some((split_at, trim_space)) = best_break {
        let left = &name[..split_at];
        let right = if trim_space {
            name[split_at..].trim_start()
        } else {
            &name[split_at..]
        };
        if !left.is_empty() && !right.is_empty() {
            return format!("{left}\n{right}");
        }
    }
    name.to_string()
}
const ROW_INSET_X: f32 = 2.0;

const STATUS_BAR_HEIGHT: f32 = 26.0;
const STATUS_BAR_PX: f32 = 8.0;
const STATUS_BAR_FONT_SIZE: f32 = 12.0;

const SECTION_HEADER_HEIGHT: f32 = 28.0;

impl ExplorerShell {
    /// Crisp icon button matching rscode's `icon(name, box_size, icon_size, color)` geometry.
    fn render_toolbar_icon_button(
        id: impl Into<ElementId>,
        icon: impl Into<Icon>,
        selected: bool,
        disabled: bool,
        tooltip_text: &'static str,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        Self::render_icon_button(
            id,
            icon,
            selected,
            disabled,
            tooltip_text,
            on_click,
            TOOLBAR_ICON_SIZE,
            false,
            cx,
        )
    }

    /// Title-bar icon button using the same colors as gpui-kit's ghost `Button` in xvw.
    fn render_titlebar_icon_button(
        id: impl Into<ElementId>,
        icon: impl Into<Icon>,
        selected: bool,
        disabled: bool,
        tooltip_text: &'static str,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        Self::render_icon_button(
            id,
            icon,
            selected,
            disabled,
            tooltip_text,
            on_click,
            TOOLBAR_ICON_SIZE,
            true,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_icon_button(
        id: impl Into<ElementId>,
        icon: impl Into<Icon>,
        selected: bool,
        disabled: bool,
        tooltip_text: &'static str,
        on_click: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        icon_size: f32,
        xvw_ghost: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let fg = if disabled {
            if xvw_ghost {
                theme.muted_foreground.opacity(0.5)
            } else {
                theme.muted_foreground.opacity(0.4)
            }
        } else if xvw_ghost {
            theme.secondary_foreground
        } else if selected {
            theme.foreground
        } else {
            theme.muted_foreground
        };
        let selected_bg = if xvw_ghost {
            theme.secondary_active
        } else {
            theme.secondary_hover
        };
        let icon: Icon = icon.into();

        Button::new(id.into())
            .text()
            .p_0()
            .tab_stop(false)
            .size(px(TOOLBAR_BUTTON_BOX))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.0))
            .text_color(fg)
            .when(disabled, |this| this.cursor_default())
            .when(selected, |this| this.bg(selected_bg))
            .when(!disabled, |this| {
                this.occlude()
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(on_click))
            })
            .tooltip(tooltip_text)
            .child(if xvw_ghost {
                icon.size(px(icon_size)).into_any_element()
            } else {
                icon.size(px(icon_size))
                    .text_color(fg)
                    .into_any_element()
            })
    }

    fn open_title_menu_at(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();
        let menu_view_state = self.menu_view_state(cx);
        window.defer(cx, move |window, cx| {
            let menu_shell = shell.clone();
            let popup = PopupMenu::build(window, cx, move |menu, window, cx| match ix {
                0 => populate_file_menu(menu, focus.clone(), menu_shell.clone(), window, cx),
                1 => populate_edit_menu(menu, focus.clone(), menu_shell.clone(), cx),
                2 => populate_sort_menu(menu, focus.clone(), menu_view_state, window, cx),
                3 => populate_view_menu(menu, focus.clone(), menu_view_state, true),
                4 => populate_go_menu(menu, focus.clone(), menu_shell.clone(), cx),
                5 => populate_window_menu(menu, focus.clone(), menu_shell.clone(), window, cx),
                6 => populate_help_menu(menu, focus.clone()),
                _ => menu,
            });
            let popup_id = popup.entity_id();
            popup.read(cx).focus_handle(cx).focus(window, cx);
            let _ = shell.update(cx, |this, cx| {
                let sub =
                    cx.subscribe_in(&popup, window, move |this, _, _: &DismissEvent, _, cx| {
                        if this
                            .open_title_menu
                            .as_ref()
                            .is_some_and(|(_, cur, _)| cur.entity_id() == popup_id)
                        {
                            this.open_title_menu = None;
                            cx.notify();
                        }
                    });
                this.open_title_menu = Some((ix, popup, sub));
                cx.notify();
            });
        });
    }

    pub(crate) fn render_title_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_maximized = matches!(window.window_bounds(), WindowBounds::Maximized(_));
        let active_tab = self.workspace.active_pane().active_tab();
        let folder_label = active_tab.title();
        let can_back = active_tab.can_go_back();
        let can_forward = active_tab.can_go_forward();
        let can_up = active_tab.can_go_up();
        let menu_view_state = self.menu_view_state(cx);
        let sidebar_open = menu_view_state.sidebar_open;
        let tab_bar_open = menu_view_state.tab_bar_open;
        let right_panel_open = menu_view_state.right_panel_open;

        let menus = ["File", "Edit", "Sort", "View", "Go", "Window", "Help"];

        let search_center: AnyElement = if self.search_editing {
            let has_query = !self.search_input.read(cx).value().is_empty();
            div()
                .relative()
                .occlude()
                .flex_1()
                .min_w(px(140.0))
                .max_w(px(460.0))
                .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    this.handle_search_key_down(ev, window, cx);
                }))
                .child(
                    Input::new(&self.search_input)
                        .xsmall()
                        .cleanable(false)
                        .prefix(Icon::new(IconName::Search).size(px(14.0)))
                        .when(has_query, |input| {
                            input.suffix(
                                h_flex()
                                    .items_center()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .id("title-search-clear")
                                            .size(px(16.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(3.0))
                                            .cursor_pointer()
                                            .text_color(cx.theme().muted_foreground)
                                            .hover(|s| {
                                                s.bg(cx.theme().secondary_hover)
                                                    .text_color(cx.theme().foreground)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, window, cx| {
                                                    window.prevent_default();
                                                    cx.stop_propagation();
                                                    this.search_popup.clear();
                                                    this.search_input.update(cx, |input, cx| {
                                                        input.set_value(String::new(), window, cx);
                                                        input.focus(window, cx);
                                                    });
                                                    cx.notify();
                                                }),
                                            )
                                            .child(Icon::new(IconName::Close).size(px(12.0))),
                                    )
                                    .child(
                                        div()
                                            .id("title-search-open-results")
                                            .size(px(16.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(3.0))
                                            .cursor_pointer()
                                            .text_color(cx.theme().muted_foreground)
                                            .hover(|s| {
                                                s.bg(cx.theme().secondary_hover)
                                                    .text_color(cx.theme().foreground)
                                            })
                                            .tooltip(|window, cx| {
                                                gpui_kit::component::tooltip::Tooltip::new(
                                                    "Show all results (Shift+Enter)",
                                                )
                                                .build(window, cx)
                                            })
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, window, cx| {
                                                    window.prevent_default();
                                                    cx.stop_propagation();
                                                    this.open_search_results_in_virtual_view(
                                                        window, cx,
                                                    );
                                                }),
                                            )
                                            .child(Icon::new(IconName::ArrowRight).size(px(12.0))),
                                    ),
                            )
                        }),
                )
                .children(self.render_search_popup(cx))
                .into_any_element()
        } else {
            let prompt = if self.search_popup.query.trim().is_empty() {
                folder_label
            } else {
                self.search_popup.query.clone()
            };
            h_flex()
                .id("title-search-trigger")
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .flex_1()
                .min_w(px(140.0))
                .max_w(px(460.0))
                .h(px(COMMAND_CENTER_HEIGHT))
                .px(px(8.0))
                .gap(px(6.0))
                .items_center()
                .justify_center()
                .rounded(px(COMMAND_CENTER_RADIUS))
                .bg(cx.theme().secondary)
                .border_1()
                .border_color(cx.theme().input)
                .hover(|style| style.bg(cx.theme().secondary_hover))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.activate_search(window, cx);
                }))
                .child(
                    Icon::new(IconName::Search)
                        .size(px(14.0))
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .text_size(px(COMMAND_CENTER_FONT_SIZE))
                        .text_color(if self.search_popup.query.trim().is_empty() {
                            cx.theme().muted_foreground
                        } else {
                            cx.theme().foreground
                        })
                        .truncate()
                        .child(prompt),
                )
                .child(
                    div()
                        .px(px(4.0))
                        .py(px(1.0))
                        .rounded(px(3.0))
                        .bg(if cx.theme().is_dark() {
                            cx.theme().background.opacity(0.65)
                        } else {
                            cx.theme().muted
                        })
                        .text_size(px(10.0))
                        .text_color(cx.theme().muted_foreground)
                        .child("Ctrl+F"),
                )
                .into_any_element()
        };

        let title_bar_bg = cx.theme().title_bar;
        let title_bar_fill = title_bar_background(title_bar_bg, cx.theme().background);
        let caption_fg = cx.theme().foreground;
        let caption_hover_fg = cx.theme().secondary_foreground;
        let caption_hover_bg = cx.theme().secondary_hover;
        let caption_active_bg = cx.theme().secondary_active;
        let close_hover_bg = rgb(0xe81123);
        let close_hover_fg = white();
        // Default Windows close button keeps the same red while pressed.
        let close_active_bg = close_hover_bg;

        h_flex()
            .id("app-title-bar")
            .w_full()
            .h(px(TITLE_BAR_HEIGHT))
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .bg(title_bar_fill)
            .border_b_1()
            .border_color(cx.theme().title_bar_border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pl(px(8.0))
                    .pr(px(4.0))
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .window_control_area(WindowControlArea::Drag)
                // Left: Menus (File Edit Sort View Go Window Help) — glides on hover when open
                .child(
                    h_flex()
                        .items_center()
                        .flex_shrink_0()
                        .children(menus.into_iter().enumerate().map(|(ix, label)| {
                            let active_popup = self
                                .open_title_menu
                                .as_ref()
                                .filter(|(open_ix, _, _)| *open_ix == ix)
                                .map(|(_, popup, _)| popup.clone());
                            let is_open = active_popup.is_some();

                            div()
                                .id(ElementId::Name(format!("menu-wrap-{label}").into()))
                                .relative()
                                .occlude()
                                .child(
                                    Button::new(ElementId::Name(format!("menu-{label}").into()))
                                        .ghost()
                                        .xsmall()
                                        .compact()
                                        .min_w_0()
                                        .px(px(MENU_ITEM_PX))
                                        .h(px(MENU_ITEM_LINE_HEIGHT))
                                        .rounded(px(MENU_ITEM_RADIUS))
                                        .text_size(px(MENU_FONT_SIZE))
                                        .selected(is_open)
                                        .label(label)
                                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                            window.prevent_default();
                                            cx.stop_propagation();
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let already_open = this
                                                .open_title_menu
                                                .as_ref()
                                                .is_some_and(|(cur, _, _)| *cur == ix);
                                            if already_open {
                                                this.open_title_menu = None;
                                                cx.notify();
                                            } else {
                                                this.open_title_menu_at(ix, window, cx);
                                            }
                                        })),
                                )
                                .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                                    if *hovered
                                        && this
                                            .open_title_menu
                                            .as_ref()
                                            .is_some_and(|(cur, _, _)| *cur != ix)
                                    {
                                        this.open_title_menu_at(ix, window, cx);
                                    }
                                }))
                                .when_some(active_popup, |el, popup| {
                                    el.child(deferred(
                                        anchored()
                                            .anchor(Anchor::TopLeft)
                                            .snap_to_window_with_margin(px(8.0))
                                            .child(div().occlude().top_1().child(popup)),
                                    ))
                                })
                                .into_any_element()
                        })),
                )
                // Center: Navigation buttons (left of search) + flexible awacode-style search bar
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .justify_center()
                        .px(px((NAV_TO_SEARCH_GAP - 8.0).max(0.0)))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(TOOLBAR_BUTTON_GAP))
                                .mr(px(NAV_TO_SEARCH_GAP))
                                .flex_shrink_0()
                                .child(Self::render_icon_button(
                                    "nav-back",
                                    IconName::ArrowLeft,
                                    false,
                                    !can_back,
                                    "Back (Alt+Left)",
                                    |this, _, window, cx| this.go_back(window, cx),
                                    TOOLBAR_ICON_SIZE + 2.0,
                                    true,
                                    cx,
                                ))
                                .child(Self::render_icon_button(
                                    "nav-forward",
                                    IconName::ArrowRight,
                                    false,
                                    !can_forward,
                                    "Forward (Alt+Right)",
                                    |this, _, window, cx| this.go_forward(window, cx),
                                    TOOLBAR_ICON_SIZE + 2.0,
                                    true,
                                    cx,
                                ))
                                .child(Self::render_icon_button(
                                    "nav-up",
                                    IconName::ArrowUp,
                                    false,
                                    !can_up,
                                    "Up one level (Alt+Up)",
                                    |this, _, window, cx| this.go_up(window, cx),
                                    TOOLBAR_ICON_SIZE + 2.0,
                                    true,
                                    cx,
                                ))
                                .child(Self::render_titlebar_icon_button(
                                    "nav-refresh",
                                    AssetIcon::RotateCw,
                                    false,
                                    false,
                                    "Refresh (F5)",
                                    |this, _, _, cx| {
                                        this.refresh_all(cx);
                                    },
                                    cx,
                                )),
                        )
                        .child(search_center),
                )
                // Right: Navigation pane toggle, Tabs toggle, Details pane toggle — 22x22 / 16px icons
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(TOOLBAR_BUTTON_GAP))
                        .flex_shrink_0()
                        .child(Self::render_titlebar_icon_button(
                            "title-toggle-sidebar",
                            IconName::PanelLeft,
                            sidebar_open,
                            false,
                            if sidebar_open {
                                "Hide navigation pane (Ctrl+B)"
                            } else {
                                "Show navigation pane (Ctrl+B)"
                            },
                            |this, ev, _, cx| {
                                if ev.click_count() >= 2 {
                                    this.workspace.hide_sidebar();
                                } else {
                                    this.workspace.toggle_sidebar();
                                }
                                this.persist_app_settings(false, cx);
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(Self::render_titlebar_icon_button(
                            "title-toggle-tab-bar",
                            AssetIcon::AppWindow,
                            tab_bar_open,
                            false,
                            if tab_bar_open {
                                "Hide tabs"
                            } else {
                                "Show tabs"
                            },
                            |this, _, _, cx| {
                                this.workspace.toggle_tab_bar();
                                this.persist_app_settings(false, cx);
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(Self::render_titlebar_icon_button(
                            "title-toggle-right-panel",
                            IconName::PanelRight,
                            right_panel_open,
                            false,
                            if right_panel_open {
                                "Hide preview & details (Alt+Shift+P)"
                            } else {
                                "Show preview & details (Alt+Shift+P)"
                            },
                            |this, _, _, cx| {
                                this.workspace.toggle_right_panel();
                                this.schedule_preview_upgrade(cx);
                                this.persist_app_settings(false, cx);
                                cx.notify();
                            },
                            cx,
                        )),
                ),
            )
            // Native-style Windows 11 caption controls (46 px wide) with WindowControlArea.
            .child(
                h_flex()
                    .h_full()
                    .flex_shrink_0()
                    .items_center()
                    .child({
                        let min_group = "win-ctrl-min";
                        div()
                            .id("win-ctrl-min")
                            .group(min_group)
                            .w(px(46.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(caption_fg)
                            .window_control_area(WindowControlArea::Min)
                            .hover(move |s| {
                                s.bg(caption_hover_bg).text_color(caption_hover_fg)
                            })
                            .active(move |s| {
                                s.bg(caption_active_bg).text_color(caption_hover_fg)
                            })
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(|_, window, _| {
                                window.minimize_window();
                            })
                            .child(
                                div()
                                    .id("win-ctrl-min-glyph")
                                    .w(px(10.0))
                                    .h(px(1.0))
                                    .bg(caption_fg)
                                    .group_hover(min_group, move |s| s.bg(caption_hover_fg))
                                    .group_active(min_group, move |s| s.bg(caption_hover_fg)),
                            )
                    })
                    .child({
                        let max_group = "win-ctrl-max";
                        div()
                            .id("win-ctrl-max")
                            .group(max_group)
                            .w(px(46.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(caption_fg)
                            .window_control_area(WindowControlArea::Max)
                            .hover(move |s| {
                                s.bg(caption_hover_bg).text_color(caption_hover_fg)
                            })
                            .active(move |s| {
                                s.bg(caption_active_bg).text_color(caption_hover_fg)
                            })
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(|_, window, _| {
                                window.zoom_window();
                            })
                            .child(if is_maximized {
                                div()
                                    .relative()
                                    .size(px(10.0))
                                    .child(
                                        div()
                                            .id("win-ctrl-max-restore-back")
                                            .absolute()
                                            .top_0()
                                            .right_0()
                                            .size(px(8.0))
                                            .border_1()
                                            .border_color(caption_fg)
                                            .group_hover(max_group, move |s| {
                                                s.border_color(caption_hover_fg)
                                            })
                                            .group_active(max_group, move |s| {
                                                s.border_color(caption_hover_fg)
                                            })
                                            .rounded(px(1.0)),
                                    )
                                    .child(
                                        div()
                                            .id("win-ctrl-max-restore-front")
                                            .absolute()
                                            .bottom_0()
                                            .left_0()
                                            .size(px(8.0))
                                            .bg(title_bar_bg)
                                            .border_1()
                                            .border_color(caption_fg)
                                            .group_hover(max_group, move |s| {
                                                s.bg(caption_hover_bg)
                                                    .border_color(caption_hover_fg)
                                            })
                                            .group_active(max_group, move |s| {
                                                s.bg(caption_active_bg)
                                                    .border_color(caption_hover_fg)
                                            })
                                            .rounded(px(1.0)),
                                    )
                                    .into_any_element()
                            } else {
                                div()
                                    .id("win-ctrl-max-glyph")
                                    .size(px(10.0))
                                    .border_1()
                                    .border_color(caption_fg)
                                    .group_hover(max_group, move |s| {
                                        s.border_color(caption_hover_fg)
                                    })
                                    .group_active(max_group, move |s| {
                                        s.border_color(caption_hover_fg)
                                    })
                                    .rounded(px(1.0))
                                    .into_any_element()
                            })
                    })
                    .child(
                        div()
                            .id("win-ctrl-close")
                            .w(px(46.0))
                            .h_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(caption_fg)
                            .window_control_area(WindowControlArea::Close)
                            .hover(move |s| {
                                s.bg(close_hover_bg).text_color(close_hover_fg)
                            })
                            .active(move |s| {
                                s.bg(close_active_bg).text_color(close_hover_fg)
                            })
                            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.window_hwnd != 0 {
                                    fe_win::window::post_close(this.window_hwnd);
                                } else {
                                    window.defer(cx, |window, _| {
                                        window.remove_window();
                                    });
                                }
                            }))
                            .child(Icon::new(IconName::Close).size(px(14.0))),
                    ),
            )
    }

    pub(crate) fn quick_access_icon(item: &fe_core::QuickAccessItem) -> AssetIcon {
        if item.path().parent().is_none() {
            return AssetIcon::HardDrive;
        }
        match item.name() {
            "Home" => AssetIcon::House,
            "Desktop" => AssetIcon::Dock,
            "Downloads" => AssetIcon::FolderDown,
            "Documents" => AssetIcon::FileText,
            "Pictures" => AssetIcon::Image,
            "Music" => AssetIcon::Music,
            "Videos" => AssetIcon::Film,
            _ => AssetIcon::Folder,
        }
    }

    fn drive_short_label(root: &std::path::Path) -> String {
        let s = root.to_string_lossy();
        let trimmed = s.trim_end_matches(['\\', '/']);
        if trimmed.is_empty() {
            s.into_owned()
        } else {
            trimmed.to_string()
        }
    }

    fn visible_explorer_top_items(
        &self,
    ) -> Vec<(&'static str, &'static str, AssetIcon, Option<VirtualLocation>)> {
        let mut items = Vec::with_capacity(4);
        if self.workspace.explorer_show_home() {
            items.push((
                "home",
                "Home",
                AssetIcon::House,
                Some(VirtualLocation::Home),
            ));
        }
        if self.workspace.explorer_show_favorites() {
            items.push((
                "favorites",
                "Favorites",
                AssetIcon::Star,
                Some(VirtualLocation::Favorites),
            ));
        }
        if self.workspace.explorer_show_recent() {
            items.push((
                "recent",
                "Recent",
                AssetIcon::Clock,
                Some(VirtualLocation::Recent),
            ));
        }
        if self.workspace.explorer_show_frequent() {
            items.push((
                "frequent",
                "Frequent",
                AssetIcon::CalendarClock,
                Some(VirtualLocation::Frequent),
            ));
        }
        if self.workspace.explorer_show_recycle_bin() {
            items.push((
                "recycle-bin",
                "Recycle Bin",
                AssetIcon::Trash,
                Some(VirtualLocation::RecycleBin),
            ));
        }
        items
    }

    fn render_explorer_more_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let show_home = self.workspace.explorer_show_home();
        let show_favorites = self.workspace.explorer_show_favorites();
        let show_recent = self.workspace.explorer_show_recent();
        let show_frequent = self.workspace.explorer_show_frequent();
        let show_recycle_bin = self.workspace.explorer_show_recycle_bin();
        let show_qa = self.workspace.explorer_show_quick_access();
        let show_pc = self.workspace.explorer_show_this_pc();
        let focus = self.focus_handle.clone();
        Button::new("sidebar-more")
            .ghost()
            .xsmall()
            .compact()
            .min_w(px(TOOLBAR_BUTTON_BOX))
            .size(px(TOOLBAR_BUTTON_BOX))
            .p_0()
            .px_0()
            .rounded(px(4.0))
            .child(
                Icon::new(IconName::Ellipsis)
                    .size(px(TOOLBAR_ICON_SIZE))
                    .text_color(cx.theme().muted_foreground),
            )
            .tooltip("Views and more actions")
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                menu.action_context(focus.clone())
                    .menu_with_check("Home", show_home, Box::new(ToggleExplorerHome))
                    .menu_with_check(
                        "Favorites",
                        show_favorites,
                        Box::new(ToggleExplorerFavorites),
                    )
                    .menu_with_check("Recent", show_recent, Box::new(ToggleExplorerRecent))
                    .menu_with_check("Frequent", show_frequent, Box::new(ToggleExplorerFrequent))
                    .menu_with_check(
                        "Recycle Bin",
                        show_recycle_bin,
                        Box::new(ToggleExplorerRecycleBin),
                    )
                    .separator()
                    .menu_with_check(
                        "Quick Access",
                        show_qa,
                        Box::new(ToggleExplorerQuickAccess),
                    )
                    .menu_with_check("This PC", show_pc, Box::new(ToggleExplorerThisPc))
            })
    }

    pub(crate) fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.workspace.sidebar_expanded() {
            return self.render_sidebar_rail(cx).into_any_element();
        }

        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(
                h_flex()
                    .h(px(TAB_STRIP_HEIGHT))
                    .pl(px(12.0))
                    .pr(px(6.0))
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground)
                            .child("EXPLORER"),
                    )
                    .child(self.render_explorer_more_button(cx)),
            )
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(px(8.0))
                    .child(self.render_sidebar_explorer(cx)),
            )
            .into_any_element()
    }

    fn render_quick_access_drop_slot(
        &self,
        slot: usize,
        rail: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = ElementId::Name(
            format!(
                "{}-qa-slot-{slot}",
                if rail { "rail" } else { "explorer" }
            )
            .into(),
        );
        div()
            .id(id)
            .h(px(6.0))
            .my(px(-3.0))
            .flex_shrink_0()
            .when(rail, |el| el.w(px(28.0)))
            .when(!rail, |el| el.mx(px(12.0)))
            .drag_over::<DraggedQuickAccessItem>(move |style, dragged, _, cx| {
                if dragged.index != slot && dragged.index + 1 != slot {
                    style.border_t_2().border_color(cx.theme().primary)
                } else {
                    style
                }
            })
            .drag_over::<DraggedItems>(|style, dragged, _, cx| {
                if Self::can_pin_paths_to_quick_access(&dragged.paths) {
                    style.border_t_2().border_color(cx.theme().primary)
                } else {
                    style
                }
            })
            .drag_over::<ExternalPaths>(|style, external, _, cx| {
                if Self::can_pin_paths_to_quick_access(external.paths()) {
                    style.border_t_2().border_color(cx.theme().primary)
                } else {
                    style
                }
            })
            .on_drop::<DraggedQuickAccessItem>(cx.listener(
                move |this, dragged: &DraggedQuickAccessItem, _, cx| {
                    cx.stop_propagation();
                    this.reorder_quick_access(dragged.index, slot, cx);
                },
            ))
            .on_drop::<DraggedItems>(cx.listener(move |this, dragged: &DraggedItems, _, cx| {
                cx.stop_propagation();
                this.pin_to_quick_access_at(dragged.paths.clone(), slot, cx);
            }))
            .on_drop::<ExternalPaths>(cx.listener(move |this, external: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                this.pin_to_quick_access_at(external.paths().to_vec(), slot, cx);
            }))
    }

    fn wrap_rail_indicator(
        item: impl IntoElement,
        is_active: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .relative()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .when(is_active, |row| {
                row.child(
                    div()
                        .absolute()
                        .left_0()
                        .w(px(3.0))
                        .h(px(18.0))
                        .rounded_r(px(2.0))
                        .bg(cx.theme().foreground),
                )
            })
            .child(item)
            .into_any_element()
    }

    fn render_sidebar_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_path = self.workspace.active_pane().active_tab().path().to_path_buf();
        let top_items = self.visible_explorer_top_items();
        let show_qa = self.workspace.explorer_show_quick_access();
        let show_pc = self.workspace.explorer_show_this_pc();
        let has_top = !top_items.is_empty();
        let has_qa = show_qa && !self.quick_access.is_empty();
        let has_pc = show_pc && !self.drives.is_empty();

        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(
                div()
                    .h(px(TAB_STRIP_HEIGHT))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(self.render_explorer_more_button(cx)),
            )
            .child(
                div()
                    .id("sidebar-rail-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .py(px(6.0))
                    .child(
                        v_flex()
                            .w_full()
                            .items_center()
                            .gap(px(RAIL_GAP))
                            .when(has_top, |col| {
                                col.children(top_items.into_iter().map(
                                    |(key, label, icon, virt)| {
                                        let id = ElementId::Name(format!("rail-top-{key}").into());
                                        let is_home_item = virt == Some(VirtualLocation::Home);
                        let is_recycle_item = virt == Some(VirtualLocation::RecycleBin);
                                        let target_path = if is_home_item {
                                            Some(self.effective_home_path())
                                        } else {
                                            virt.map(VirtualLocation::path)
                                        };
                                        let is_active = target_path
                                            .as_ref()
                                            .is_some_and(|p| active_path == *p);
                                        let icon_color = if is_active {
                                            cx.theme().sidebar_accent_foreground
                                        } else {
                                            cx.theme().muted_foreground
                                        };
                                        let ctx_target = target_path.clone();

                                        let btn = Button::new(id)
                                            .text()
                                            .p_0()
                                            .tab_stop(false)
                                            .size(px(RAIL_ITEM_BOX))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .rounded(px(6.0))
                                            .when(is_active, |btn| {
                                                btn.bg(cx.theme().sidebar_accent)
                                            })
                                            .tooltip(label)
                                            .on_mouse_down(
                                                MouseButton::Right,
                                                cx.listener(
                                                    move |this, ev: &MouseDownEvent, window, cx| {
                                                        cx.stop_propagation();
                                                        if is_home_item {
                                                            this.open_sidebar_home_context_menu(
                                                                ev.position,
                                                                window,
                                                                cx,
                                                            );
                                                        } else if is_recycle_item {
                                                            this.open_recycle_bin_sidebar_context_menu(
                                                                ev.position,
                                                                window,
                                                                cx,
                                                            );
                                                        } else {
                                                            this.open_sidebar_top_item_context_menu(
                                                                ctx_target.clone(),
                                                                ev.position,
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    },
                                                ),
                                            )
                                            .when_some(target_path, |btn, path| {
                                                let mid_path = path.clone();
                                                btn.on_mouse_down(
                                                    MouseButton::Middle,
                                                    cx.listener(move |this, _, _, cx| {
                                                        cx.stop_propagation();
                                                        let pane = this.workspace.active_pane_id();
                                                        this.open_new_tab_in_background(
                                                            pane,
                                                            mid_path.clone(),
                                                            cx,
                                                        );
                                                    }),
                                                )
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        let pane = this.workspace.active_pane_id();
                                                        this.navigate_pane(
                                                            pane,
                                                            path.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                ))
                                            })
                                            .child(
                                                Icon::new(icon)
                                                    .size(px(RAIL_ICON_SIZE))
                                                    .text_color(icon_color),
                                            );
                                        Self::wrap_rail_indicator(btn, is_active, cx)
                                    },
                                ))
                            })
                            .when(has_top && (has_qa || has_pc), |col| {
                                col.child(
                                    div()
                                        .w(px(22.0))
                                        .h(px(1.0))
                                        .my(px(4.0))
                                        .bg(cx.theme().sidebar_border),
                                )
                            })
                            .when(has_qa, |col| {
                                col.child(
                                    v_flex()
                                        .w_full()
                                        .items_center()
                                        .gap(px(RAIL_GAP))
                                        .drag_over::<DraggedItems>(|style, dragged, _, cx| {
                                            if Self::can_pin_paths_to_quick_access(&dragged.paths) {
                                                drop_target_style(style, cx)
                                            } else {
                                                style
                                            }
                                        })
                                        .drag_over::<ExternalPaths>(|style, external, _, cx| {
                                            if Self::can_pin_paths_to_quick_access(external.paths())
                                            {
                                                drop_target_style(style, cx)
                                            } else {
                                                style
                                            }
                                        })
                                        .on_drop::<DraggedItems>(cx.listener(
                                            |this, dragged: &DraggedItems, _, cx| {
                                                cx.stop_propagation();
                                                this.pin_to_quick_access(dragged.paths.clone(), cx);
                                            },
                                        ))
                                        .on_drop::<ExternalPaths>(cx.listener(
                                            |this, external: &ExternalPaths, _, cx| {
                                                cx.stop_propagation();
                                                this.pin_to_quick_access(
                                                    external.paths().to_vec(),
                                                    cx,
                                                );
                                            },
                                        ))
                                        .child(self.render_quick_access_drop_slot(0, true, cx))
                                        .children(self.quick_access.iter().enumerate().flat_map(
                                            |(index, item)| {
                                                let path = item.path().to_path_buf();
                                                let name = self.quick_access_display_name(item);
                                                let is_active = active_path == path;
                                                let id = ElementId::Name(
                                                    format!("rail-qa-{}", path.to_string_lossy())
                                                        .into(),
                                                );
                                                let tip = name.clone();
                                                let icon_color = if is_active {
                                                    cx.theme().sidebar_accent_foreground
                                                } else {
                                                    cx.theme().muted_foreground
                                                };

                                                let btn = div()
                                                    .id(id)
                                                    .size(px(RAIL_ITEM_BOX))
                                                    .rounded(px(6.0))
                                                    .on_drag(
                                                        DraggedQuickAccessItem { index, name },
                                                        |drag, _, _, cx| {
                                                            cx.new(|_| {
                                                                QuickAccessDragPreview::new(
                                                                    drag.name.clone(),
                                                                )
                                                            })
                                                        },
                                                    )
                                                    .drag_over::<DraggedQuickAccessItem>(
                                                        move |style, dragged, _, cx| {
                                                            if dragged.index == index {
                                                                style
                                                            } else if dragged.index < index {
                                                                style
                                                                    .border_b_2()
                                                                    .border_color(cx.theme().primary)
                                                            } else {
                                                                style
                                                                    .border_t_2()
                                                                    .border_color(cx.theme().primary)
                                                            }
                                                        },
                                                    )
                                                    .on_drop::<DraggedQuickAccessItem>(cx.listener(
                                                        move |this,
                                                              dragged: &DraggedQuickAccessItem,
                                                              _,
                                                              cx| {
                                                            cx.stop_propagation();
                                                            let target_slot =
                                                                if dragged.index < index {
                                                                    index + 1
                                                                } else {
                                                                    index
                                                                };
                                                            this.reorder_quick_access(
                                                                dragged.index,
                                                                target_slot,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                    .drag_over::<DraggedItems>({
                                                        let dest = path.clone();
                                                        move |style, dragged, window, cx| {
                                                            if can_drop_into_dir(
                                                                dragged,
                                                                &dest,
                                                                window.modifiers(),
                                                            ) {
                                                                drop_target_style(style, cx)
                                                            } else {
                                                                style
                                                            }
                                                        }
                                                    })
                                                    .drag_over::<ExternalPaths>({
                                                        let dest = path.clone();
                                                        move |style, external, window, cx| {
                                                            if can_drop_paths_into_dir(
                                                                external.paths(),
                                                                &dest,
                                                                window.modifiers(),
                                                            ) {
                                                                drop_target_style(style, cx)
                                                            } else {
                                                                style
                                                            }
                                                        }
                                                    })
                                                    .on_drop::<DraggedItems>({
                                                        let dest = path.clone();
                                                        cx.listener(
                                                            move |this,
                                                                  dragged: &DraggedItems,
                                                                  window,
                                                                  cx| {
                                                                cx.stop_propagation();
                                                                this.handle_item_drop(
                                                                    dragged.paths.clone(),
                                                                    dest.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )
                                                    })
                                                    .on_drop::<ExternalPaths>({
                                                        let dest = path.clone();
                                                        cx.listener(
                                                            move |this,
                                                                  external: &ExternalPaths,
                                                                  window,
                                                                  cx| {
                                                                cx.stop_propagation();
                                                                this.handle_item_drop(
                                                                    external.paths().to_vec(),
                                                                    dest.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )
                                                    })
                                                    .on_mouse_down(MouseButton::Right, {
                                                        let ctx_path = path.clone();
                                                        cx.listener(
                                                            move |this,
                                                                  ev: &MouseDownEvent,
                                                                  window,
                                                                  cx| {
                                                                cx.stop_propagation();
                                                                this.open_sidebar_path_context_menu(
                                                                    ctx_path.clone(),
                                                                    ev.position,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )
                                                    })
                                                    .on_mouse_down(MouseButton::Middle, {
                                                        let mid_path = path.clone();
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            let pane =
                                                                this.workspace.active_pane_id();
                                                            this.open_new_tab_in_background(
                                                                pane,
                                                                mid_path.clone(),
                                                                cx,
                                                            );
                                                        })
                                                    })
                                                    .child(
                                                        Button::new(("rail-qa-btn", index))
                                                            .text()
                                                            .p_0()
                                                            .tab_stop(false)
                                                            .size_full()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .rounded(px(6.0))
                                                            .when(is_active, |btn| {
                                                                btn.bg(cx.theme().sidebar_accent)
                                                            })
                                                            .tooltip(tip)
                                                            .on_click(cx.listener(
                                                                move |this, _, window, cx| {
                                                                    let pane = this
                                                                        .workspace
                                                                        .active_pane_id();
                                                                    this.navigate_pane(
                                                                        pane,
                                                                        path.clone(),
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            ))
                                                            .child(
                                                                Icon::new(
                                                                    self.quick_access_display_icon(item),
                                                                )
                                                                .size(px(RAIL_ICON_SIZE))
                                                                .text_color(icon_color),
                                                            ),
                                                    );
                                                let btn = Self::wrap_rail_indicator(
                                                    btn,
                                                    is_active,
                                                    cx,
                                                );

                                                let after_slot = self
                                                    .render_quick_access_drop_slot(
                                                        index + 1,
                                                        true,
                                                        cx,
                                                    )
                                                    .into_any_element();
                                                [btn, after_slot]
                                            },
                                        )),
                                )
                            })
                            .when(has_qa && has_pc, |col| {
                                col.child(
                                    div()
                                        .w(px(22.0))
                                        .h(px(1.0))
                                        .my(px(4.0))
                                        .bg(cx.theme().sidebar_border),
                                )
                            })
                            .when(has_pc, |col| {
                                col.children(self.drives.iter().map(|drive| {
                                    let root = drive.root().to_path_buf();
                                    let is_active = active_path == root;
                                    let id = ElementId::Name(
                                        format!("rail-drive-{}", root.to_string_lossy()).into(),
                                    );
                                    let short_label = Self::drive_short_label(&root);
                                    let tip = if drive.total_bytes() > 0 {
                                        format!(
                                            "{} — {} free of {}",
                                            drive.display_name(),
                                            format_bytes(drive.free_bytes()),
                                            format_bytes(drive.total_bytes())
                                        )
                                    } else {
                                        format!("{} — Removable / Unready", drive.display_name())
                                    };
                                    let fg = if is_active {
                                        cx.theme().sidebar_accent_foreground
                                    } else {
                                        cx.theme().muted_foreground
                                    };

                                    let btn = Button::new(id)
                                        .text()
                                        .p_0()
                                        .tab_stop(false)
                                        .w(px(36.0))
                                        .h_auto()
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .when(is_active, |btn| btn.bg(cx.theme().sidebar_accent))
                                        .drag_over::<DraggedItems>({
                                            let dest = root.clone();
                                            move |style, dragged, window, cx| {
                                                if can_drop_into_dir(
                                                    dragged,
                                                    &dest,
                                                    window.modifiers(),
                                                ) {
                                                    drop_target_style(style, cx)
                                                } else {
                                                    style
                                                }
                                            }
                                        })
                                        .drag_over::<ExternalPaths>({
                                            let dest = root.clone();
                                            move |style, external, window, cx| {
                                                if can_drop_paths_into_dir(
                                                    external.paths(),
                                                    &dest,
                                                    window.modifiers(),
                                                ) {
                                                    drop_target_style(style, cx)
                                                } else {
                                                    style
                                                }
                                            }
                                        })
                                        .on_drop::<DraggedItems>({
                                            let dest = root.clone();
                                            cx.listener(
                                                move |this, dragged: &DraggedItems, window, cx| {
                                                    cx.stop_propagation();
                                                    this.handle_item_drop(
                                                        dragged.paths.clone(),
                                                        dest.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )
                                        })
                                        .on_drop::<ExternalPaths>({
                                            let dest = root.clone();
                                            cx.listener(
                                                move |this, external: &ExternalPaths, window, cx| {
                                                    cx.stop_propagation();
                                                    this.handle_item_drop(
                                                        external.paths().to_vec(),
                                                        dest.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )
                                        })
                                        .tooltip(tip)
                                        .on_mouse_down(MouseButton::Right, {
                                            let ctx_path = root.clone();
                                            cx.listener(
                                                move |this, ev: &MouseDownEvent, window, cx| {
                                                    cx.stop_propagation();
                                                    this.open_sidebar_path_context_menu(
                                                        ctx_path.clone(),
                                                        ev.position,
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )
                                        })
                                        .on_mouse_down(MouseButton::Middle, {
                                            let mid_path = root.clone();
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                let pane = this.workspace.active_pane_id();
                                                this.open_new_tab_in_background(
                                                    pane,
                                                    mid_path.clone(),
                                                    cx,
                                                );
                                            })
                                        })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let pane = this.workspace.active_pane_id();
                                            this.navigate_pane(pane, root.clone(), window, cx);
                                        }))
                                        .child(
                                            v_flex()
                                                .items_center()
                                                .justify_center()
                                                .gap(px(1.0))
                                                .child(
                                                    if drive.kind() == fe_core::DriveKind::Optical {
                                                        Icon::new(AssetIcon::Disc3)
                                                    } else {
                                                        Icon::new(IconName::HardDrive)
                                                    }
                                                    .size(px(16.0))
                                                    .text_color(fg),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(fg)
                                                        .child(short_label),
                                                ),
                                        );
                                    Self::wrap_rail_indicator(btn, is_active, cx)
                                }))
                            }),
                    ),
            )
    }

    fn render_sidebar_section_header(
        id: &'static str,
        title: &'static str,
        expanded: bool,
        on_toggle: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .id(id)
            .h(px(SECTION_HEADER_HEIGHT))
            .mx(px(ROW_INSET_X))
            .pl(px(4.0))
            .pr(px(8.0))
            .rounded(px(4.0))
            .items_center()
            .hover(|style| style.bg(cx.theme().list_hover))
            .on_click(cx.listener(on_toggle))
            .child(
                div()
                    .size(px(16.0))
                    .mx(px(2.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(14.0))
                        .text_color(cx.theme().foreground),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(title),
            )
    }

    fn render_sidebar_explorer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_path = self.workspace.active_pane().active_tab().path().to_path_buf();
        let top_items = self.visible_explorer_top_items();
        let show_qa = self.workspace.explorer_show_quick_access();
        let show_pc = self.workspace.explorer_show_this_pc();
        let qa_expanded = self.workspace.explorer_quick_access_expanded();
        let pc_expanded = self.workspace.explorer_this_pc_expanded();

        if top_items.is_empty() && !show_qa && !show_pc {
            return div()
                .px(px(12.0))
                .py(px(8.0))
                .text_size(px(12.0))
                .text_color(cx.theme().muted_foreground)
                .child("No sections visible. Use the … menu to show items.")
                .into_any_element();
        }

        v_flex()
            .w_full()
            .pt(px(4.0))
            .gap(px(12.0))
            .when(!top_items.is_empty(), |this| {
                this.child(v_flex().w_full().children(top_items.into_iter().map(
                    |(key, label, icon, virt)| {
                        let id = ElementId::Name(format!("explorer-top-{key}").into());
                        let is_home_item = virt == Some(VirtualLocation::Home);
                        let is_recycle_item = virt == Some(VirtualLocation::RecycleBin);
                        let target_path = if is_home_item {
                            Some(self.effective_home_path())
                        } else {
                            virt.map(VirtualLocation::path)
                        };
                        let is_active = target_path
                            .as_ref()
                            .is_some_and(|p| active_path == *p);
                        let ctx_target = target_path.clone();

                        h_flex()
                            .id(id)
                            .h(px(ROW_HEIGHT))
                            .mx(px(ROW_INSET_X))
                            .pl(px(20.0))
                            .pr(px(8.0))
                            .gap(px(6.0))
                            .rounded(px(4.0))
                            .items_center()
                            .text_size(px(ROW_FONT_SIZE))
                            .when(is_active, |row| {
                                row.bg(cx.theme().sidebar_accent)
                                    .text_color(cx.theme().sidebar_accent_foreground)
                            })
                            .when(!is_active, |row| {
                                row.hover(|style| style.bg(cx.theme().list_hover))
                            })
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    if is_home_item {
                                        this.open_sidebar_home_context_menu(
                                            ev.position,
                                            window,
                                            cx,
                                        );
                                    } else if is_recycle_item {
                                        this.open_recycle_bin_sidebar_context_menu(
                                            ev.position,
                                            window,
                                            cx,
                                        );
                                    } else {
                                        this.open_sidebar_top_item_context_menu(
                                            ctx_target.clone(),
                                            ev.position,
                                            window,
                                            cx,
                                        );
                                    }
                                }),
                            )
                            .when_some(target_path, |row, path| {
                                row.on_click(cx.listener(move |this, _, window, cx| {
                                    let pane = this.workspace.active_pane_id();
                                    this.navigate_pane(pane, path.clone(), window, cx);
                                }))
                            })
                            .child(
                                Icon::new(icon)
                                    .size(px(ROW_ICON_SIZE))
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .child(div().min_w_0().truncate().child(label))
                    },
                )))
            })
            .when(show_qa, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .drag_over::<DraggedItems>(|style, dragged, _, cx| {
                            if Self::can_pin_paths_to_quick_access(&dragged.paths) {
                                drop_target_style(style, cx)
                            } else {
                                style
                            }
                        })
                        .drag_over::<ExternalPaths>(|style, external, _, cx| {
                            if Self::can_pin_paths_to_quick_access(external.paths()) {
                                drop_target_style(style, cx)
                            } else {
                                style
                            }
                        })
                        .on_drop::<DraggedItems>(cx.listener(
                            |this, dragged: &DraggedItems, _, cx| {
                                cx.stop_propagation();
                                this.pin_to_quick_access(dragged.paths.clone(), cx);
                            },
                        ))
                        .on_drop::<ExternalPaths>(cx.listener(
                            |this, external: &ExternalPaths, _, cx| {
                                cx.stop_propagation();
                                this.pin_to_quick_access(external.paths().to_vec(), cx);
                            },
                        ))
                        .child(Self::render_sidebar_section_header(
                            "section-quick-access",
                            "Quick Access",
                            qa_expanded,
                            |this, _, _, cx| {
                                this.workspace.toggle_explorer_quick_access_expanded();
                                this.persist_app_settings(false, cx);
                                cx.notify();
                            },
                            cx,
                        ))
                        .when(qa_expanded && self.quick_access.is_empty(), |section| {
                            section.child(
                                div()
                                    .pl(px(20.0))
                                    .pr(px(8.0))
                                    .py(px(4.0))
                                    .text_size(px(11.0))
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Drop folders here to pin"),
                            )
                        })
                        .when(qa_expanded && !self.quick_access.is_empty(), |section| {
                            section
                                .child(self.render_quick_access_drop_slot(0, false, cx))
                                .children(self.quick_access.iter().enumerate().flat_map(
                                    |(index, item)| {
                                        let path = item.path().to_path_buf();
                                        let name = self.quick_access_display_name(item);
                                        let is_active = active_path == path;
                                        let id = ElementId::Name(
                                            format!("qa-{}", path.to_string_lossy()).into(),
                                        );
                                        let row = h_flex()
                                            .id(id)
                                            .h(px(ROW_HEIGHT))
                                            .mx(px(ROW_INSET_X))
                                            .pl(px(20.0))
                                            .pr(px(8.0))
                                            .gap(px(6.0))
                                            .rounded(px(4.0))
                                            .items_center()
                                            .text_size(px(ROW_FONT_SIZE))
                                            .when(is_active, |row| {
                                                row.bg(cx.theme().sidebar_accent)
                                                    .text_color(cx.theme().sidebar_accent_foreground)
                                            })
                                            .when(!is_active, |row| {
                                                row.hover(|style| style.bg(cx.theme().list_hover))
                                            })
                                            .on_drag(
                                                DraggedQuickAccessItem {
                                                    index,
                                                    name: name.clone(),
                                                },
                                                |drag, _, _, cx| {
                                                    cx.new(|_| {
                                                        QuickAccessDragPreview::new(
                                                            drag.name.clone(),
                                                        )
                                                    })
                                                },
                                            )
                                            .drag_over::<DraggedQuickAccessItem>(
                                                move |style, dragged, _, cx| {
                                                    if dragged.index == index {
                                                        style
                                                    } else if dragged.index < index {
                                                        style
                                                            .border_b_2()
                                                            .border_color(cx.theme().primary)
                                                    } else {
                                                        style
                                                            .border_t_2()
                                                            .border_color(cx.theme().primary)
                                                    }
                                                },
                                            )
                                            .on_drop::<DraggedQuickAccessItem>(cx.listener(
                                                move |this,
                                                      dragged: &DraggedQuickAccessItem,
                                                      _,
                                                      cx| {
                                                    cx.stop_propagation();
                                                    let target_slot = if dragged.index < index {
                                                        index + 1
                                                    } else {
                                                        index
                                                    };
                                                    this.reorder_quick_access(
                                                        dragged.index,
                                                        target_slot,
                                                        cx,
                                                    );
                                                },
                                            ))
                                            .drag_over::<DraggedItems>({
                                                let dest = path.clone();
                                                move |style, dragged, window, cx| {
                                                    if can_drop_into_dir(
                                                        dragged,
                                                        &dest,
                                                        window.modifiers(),
                                                    ) {
                                                        drop_target_style(style, cx)
                                                    } else {
                                                        style
                                                    }
                                                }
                                            })
                                            .drag_over::<ExternalPaths>({
                                                let dest = path.clone();
                                                move |style, external, window, cx| {
                                                    if can_drop_paths_into_dir(
                                                        external.paths(),
                                                        &dest,
                                                        window.modifiers(),
                                                    ) {
                                                        drop_target_style(style, cx)
                                                    } else {
                                                        style
                                                    }
                                                }
                                            })
                                            .on_drop::<DraggedItems>({
                                                let dest = path.clone();
                                                cx.listener(
                                                    move |this,
                                                          dragged: &DraggedItems,
                                                          window,
                                                          cx| {
                                                        cx.stop_propagation();
                                                        this.handle_item_drop(
                                                            dragged.paths.clone(),
                                                            dest.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )
                                            })
                                            .on_drop::<ExternalPaths>({
                                                let dest = path.clone();
                                                cx.listener(
                                                    move |this,
                                                          external: &ExternalPaths,
                                                          window,
                                                          cx| {
                                                        cx.stop_propagation();
                                                        this.handle_item_drop(
                                                            external.paths().to_vec(),
                                                            dest.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )
                                            })
                                            .on_mouse_down(MouseButton::Right, {
                                                let ctx_path = path.clone();
                                                cx.listener(
                                                    move |this,
                                                          ev: &MouseDownEvent,
                                                          window,
                                                          cx| {
                                                        cx.stop_propagation();
                                                        this.open_sidebar_path_context_menu(
                                                            ctx_path.clone(),
                                                            ev.position,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )
                                            })
                                            .on_mouse_down(MouseButton::Middle, {
                                                let mid_path = path.clone();
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    let pane = this.workspace.active_pane_id();
                                                    this.open_new_tab_in_background(
                                                        pane,
                                                        mid_path.clone(),
                                                        cx,
                                                    );
                                                })
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                let pane = this.workspace.active_pane_id();
                                                this.navigate_pane(pane, path.clone(), window, cx);
                                            }))
                                            .child(
                                                Icon::new(self.quick_access_display_icon(item))
                                                    .size(px(ROW_ICON_SIZE))
                                                    .text_color(cx.theme().muted_foreground),
                                            )
                                            .child(div().min_w_0().truncate().child(name))
                                            .into_any_element();

                                        let after_slot = self
                                            .render_quick_access_drop_slot(index + 1, false, cx)
                                            .into_any_element();
                                        [row, after_slot]
                                    },
                                ))
                        }),
                )
            })
            .when(show_pc, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .child(Self::render_sidebar_section_header(
                            "section-this-pc",
                            "This PC",
                            pc_expanded,
                            |this, _, _, cx| {
                                this.workspace.toggle_explorer_this_pc_expanded();
                                this.persist_app_settings(false, cx);
                                cx.notify();
                            },
                            cx,
                        ))
                        .when(pc_expanded, |section| {
                            section.children(self.drives.iter().map(|drive| {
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
                                    .mx(px(ROW_INSET_X))
                                    .pl(px(20.0))
                                    .pr(px(8.0))
                                    .py(px(3.0))
                                    .gap(px(1.0))
                                    .rounded(px(4.0))
                                    .when(is_active, |row| {
                                        row.bg(cx.theme().sidebar_accent)
                                            .text_color(cx.theme().sidebar_accent_foreground)
                                    })
                                    .when(!is_active, |row| {
                                        row.hover(|style| style.bg(cx.theme().list_hover))
                                    })
                                    .drag_over::<DraggedItems>({
                                        let dest = root.clone();
                                        move |style, dragged, window, cx| {
                                            if can_drop_into_dir(dragged, &dest, window.modifiers())
                                            {
                                                drop_target_style(style, cx)
                                            } else {
                                                style
                                            }
                                        }
                                    })
                                    .drag_over::<ExternalPaths>({
                                        let dest = root.clone();
                                        move |style, external, window, cx| {
                                            if can_drop_paths_into_dir(
                                                external.paths(),
                                                &dest,
                                                window.modifiers(),
                                            ) {
                                                drop_target_style(style, cx)
                                            } else {
                                                style
                                            }
                                        }
                                    })
                                    .on_drop::<DraggedItems>({
                                        let dest = root.clone();
                                        cx.listener(move |this, dragged: &DraggedItems, window, cx| {
                                            cx.stop_propagation();
                                            this.handle_item_drop(
                                                dragged.paths.clone(),
                                                dest.clone(),
                                                window,
                                                cx,
                                            );
                                        })
                                    })
                                    .on_drop::<ExternalPaths>({
                                        let dest = root.clone();
                                        cx.listener(move |this, external: &ExternalPaths, window, cx| {
                                            cx.stop_propagation();
                                            this.handle_item_drop(
                                                external.paths().to_vec(),
                                                dest.clone(),
                                                window,
                                                cx,
                                            );
                                        })
                                    })
                                    .on_mouse_down(MouseButton::Right, {
                                        let ctx_path = root.clone();
                                        cx.listener(
                                            move |this, ev: &MouseDownEvent, window, cx| {
                                                cx.stop_propagation();
                                                this.open_sidebar_path_context_menu(
                                                    ctx_path.clone(),
                                                    ev.position,
                                                    window,
                                                    cx,
                                                );
                                            },
                                        )
                                    })
                                    .on_mouse_down(MouseButton::Middle, {
                                        let mid_path = root.clone();
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let pane = this.workspace.active_pane_id();
                                            this.open_new_tab_in_background(
                                                pane,
                                                mid_path.clone(),
                                                cx,
                                            );
                                        })
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let pane = this.workspace.active_pane_id();
                                        this.navigate_pane(pane, root.clone(), window, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .gap(px(6.0))
                                            .items_center()
                                            .text_size(px(ROW_FONT_SIZE))
                                            .child(
                                                if drive.kind() == fe_core::DriveKind::Optical {
                                                    Icon::new(AssetIcon::Disc3)
                                                } else {
                                                    Icon::new(IconName::HardDrive)
                                                }
                                                .size(px(ROW_ICON_SIZE))
                                                .text_color(cx.theme().muted_foreground),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(drive.display_name()),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .pl(px(22.0))
                                            .text_size(px(11.0))
                                            .text_color(cx.theme().muted_foreground)
                                            .truncate()
                                            .child(subtitle),
                                    )
                            }))
                        }),
                )
            })
            .into_any_element()
    }

    pub(crate) fn render_pane(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_home = self.workspace.pane(pane_id).is_some_and(|p| {
            VirtualLocation::from_path(p.active_tab().path()) == Some(VirtualLocation::Home)
        });
        let home_el = is_home.then(|| self.render_home_view(pane_id, cx));
        let home_width_cell = is_home.then(|| {
            self.pane_widths
                .entry(pane_id)
                .or_insert_with(|| Rc::new(Cell::new(1024.0)))
                .clone()
        });

        let Some(pane) = self.workspace.pane(pane_id) else {
            return v_flex().size_full().into_any_element();
        };
        let active_tab = pane.active_tab();
        let active_tab_index = pane.active_tab_index();
        let tab_count = pane.tabs().len();
        let sort_field = active_tab.sort_field();
        let sort_order = active_tab.sort_order();
        let group_by = active_tab.group_by();
        let group_order = active_tab.group_order();
        let view_mode = active_tab.view_mode();
        let tab_view_settings = active_tab.view_settings();
        let collapsed_groups = active_tab.collapsed_groups().clone();
        let expanded_dirs = active_tab.expanded_dirs().clone();
        let column_chain = active_tab.column_chain().to_vec();
        let selected_paths = active_tab.selected_paths().clone();
        let current_path = active_tab.path().to_path_buf();
        let breadcrumbs = breadcrumb_segments(&current_path);

        let is_active_pane = self.workspace.active_pane_id() == pane_id;
        let is_split = self.workspace.is_split();
        let tab_bar_visible = self.workspace.tab_bar_visible();
        let is_virtual = VirtualLocation::from_path(&current_path).is_some();
        let is_recycle_bin =
            VirtualLocation::from_path(&current_path) == Some(VirtualLocation::RecycleBin);
        let is_accessed_view = VirtualLocation::from_path(&current_path)
            .is_some_and(VirtualLocation::is_accessed_sorted);
        let editing_address = self
            .address_bar
            .as_ref()
            .is_some_and(|b| b.pane_id == pane_id);
        let path_bar_visible = (self.workspace.path_bar_visible() && !is_virtual) || editing_address;
        let show_extensions = active_tab.show_extensions();
        let can_close_tab = tab_count > 1 || is_split;

        let listing = self.listings.get(&pane_id);
        let name_filter = NameFilter::parse(&self.filter_query);

        let filtered_entries: Vec<_> = listing
            .map(|list| {
                list.entries
                    .iter()
                    .filter(|entry| name_filter.is_empty() || name_filter.matches(entry))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let display_rows = build_display_rows(
            &filtered_entries,
            group_by,
            group_order,
            now_ms,
            &collapsed_groups,
        );

        let pane_key = pane_id.0;
        let scroll_handle = self.scroll_handles.get(&pane_id).cloned();
        let grid_scroll_handle = self.grid_scroll_handles.get(&pane_id).cloned();

        let body_bounds = self
            .pane_body_bounds
            .entry(pane_id)
            .or_insert_with(|| Rc::new(Cell::new(Bounds::default())))
            .clone();
        let item_bounds = self
            .pane_item_bounds
            .entry(pane_id)
            .or_insert_with(|| Rc::new(RefCell::new(Vec::new())))
            .clone();
        item_bounds.borrow_mut().clear();

        let marquee_overlay: Option<AnyElement> = self
            .marquee
            .as_ref()
            .filter(|m| m.active && m.pane_id == pane_id)
            .map(|m| {
                let b = body_bounds.get();
                let rect = m.rect();
                let bw: f32 = b.size.width.into();
                let bh: f32 = b.size.height.into();
                let x1: f32 = (rect.origin.x - b.origin.x).into();
                let y1: f32 = (rect.origin.y - b.origin.y).into();
                let x2: f32 = (rect.origin.x + rect.size.width - b.origin.x).into();
                let y2: f32 = (rect.origin.y + rect.size.height - b.origin.y).into();
                let cx1 = x1.clamp(0.0, bw.max(0.0));
                let cy1 = y1.clamp(0.0, bh.max(0.0));
                let cx2 = x2.clamp(0.0, bw.max(0.0));
                let cy2 = y2.clamp(0.0, bh.max(0.0));
                div()
                    .absolute()
                    .left(px(cx1))
                    .top(px(cy1))
                    .w(px((cx2 - cx1).max(0.0)))
                    .h(px((cy2 - cy1).max(0.0)))
                    .rounded(px(2.0))
                    .bg(cx.theme().primary.opacity(0.14))
                    .border_1()
                    .border_color(cx.theme().primary.opacity(0.75))
                    .into_any_element()
            });
        let body_bounds_for_canvas = body_bounds.clone();
        let miller_scroll_handle = self.miller_scroll_handles.get(&pane_id).cloned();

        v_flex()
            .id(ElementId::Name(format!("pane-{pane_key}").into()))
            .size_full()
            .bg(cx.theme().background)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    if this.workspace.active_pane_id() != pane_id {
                        this.workspace.set_active_pane(pane_id);
                        this.schedule_preview_upgrade(cx);
                        cx.notify();
                    }
                }),
            )
            // 1. Flat rscode-style Tab Strip (32px height, 13px font) + Split H / V
            .when(tab_bar_visible, |this| {
                let tab_bar_bounds = self
                    .pane_tab_bar_bounds
                    .entry(pane_id)
                    .or_insert_with(|| Rc::new(Cell::new(Bounds::default())))
                    .clone();
                let tab_bounds_list = self
                    .pane_tab_bounds
                    .entry(pane_id)
                    .or_insert_with(|| Rc::new(RefCell::new(Vec::new())))
                    .clone();
                tab_bounds_list.borrow_mut().clear();
                let drop_slot = self
                    .tab_drop_indicator
                    .and_then(|(pid, slot)| (pid == pane_id).then_some(slot));
                let tab_count = pane.tabs().len();
                let drop_arrow = |cx: &App| {
                    div()
                        .w(px(0.0))
                        .h_full()
                        .relative()
                        .flex_shrink_0()
                        .child(
                            div()
                                .absolute()
                                .left(px(-6.0))
                                .top(px(0.0))
                                .child(
                                    Icon::new(IconName::ChevronDown)
                                        .size(px(12.0))
                                        .text_color(cx.theme().primary),
                                ),
                        )
                };
                this.child(
                h_flex()
                    .relative()
                    .h(px(TAB_STRIP_HEIGHT))
                    .w_full()
                    .bg(cx.theme().tab_bar)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .items_center()
                    .justify_between()
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                tab_bar_bounds.set(bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .child(
                        h_flex()
                            .h_full()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .overflow_hidden()
                            .on_drop::<DraggedTab>(cx.listener(
                                move |this, dragged: &DraggedTab, window, cx| {
                                    cx.stop_propagation();
                                    this.handle_tab_drop(dragged, pane_id, None, window, cx);
                                },
                            ))
                            .children(pane.tabs().iter().enumerate().map(|(ix, tab)| {
                                let is_selected = ix == active_tab_index;
                                let tab_id = tab.id();
                                let tab_path = tab.path().to_path_buf();
                                let tab_title = Self::tab_display_title(&self.drives, tab);
                                let tab_bounds_for_ix = tab_bounds_list.clone();
                                let show_arrow_before = drop_slot == Some(ix);
                                let tab_drag_payload = DraggedTab {
                                    source_window: window.window_handle().window_id(),
                                    source_shell: cx.entity().downgrade(),
                                    pane_id,
                                    tab_id,
                                    path: tab_path.clone(),
                                    title: tab_title.clone(),
                                };
                                h_flex()
                                    .id(ElementId::Name(format!("tab-{pane_key}-{tab_id}").into()))
                                    .relative()
                                    .h_full()
                                    .min_w(px(110.0))
                                    .max_w(px(220.0))
                                    .px_3()
                                    .py_1()
                                    .gap_2()
                                    .items_center()
                                    .cursor_pointer()
                                    .border_r_1()
                                    .border_color(cx.theme().border)
                                    .child(
                                        canvas(
                                            move |bounds, _, _| {
                                                tab_bounds_for_ix.borrow_mut().push((ix, bounds));
                                            },
                                            |_, _, _, _| {},
                                        )
                                        .absolute()
                                        .inset_0(),
                                    )
                                    .when(show_arrow_before, |el| {
                                        el.child(
                                            div()
                                                .absolute()
                                                .left(px(-6.0))
                                                .top(px(0.0))
                                                .child(
                                                    Icon::new(IconName::ChevronDown)
                                                        .size(px(12.0))
                                                        .text_color(cx.theme().primary),
                                                ),
                                        )
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, ev: &MouseDownEvent, _, _| {
                                            this.dragging_tab =
                                                Some((pane_id, tab_id, ev.position, false));
                                        }),
                                    )
                                    .when(can_close_tab, |el| {
                                        el.on_mouse_down(
                                            MouseButton::Middle,
                                            cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.close_tab_in(pane_id, ix, window, cx);
                                            }),
                                        )
                                    })
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.open_tab_context_menu(
                                                pane_id,
                                                ix,
                                                ev.position,
                                                window,
                                                cx,
                                            );
                                        }),
                                    )
                                    .on_drag(tab_drag_payload, |d, offset, window, cx| {
                                        crate::dnd::start_tab_drag_popup(
                                            d.title.clone(),
                                            window.display(cx).map(|disp| disp.id()),
                                            cx,
                                        );
                                        cx.new(|_| TabDragPreview::new(d.title.clone(), offset))
                                    })
                                    .on_drop::<DraggedTab>(cx.listener(
                                        move |this, dragged: &DraggedTab, window, cx| {
                                            cx.stop_propagation();
                                            this.handle_tab_drop(
                                                dragged,
                                                pane_id,
                                                Some(ix),
                                                window,
                                                cx,
                                            );
                                        },
                                    ))
                                    .when(is_selected, |this| {
                                        let show_tab_indicator =
                                            crate::settings::app_settings(cx).show_tab_indicator;
                                        this.bg(cx.theme().background)
                                            .text_color(if is_active_pane {
                                                cx.theme().foreground
                                            } else {
                                                cx.theme().muted_foreground
                                            })
                                            .when(show_tab_indicator, |this| {
                                                this.child(
                                                    div()
                                                        .absolute()
                                                        .top_0()
                                                        .left_0()
                                                        .right_0()
                                                        .h(px(2.0))
                                                        .bg(if is_active_pane {
                                                            cx.theme().primary
                                                        } else {
                                                            cx.theme().primary.opacity(0.35)
                                                        }),
                                                )
                                            })
                                    })
                                    .when(!is_selected, |this| {
                                        let tab_hover_path = tab_path.clone();
                                        let tab_hover_path_ext = tab_path.clone();
                                        this.bg(cx.theme().tab_bar)
                                            .text_color(cx.theme().muted_foreground)
                                            .hover(|style| style.bg(cx.theme().accent))
                                            .on_drag_move::<DraggedItems>(cx.listener(
                                                move |this,
                                                      ev: &DragMoveEvent<DraggedItems>,
                                                      window,
                                                      cx| {
                                                    let sources = ev.drag(cx).paths.clone();
                                                    this.handle_drag_move_over_tab(
                                                        pane_id,
                                                        ix,
                                                        &tab_hover_path,
                                                        &sources,
                                                        ev.bounds.contains(&ev.event.position),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            ))
                                            .on_drag_move::<ExternalPaths>(cx.listener(
                                                move |this,
                                                      ev: &DragMoveEvent<ExternalPaths>,
                                                      window,
                                                      cx| {
                                                    let sources = ev.drag(cx).paths().to_vec();
                                                    this.handle_drag_move_over_tab(
                                                        pane_id,
                                                        ix,
                                                        &tab_hover_path_ext,
                                                        &sources,
                                                        ev.bounds.contains(&ev.event.position),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            ))
                                    })
                                    .drag_over::<DraggedItems>({
                                        let dest = tab_path.clone();
                                        move |style, dragged, window, cx| {
                                            if can_drop_into_dir(dragged, &dest, window.modifiers())
                                            {
                                                drop_target_style(style, cx)
                                            } else {
                                                style
                                            }
                                        }
                                    })
                                    .drag_over::<ExternalPaths>({
                                        let dest = tab_path.clone();
                                        move |style, external, window, cx| {
                                            if can_drop_paths_into_dir(
                                                external.paths(),
                                                &dest,
                                                window.modifiers(),
                                            ) {
                                                drop_target_style(style, cx)
                                            } else {
                                                style
                                            }
                                        }
                                    })
                                    .on_drop::<DraggedItems>({
                                        let dest = tab_path.clone();
                                        cx.listener(move |this, dragged: &DraggedItems, window, cx| {
                                            cx.stop_propagation();
                                            this.handle_item_drop(
                                                dragged.paths.clone(),
                                                dest.clone(),
                                                window,
                                                cx,
                                            );
                                        })
                                    })
                                    .on_drop::<ExternalPaths>({
                                        let dest = tab_path.clone();
                                        cx.listener(move |this, external: &ExternalPaths, window, cx| {
                                            cx.stop_propagation();
                                            this.handle_item_drop(
                                                external.paths().to_vec(),
                                                dest.clone(),
                                                window,
                                                cx,
                                            );
                                        })
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.select_tab(pane_id, ix, window, cx);
                                    }))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(TAB_FONT_SIZE))
                                            .truncate()
                                            .child(tab_title),
                                    )
                                    .when(can_close_tab, |this| {
                                        this.child(
                                            div()
                                                .id(ElementId::Name(
                                                    format!("close-tab-{pane_key}-{tab_id}").into(),
                                                ))
                                                .size(px(18.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .rounded(px(4.0))
                                                .hover(|style| {
                                                    style.bg(cx.theme().secondary_hover)
                                                })
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.close_tab_in(pane_id, ix, window, cx);
                                                }))
                                                .child(
                                                    Icon::new(IconName::Close)
                                                        .size(px(12.0))
                                                        .text_color(cx.theme().muted_foreground),
                                                ),
                                        )
                                    })
                            }))
                            .when(drop_slot == Some(tab_count), |strip| {
                                strip.child(drop_arrow(cx))
                            })
                            .child(
                                h_flex()
                                    .h_full()
                                    .flex_1()
                                    .items_center()
                                    .px(px(4.0))
                                    .child(Self::render_toolbar_icon_button(
                                        ElementId::Name(format!("new-tab-{pane_key}").into()),
                                        IconName::Plus,
                                        false,
                                        false,
                                        "New tab (Ctrl+T)",
                                        move |this, _, window, cx| {
                                            this.open_new_tab_in(pane_id, window, cx);
                                        },
                                        cx,
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .h_full()
                            .items_center()
                            .gap(px(TOOLBAR_BUTTON_GAP))
                            .px(px(6.0))
                            .flex_shrink_0()
                            .child(Self::render_toolbar_icon_button(
                                ElementId::Name(format!("split-h-{pane_key}").into()),
                                AssetIcon::Columns2,
                                false,
                                false,
                                "Split right (Ctrl+\\)",
                                move |this, _, _, cx| {
                                    this.split_pane(pane_id, SplitDirection::Horizontal, cx);
                                },
                                cx,
                            ))
                            .child(Self::render_toolbar_icon_button(
                                ElementId::Name(format!("split-v-{pane_key}").into()),
                                AssetIcon::Rows2,
                                false,
                                false,
                                "Split down (Ctrl+Shift+\\)",
                                move |this, _, _, cx| {
                                    this.split_pane(pane_id, SplitDirection::Vertical, cx);
                                },
                                cx,
                            ))
                            .child({
                                let shell_more = cx.entity().downgrade();
                                Button::new(ElementId::Name(
                                    format!("tab-more-{pane_key}").into(),
                                ))
                                .ghost()
                                .xsmall()
                                .compact()
                                .min_w(px(TOOLBAR_BUTTON_BOX))
                                .size(px(TOOLBAR_BUTTON_BOX))
                                .p_0()
                                .px_0()
                                .rounded(px(4.0))
                                .child(
                                    Icon::new(IconName::Ellipsis)
                                        .size(px(TOOLBAR_ICON_SIZE))
                                        .text_color(cx.theme().muted_foreground),
                                )
                                .tooltip("More pane actions")
                                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                    let s_close = shell_more.clone();
                                    let s_others = shell_more.clone();
                                    menu.min_w(px(170.0))
                                        .item(
                                            PopupMenuItem::new("Close pane")
                                                .disabled(!is_split)
                                                .on_click(move |_, _, cx| {
                                                    let _ = s_close.update(cx, |s, cx| {
                                                        s.close_pane_by_id(pane_id, cx);
                                                    });
                                                }),
                                        )
                                        .item(
                                            PopupMenuItem::new("Close other panes")
                                                .disabled(!is_split)
                                                .on_click(move |_, _, cx| {
                                                    let _ = s_others.update(cx, |s, cx| {
                                                        s.close_other_panes(pane_id, cx);
                                                    });
                                                }),
                                        )
                                })
                            }),
                    ),
            )
            })
            // 2. Breadcrumb Strip / Editable Address Bar (22px height, matching rscode BREADCRUMBS_HEIGHT)
            .when(path_bar_visible, |this| {
                if let Some(address_el) = self.render_address_bar_input(pane_id, cx) {
                    return this.child(address_el);
                }
                this.child(
                h_flex()
                    .h(px(BREADCRUMBS_HEIGHT))
                    .w_full()
                    .px(px(12.0))
                    .gap(px(2.0))
                    .items_center()
                    .bg(cx.theme().background)
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.open_address_bar(pane_id, window, cx);
                        }),
                    )
                    .children({
                        let open_crumb = self.open_crumb_dropdown.clone();
                        let next_paths: Vec<Option<std::path::PathBuf>> = (0..breadcrumbs.len())
                            .map(|i| breadcrumbs.get(i + 1).map(|s| s.path().to_path_buf()))
                            .collect();
                        breadcrumbs
                            .into_iter()
                            .enumerate()
                            .flat_map(|(ix, seg)| {
                                let seg_path = seg.path().to_path_buf();
                                let seg_path_ctx = seg_path.clone();
                                let seg_path_chevron = seg_path.clone();
                                let active_child = next_paths[ix].clone();
                                let is_dropdown_open = open_crumb
                                    .as_ref()
                                    .is_some_and(|(pid, p)| *pid == pane_id && p == &seg_path);
                                let label = seg.label().to_string();
                                let mut parts: Vec<AnyElement> = Vec::new();
                                parts.push(
                                    div()
                                        .id(ElementId::Name(
                                            format!(
                                                "crumb-{pane_key}-{}",
                                                seg_path.to_string_lossy()
                                            )
                                            .into(),
                                        ))
                                        .px(px(4.0))
                                        .rounded(px(3.0))
                                        .text_size(px(BREADCRUMBS_FONT_SIZE))
                                        .text_color(cx.theme().muted_foreground)
                                        .hover(|style| {
                                            style
                                                .bg(cx.theme().list_hover)
                                                .text_color(cx.theme().foreground)
                                        })
                                        .drag_over::<DraggedItems>({
                                            let dest = seg_path.clone();
                                            move |style, dragged, window, cx| {
                                                if can_drop_into_dir(
                                                    dragged,
                                                    &dest,
                                                    window.modifiers(),
                                                ) {
                                                    drop_target_style(style, cx)
                                                } else {
                                                    style
                                                }
                                            }
                                        })
                                        .drag_over::<ExternalPaths>({
                                            let dest = seg_path.clone();
                                            move |style, external, window, cx| {
                                                if can_drop_paths_into_dir(
                                                    external.paths(),
                                                    &dest,
                                                    window.modifiers(),
                                                ) {
                                                    drop_target_style(style, cx)
                                                } else {
                                                    style
                                                }
                                            }
                                        })
                                        .on_drop::<DraggedItems>({
                                            let dest = seg_path.clone();
                                            cx.listener(
                                                move |this, dragged: &DraggedItems, window, cx| {
                                                    cx.stop_propagation();
                                                    this.handle_item_drop(
                                                        dragged.paths.clone(),
                                                        dest.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )
                                        })
                                        .on_drop::<ExternalPaths>({
                                            let dest = seg_path.clone();
                                            cx.listener(
                                                move |this,
                                                      external: &ExternalPaths,
                                                      window,
                                                      cx| {
                                                    cx.stop_propagation();
                                                    this.handle_item_drop(
                                                        external.paths().to_vec(),
                                                        dest.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .on_mouse_down(MouseButton::Middle, {
                                            let mid_path = seg_path.clone();
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.open_new_tab_in_background(
                                                    pane_id,
                                                    mid_path.clone(),
                                                    cx,
                                                );
                                            })
                                        })
                                        .on_mouse_down(
                                            MouseButton::Right,
                                            cx.listener(
                                                move |this, ev: &MouseDownEvent, window, cx| {
                                                    cx.stop_propagation();
                                                    this.open_breadcrumb_context_menu(
                                                        pane_id,
                                                        seg_path_ctx.clone(),
                                                        ev.position,
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            ),
                                        )
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.navigate_pane(
                                                pane_id,
                                                seg_path.clone(),
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(label)
                                        .into_any_element(),
                                );
                                parts.push(
                                    div()
                                        .id(ElementId::Name(
                                            format!(
                                                "crumb-arrow-{pane_key}-{}",
                                                seg_path_chevron.to_string_lossy()
                                            )
                                            .into(),
                                        ))
                                        .w(px(20.0))
                                        .h(px(20.0))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(3.0))
                                        .text_color(if is_dropdown_open {
                                            cx.theme().foreground
                                        } else {
                                            cx.theme().muted_foreground
                                        })
                                        .when(is_dropdown_open, |el| el.bg(cx.theme().list_hover))
                                        .hover(|style| {
                                            style
                                                .bg(cx.theme().list_hover)
                                                .text_color(cx.theme().foreground)
                                        })
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |this, ev: &MouseDownEvent, window, cx| {
                                                    cx.stop_propagation();
                                                    this.open_breadcrumb_children_menu(
                                                        pane_id,
                                                        seg_path_chevron.clone(),
                                                        active_child.clone(),
                                                        ev.position,
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            ),
                                        )
                                        .child(
                                            Icon::new(if is_dropdown_open {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .size(px(12.0)),
                                        )
                                        .into_any_element(),
                                );
                                parts
                            })
                            .collect::<Vec<_>>()
                    }),
            )
            })
            // 3. Column Header Bar (shown in Details and Tree Details views)
            .when(
                !is_home && matches!(view_mode, ViewMode::Details | ViewMode::TreeDetails),
                |this| {
                    this.child(
                h_flex()
                    .h(px(24.0))
                    .w_full()
                    .px(px(10.0))
                    .items_center()
                    .bg(cx.theme().table_head)
                    .text_color(cx.theme().table_head_foreground)
                    .border_b_1()
                    .border_color(cx.theme().table_row_border)
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .child(self.render_sort_header(
                        pane_id,
                        "Name",
                        SortField::Name,
                        sort_field,
                        sort_order,
                        px(300.0),
                        1.0,
                        0.02,
                        true,
                        cx,
                    ))
                    .when(is_accessed_view, |hdr| {
                        hdr.child(self.render_sort_header(
                            pane_id,
                            "Date accessed",
                            SortField::Modified,
                            sort_field,
                            sort_order,
                            px(132.0),
                            0.0,
                            1.5,
                            true,
                            cx,
                        ))
                        .child(self.render_sort_header(
                            pane_id,
                            "Location",
                            SortField::Type,
                            sort_field,
                            sort_order,
                            px(200.0),
                            0.25,
                            1.8,
                            false,
                            cx,
                        ))
                    })
                    .when(!is_accessed_view, |hdr| {
                        hdr.child(self.render_sort_header(
                            pane_id,
                            if is_recycle_bin {
                                "Date deleted"
                            } else {
                                "Date modified"
                            },
                            SortField::Modified,
                            sort_field,
                            sort_order,
                            px(132.0),
                            0.0,
                            1.5,
                            true,
                            cx,
                        ))
                        .child(self.render_sort_header(
                            pane_id,
                            if is_recycle_bin {
                                "Original location"
                            } else {
                                "Type"
                            },
                            SortField::Type,
                            sort_field,
                            sort_order,
                            if is_recycle_bin { px(180.0) } else { px(100.0) },
                            0.0,
                            1.8,
                            true,
                            cx,
                        ))
                        .child(self.render_sort_header(
                            pane_id,
                            "Size",
                            SortField::Size,
                            sort_field,
                            sort_order,
                            px(82.0),
                            0.0,
                            1.3,
                            false,
                            cx,
                        ))
                    }),
            )
            })
            // 4. Active View Body (Home / Details / Tree Details / Icons / Large Icons / Columns)
            .when_some(home_el, |this, home_el| {
                let width_cell = home_width_cell
                    .clone()
                    .unwrap_or_else(|| Rc::new(Cell::new(1024.0)));
                this.child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .w_full()
                        .overflow_hidden()
                        .bg(cx.theme().background)
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    let w: f32 = bounds.size.width.into();
                                    if w > 0.0 {
                                        width_cell.set(w);
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .child(home_el),
                )
            })
            .when(!is_home, |this| {
                this.child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .w_full()
                    .overflow_hidden()
                    .bg(cx.theme().table)
                    .child(
                        canvas(
                            move |bounds, _, _| {
                                body_bounds_for_canvas.set(bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            this.begin_marquee(pane_id, ev.position, ev.modifiers, cx);
                        }),
                    )
                    .on_drag_move::<DraggedItems>(cx.listener(
                        move |this, ev: &DragMoveEvent<DraggedItems>, _, cx| {
                            this.update_drag_edge_autoscroll(
                                pane_id,
                                ev.event.position,
                                ev.bounds.contains(&ev.event.position),
                                cx,
                            );
                        },
                    ))
                    .on_drag_move::<ExternalPaths>(cx.listener(
                        move |this, ev: &DragMoveEvent<ExternalPaths>, _, cx| {
                            this.update_drag_edge_autoscroll(
                                pane_id,
                                ev.event.position,
                                ev.bounds.contains(&ev.event.position),
                                cx,
                            );
                        },
                    ))
                    .when(!is_virtual, |body| {
                        body.drag_over::<DraggedItems>({
                            let dest = current_path.clone();
                            move |style, dragged, window, cx| {
                                let same_parent = dragged
                                    .paths
                                    .iter()
                                    .all(|p| p.parent() == Some(dest.as_path()));
                                if !same_parent
                                    && can_drop_into_dir(dragged, &dest, window.modifiers())
                                {
                                    pane_drop_target_style(style, cx)
                                } else {
                                    style
                                }
                            }
                        })
                        .drag_over::<ExternalPaths>({
                            let dest = current_path.clone();
                            move |style, external, window, cx| {
                                if can_drop_paths_into_dir(
                                    external.paths(),
                                    &dest,
                                    window.modifiers(),
                                ) {
                                    pane_drop_target_style(style, cx)
                                } else {
                                    style
                                }
                            }
                        })
                        .on_drop::<DraggedItems>({
                            let dest = current_path.clone();
                            cx.listener(move |this, dragged: &DraggedItems, window, cx| {
                                this.handle_item_drop(
                                    dragged.paths.clone(),
                                    dest.clone(),
                                    window,
                                    cx,
                                );
                            })
                        })
                        .on_drop::<ExternalPaths>({
                            let dest = current_path.clone();
                            cx.listener(move |this, external: &ExternalPaths, window, cx| {
                                this.handle_item_drop(
                                    external.paths().to_vec(),
                                    dest.clone(),
                                    window,
                                    cx,
                                );
                            })
                        })
                    })
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.open_background_context_menu(pane_id, ev.position, window, cx);
                        }),
                    )
                    .child(if listing.is_some_and(|l| l.loading) && filtered_entries.is_empty() {
                        div()
                            .p(px(12.0))
                            .text_size(px(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child("Loading folder…")
                            .into_any_element()
                    } else if let Some(err) = listing.and_then(|l| l.error.as_ref()) {
                        div()
                            .p(px(12.0))
                            .text_size(px(12.0))
                            .text_color(cx.theme().danger)
                            .child(err.clone())
                            .into_any_element()
                    } else if filtered_entries.is_empty() {
                        div()
                            .p(px(12.0))
                            .text_size(px(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child("This folder is empty.")
                            .into_any_element()
                    } else if view_mode == ViewMode::Pictures {
                        let pad_x: f32 = 12.0;
                        let width_cell = self.pane_widths.get(&pane_id).cloned();
                        let pane_w = width_cell
                            .as_ref()
                            .map(|c| c.get())
                            .unwrap_or(1024.0);
                        let inner_w = (pane_w - pad_x * 2.0).max(200.0);

                        let shell_for_measure = cx.entity().downgrade();
                        let measure_canvas = width_cell.map(|cell| {
                            canvas(
                                move |bounds, window, cx| {
                                    let measured: f32 = bounds.size.width.into();
                                    if measured > 0.0 && (measured - cell.get()).abs() > 1.0 {
                                        cell.set(measured);
                                        let shell = shell_for_measure.clone();
                                        window.defer(cx, move |_, cx| {
                                            let _ = shell.update(cx, |_, cx| cx.notify());
                                        });
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0()
                        });

                        // Group display_rows into PhotoSections so GroupBy works in Pictures mode too.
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
                        let shortcut_media_ref = &self.shortcut_media;
                        let layout = PhotoLayout::build(
                            sections,
                            inner_w,
                            PHOTO_TARGET_H,
                            |entry| {
                                !entry.is_dir()
                                    && (fe_win::is_picture_media(entry.extension())
                                        || shortcut_media_ref.contains_key(entry.path()))
                            },
                            |entry| aspects_ref.get(entry.path()).copied().unwrap_or(1.0),
                        );

                        let unit = px(PHOTO_UNIT);
                        let total_units = layout.total_units;
                        let selected_for_pics = selected_paths.clone();
                        let item_bounds_for_pics = item_bounds.clone();
                        let mut list = uniform_list(
                            ElementId::Name(format!("pictures-grid-{pane_key}").into()),
                            total_units,
                            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                                let mut out = Vec::with_capacity(range.len());
                                let mut drawn: Option<usize> = None;
                                for u in range {
                                    if u >= layout.total_units {
                                        break;
                                    }
                                    let li = layout.line_at(u);
                                    let line = &layout.lines[li];
                                    if drawn == Some(li) {
                                        out.push(div().w_full().h(unit).into_any_element());
                                        continue;
                                    }
                                    drawn = Some(li);
                                    let above = unit * (u - line.first) as f32;
                                    let line_h = unit * line.units as f32;

                                    let whole: AnyElement = match &line.kind {
                                        PhotoLineKind::Header {
                                            key,
                                            label,
                                            count,
                                            collapsed,
                                        } => {
                                            let key_owned = key.clone();
                                            h_flex()
                                                .w_full()
                                                .h(line_h)
                                                .px(px(pad_x))
                                                .pb(px(4.0))
                                                .items_end()
                                                .child(
                                                    h_flex()
                                                        .id(ElementId::Name(
                                                            format!("pic-grp-{pane_key}-{key}")
                                                                .into(),
                                                        ))
                                                        .h(px(ROW_HEIGHT))
                                                        .w_full()
                                                        .px(px(4.0))
                                                        .gap(px(6.0))
                                                        .rounded(px(4.0))
                                                        .items_center()
                                                        .hover(|style| {
                                                            style.bg(cx.theme().table_hover)
                                                        })
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.toggle_group_collapsed(
                                                                    pane_id, &key_owned, cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(
                                                            Icon::new(if *collapsed {
                                                                IconName::ChevronRight
                                                            } else {
                                                                IconName::ChevronDown
                                                            })
                                                            .size(px(14.0))
                                                            .text_color(
                                                                cx.theme().muted_foreground,
                                                            ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(12.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(cx.theme().foreground)
                                                                .child(label.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(11.0))
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .child(format!("({count})")),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .h(px(1.0))
                                                                .ml(px(4.0))
                                                                .bg(cx.theme().table_row_border),
                                                        ),
                                                )
                                                .into_any_element()
                                        }
                                        PhotoLineKind::Pics { items, height } => {
                                            let h = *height;
                                            let mut row_el = div()
                                                .relative()
                                                .w_full()
                                                .h(line_h)
                                                .px(px(pad_x));
                                            for (entry, x, w) in items {
                                                let entry_path = entry.path().to_path_buf();
                                                let is_video = this.is_video_entry(entry);
                                                let is_selected =
                                                    selected_for_pics.contains(entry.path());
                                                let long = ((w.max(h) / 64.0).ceil().max(1.0)
                                                    * 64.0)
                                                    .clamp(128.0, 384.0)
                                                    as u32;
                                                let (cache_key, img_kind) =
                                                    image_cache_key(entry, long, true);
                                                let (shell_icon, is_loading) =
                                                    match this.icon_cache.get(&cache_key) {
                                                        Some(cached) => (cached.clone(), false),
                                                        None => {
                                                            this.icon_pool.request(
                                                                cache_key.clone(),
                                                                entry_path.clone(),
                                                                long,
                                                                img_kind,
                                                            );
                                                            (None, true)
                                                        }
                                                    };

                                                let drag_icon = shell_icon.clone();
                                                let drag_name = entry
                                                    .display_name(show_extensions)
                                                    .to_string();
                                                let is_focused = this
                                            .workspace
                                            .pane(pane_id)
                                            .is_some_and(|p| {
                                                let t = p.active_tab();
                                                t.focus_walk()
                                                    && t.focused_path()
                                                        == Some(entry_path.as_path())
                                            });
                                        let is_renaming = this
                                                    .inline_rename
                                                    .as_ref()
                                                    .is_some_and(|r| {
                                                        r.pane_id == pane_id
                                                            && r.path == entry_path
                                                    });

                                                let visual: AnyElement =
                                                    if let Some(render_img) = shell_icon {
                                                        img(render_img)
                                                            .size_full()
                                                            .object_fit(ObjectFit::Cover)
                                                            .rounded(px(4.0))
                                                            .into_any_element()
                                                    } else {
                                                        let inner: AnyElement = if is_loading {
                                                            svg()
                                                                .path("icons/fe-spinner.svg")
                                                                .size(px(26.0))
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .with_animation(
                                                                    ElementId::Name(
                                                                        format!(
                                                                            "spin-pic-{pane_key}-{}",
                                                                            entry
                                                                                .path()
                                                                                .to_string_lossy()
                                                                        )
                                                                        .into(),
                                                                    ),
                                                                    Animation::new(
                                                                        Duration::from_millis(1000),
                                                                    )
                                                                    .repeat(),
                                                                    |el, delta| {
                                                                        let step = (delta * 12.0).floor() / 12.0;
                                                                        el.with_transformation(
                                                                            Transformation::rotate(
                                                                                radians(step * std::f32::consts::TAU),
                                                                            ),
                                                                        )
                                                                    },
                                                                )
                                                                .into_any_element()
                                                        } else {
                                                            Icon::new(IconName::File)
                                                                .size(px(32.0))
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .into_any_element()
                                                        };
                                                        div()
                                                            .size_full()
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .rounded(px(4.0))
                                                            .bg(cx.theme().secondary.opacity(0.35))
                                                            .child(inner)
                                                            .into_any_element()
                                                    };

                                                let tile = div()
                                                    .id(ElementId::Name(
                                                        format!(
                                                            "pic-{pane_key}-{}",
                                                            entry.path().to_string_lossy()
                                                        )
                                                        .into(),
                                                    ))
                                                    .absolute()
                                                    .left(px(pad_x + *x))
                                                    .top(px(PHOTO_GAP * 0.5))
                                                    .w(px(*w))
                                                    .h(px(h))
                                                    .overflow_hidden()
                                                    .rounded(px(4.0))
                                                    .when(this.cut_paths.contains(&entry_path), |d| {
                                                        d.opacity(0.5)
                                                    })
                                                    .when(!is_selected && is_focused, |d| {
                                                        let is_active_pane =
                                                            this.workspace.active_pane_id()
                                                                == pane_id;
                                                        d.border_2().border_color(selection_border(
                                                            is_active_pane,
                                                            cx.theme(),
                                                        ))
                                                    })
                                                    .cursor_pointer()
                                                    .child(
                                                        div()
                                                            .size_full()
                                                            .when(is_dimmed_entry(entry), |d| {
                                                                d.opacity(HIDDEN_ICON_OPACITY)
                                                            })
                                                            .child(visual),
                                                    )
                                                    .when(is_video, |d| {
                                                        d.child(
                                                            div()
                                                                .absolute()
                                                                .right(px(6.0))
                                                                .bottom(px(6.0))
                                                                .size(px(22.0))
                                                                .rounded_full()
                                                                .bg(gpui_kit::black().opacity(0.55))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .child(
                                                                    Icon::new(IconName::Play)
                                                                        .size(px(12.0))
                                                                        .text_color(
                                                                            gpui_kit::white(),
                                                                        ),
                                                                ),
                                                        )
                                                    })
                                                    .when(is_shortcut_entry(entry), |d| {
                                                        d.child(shortcut_overlay_badge(22.0, 6.0))
                                                    })
                                                    .when(is_selected, |d| {
                                                        let is_active_pane =
                                                            this.workspace.active_pane_id()
                                                                == pane_id;
                                                        let overlay_alpha =
                                                            if is_active_pane { 0.35 } else { 0.45 };
                                                        d.child(
                                                            div()
                                                                .absolute()
                                                                .inset_0()
                                                                .rounded(px(4.0))
                                                                .border_2()
                                                                .border_color(selection_border(
                                                                    is_active_pane,
                                                                    cx.theme(),
                                                                ))
                                                                .bg(selection_bg(
                                                                    is_active_pane,
                                                                    cx.theme(),
                                                                )
                                                                .opacity(overlay_alpha)),
                                                        )
                                                    })
                                                    .when_some(
                                                        this.render_inline_rename_input(
                                                            pane_id,
                                                            entry.path(),
                                                            true,
                                                            cx,
                                                        ),
                                                        |d, rename_el| {
                                                            d.child(
                                                                div()
                                                                    .absolute()
                                                                    .left(px(4.0))
                                                                    .right(px(4.0))
                                                                    .bottom(px(4.0))
                                                                    .p(px(2.0))
                                                                    .rounded(px(4.0))
                                                                    .bg(cx.theme().background)
                                                                    .shadow_md()
                                                                    .child(rename_el),
                                                            )
                                                        },
                                                    )
                                                    .child(record_item_bounds(
                                                        item_bounds_for_pics.clone(),
                                                        entry_path.clone(),
                                                    ))
                                                    .when(!is_renaming, |t| {
                                                        let payload = DraggedItems::from_selection(
                                                            &selected_for_pics,
                                                            &entry_path,
                                                            drag_name,
                                                            false,
                                                            pane_id,
                                                            drag_icon,
                                                        );
                                                        t.on_drag(payload, |d, offset, _, cx| {
                                                            cx.new(|_| {
                                                                DragPreview::from_dragged(d, offset)
                                                            })
                                                        })
                                                        .external_drag_payload::<DraggedItems>(
                                                            |d, _, _| d.to_external_payload(),
                                                        )
                                                    })
                                                    .on_mouse_down(
                                                        MouseButton::Right,
                                                        {
                                                            let ctx_path = entry_path.clone();
                                                            cx.listener(
                                                                move |this,
                                                                      ev: &MouseDownEvent,
                                                                      window,
                                                                      cx| {
                                                                    cx.stop_propagation();
                                                                    this.open_item_context_menu(
                                                                        pane_id,
                                                                        ctx_path.clone(),
                                                                        ev.position,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )
                                                        },
                                                    )
                                                    .on_click(cx.listener(
                                                        move |this,
                                                              event: &ClickEvent,
                                                              window,
                                                              cx| {
                                                            if event.click_count() >= 2 {
                                                                this.open_item(
                                                                    pane_id,
                                                                    entry_path.clone(),
                                                                    false,
                                                                    window,
                                                                    cx,
                                                                );
                                                            } else {
                                                                this.select_entry_with_modifiers(
                                                                    pane_id,
                                                                    entry_path.clone(),
                                                                    event.modifiers(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    ));
                                                row_el = row_el.child(tile);
                                            }
                                            row_el.into_any_element()
                                        }
                                        PhotoLineKind::Others { items } => {
                                            let icon_px = 48u32;
                                            let mut row_el = div()
                                                .relative()
                                                .w_full()
                                                .h(line_h)
                                                .px(px(pad_x));
                                            for (entry, x) in items {
                                                let entry_path = entry.path().to_path_buf();
                                                let is_dir = entry.is_dir();
                                                let is_selected =
                                                    selected_for_pics.contains(entry.path());
                                                let (cache_key, img_kind) =
                                                    image_cache_key(entry, icon_px, true);
                                                let (shell_icon, is_loading) =
                                                    match this.icon_cache.get(&cache_key) {
                                                        Some(cached) => (cached.clone(), false),
                                                        None => {
                                                            this.icon_pool.request(
                                                                cache_key.clone(),
                                                                entry_path.clone(),
                                                                icon_px,
                                                                img_kind,
                                                            );
                                                            (None, true)
                                                        }
                                                    };
                                                let drag_icon = shell_icon.clone();
                                                let drag_name = entry
                                                    .display_name(show_extensions)
                                                    .to_string();
                                                let is_focused = this
                                            .workspace
                                            .pane(pane_id)
                                            .is_some_and(|p| {
                                                let t = p.active_tab();
                                                t.focus_walk()
                                                    && t.focused_path()
                                                        == Some(entry_path.as_path())
                                            });
                                        let is_renaming = this
                                                    .inline_rename
                                                    .as_ref()
                                                    .is_some_and(|r| {
                                                        r.pane_id == pane_id
                                                            && r.path == entry_path
                                                    });
                                                let icon_el: AnyElement =
                                                    if let Some(render_img) = shell_icon {
                                                        img(render_img)
                                                            .size(px(icon_px as f32))
                                                            .object_fit(ObjectFit::Contain)
                                                            .flex_shrink_0()
                                                            .into_any_element()
                                                    } else if is_loading
                                                        && matches!(
                                                            img_kind,
                                                            ImageKind::Thumbnail
                                                                | ImageKind::FolderThumbnail
                                                        )
                                                    {
                                                        let spin_px = ((icon_px as f32) * 0.45)
                                                            .clamp(18.0, 32.0);
                                                        div()
                                                            .size(px(icon_px as f32))
                                                            .flex()
                                                            .flex_shrink_0()
                                                            .items_center()
                                                            .justify_center()
                                                            .child(
                                                                svg()
                                                                    .path("icons/fe-spinner.svg")
                                                                    .size(px(spin_px))
                                                                    .text_color(
                                                                        cx.theme().muted_foreground,
                                                                    )
                                                                    .with_animation(
                                                                        ElementId::Name(
                                                                            format!(
                                                                                "spin-pic-other-{pane_key}-{}",
                                                                                entry
                                                                                    .path()
                                                                                    .to_string_lossy()
                                                                            )
                                                                            .into(),
                                                                        ),
                                                                        Animation::new(
                                                                            Duration::from_millis(
                                                                                1000,
                                                                            ),
                                                                        )
                                                                        .repeat(),
                                                                        |el, delta| {
                                                                            let step = (delta * 12.0).floor() / 12.0;
                                                                            el.with_transformation(
                                                                                Transformation::rotate(
                                                                                    radians(step * std::f32::consts::TAU),
                                                                                ),
                                                                            )
                                                                        },
                                                                    ),
                                                            )
                                                            .into_any_element()
                                                    } else {
                                                        let fallback = match entry.kind() {
                                                            EntryKind::Directory => {
                                                                IconName::Folder
                                                            }
                                                            EntryKind::Symlink => {
                                                                IconName::ExternalLink
                                                            }
                                                            EntryKind::File => IconName::File,
                                                        };
                                                        Icon::new(fallback)
                                                            .size(px(icon_px as f32))
                                                            .text_color(if is_dir {
                                                                cx.theme().foreground
                                                            } else {
                                                                cx.theme().muted_foreground
                                                            })
                                                            .into_any_element()
                                                    };
                                                let tile = v_flex()
                                                    .id(ElementId::Name(
                                                        format!(
                                                            "pic-other-{pane_key}-{}",
                                                            entry.path().to_string_lossy()
                                                        )
                                                        .into(),
                                                    ))
                                                    .absolute()
                                                    .left(px(pad_x + *x))
                                                    .top(px(2.0))
                                                    .w(px(PHOTO_OTHER_W))
                                                    .p(px(6.0))
                                                    .gap(px(4.0))
                                                    .items_center()
                                                    .rounded(px(6.0))
                                                    .when(this.cut_paths.contains(&entry_path), |t| {
                                                        t.opacity(0.5)
                                                    })
                                                    .when(is_selected, |t| {
                                                        let is_active_pane =
                                                            this.workspace.active_pane_id()
                                                                == pane_id;
                                                        t.bg(selection_bg(
                                                            is_active_pane,
                                                            cx.theme(),
                                                        ))
                                                    })
                                                    .when(!is_selected, |t| {
                                                        let is_active_pane =
                                                            this.workspace.active_pane_id()
                                                                == pane_id;
                                                        t.when(is_focused, |t| {
                                                            t.border_1().border_color(
                                                                selection_border(
                                                                    is_active_pane,
                                                                    cx.theme(),
                                                                ),
                                                            )
                                                        })
                                                        .hover(|s| s.bg(cx.theme().table_hover))
                                                    })
                                                    .child(record_item_bounds(
                                                        item_bounds_for_pics.clone(),
                                                        entry_path.clone(),
                                                    ))
                                                    .when(!is_renaming, |t| {
                                                        let payload = DraggedItems::from_selection(
                                                            &selected_for_pics,
                                                            &entry_path,
                                                            drag_name,
                                                            is_dir,
                                                            pane_id,
                                                            drag_icon,
                                                        );
                                                        t.on_drag(payload, |d, offset, _, cx| {
                                                            cx.new(|_| {
                                                                DragPreview::from_dragged(d, offset)
                                                            })
                                                        })
                                                        .external_drag_payload::<DraggedItems>(
                                                            |d, _, _| d.to_external_payload(),
                                                        )
                                                    })
                                                    .when(is_dir, |t| {
                                                        let dest_spring = entry_path.clone();
                                                        let dest_spring_ext = entry_path.clone();
                                                        t.on_drag_move::<DraggedItems>(cx.listener(
                                                            move |this,
                                                                  ev: &DragMoveEvent<DraggedItems>,
                                                                  window,
                                                                  cx| {
                                                                let sources =
                                                                    ev.drag(cx).paths.clone();
                                                                this.handle_drag_move_over_folder(
                                                                    pane_id,
                                                                    dest_spring.clone(),
                                                                    &sources,
                                                                    ev.bounds
                                                                        .contains(&ev.event.position),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .on_drag_move::<ExternalPaths>(cx.listener(
                                                            move |this,
                                                                  ev: &DragMoveEvent<ExternalPaths>,
                                                                  window,
                                                                  cx| {
                                                                let sources =
                                                                    ev.drag(cx).paths().to_vec();
                                                                this.handle_drag_move_over_folder(
                                                                    pane_id,
                                                                    dest_spring_ext.clone(),
                                                                    &sources,
                                                                    ev.bounds
                                                                        .contains(&ev.event.position),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                    })
                                                    .when(
                                                        is_dir
                                                            || (!crate::archive_view::is_inside_archive_by_name(&entry_path)
                                                                && crate::archive_view::is_editable_by_name(&entry_path)),
                                                        |t| {
                                                        let dest_over = entry_path.clone();
                                                        let dest_ext_over = entry_path.clone();
                                                        let dest_drop = entry_path.clone();
                                                        let dest_ext = entry_path.clone();
                                                        t.drag_over::<DraggedItems>(
                                                            move |style, dragged, window, cx| {
                                                                if can_drop_into_dir(
                                                                    dragged,
                                                                    &dest_over,
                                                                    window.modifiers(),
                                                                ) {
                                                                    drop_target_style(style, cx)
                                                                } else {
                                                                    style
                                                                }
                                                            },
                                                        )
                                                        .drag_over::<ExternalPaths>(
                                                            move |style, external, window, cx| {
                                                                if can_drop_paths_into_dir(
                                                                    external.paths(),
                                                                    &dest_ext_over,
                                                                    window.modifiers(),
                                                                ) {
                                                                    drop_target_style(style, cx)
                                                                } else {
                                                                    style
                                                                }
                                                            },
                                                        )
                                                        .on_drop::<DraggedItems>(cx.listener(
                                                            move |this,
                                                                  dragged: &DraggedItems,
                                                                  window,
                                                                  cx| {
                                                                cx.stop_propagation();
                                                                this.handle_item_drop(
                                                                    dragged.paths.clone(),
                                                                    dest_drop.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .on_drop::<ExternalPaths>(cx.listener(
                                                            move |this,
                                                                  external: &ExternalPaths,
                                                                  window,
                                                                  cx| {
                                                                cx.stop_propagation();
                                                                this.handle_item_drop(
                                                                    external.paths().to_vec(),
                                                                    dest_ext.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                    })
                                                    .on_mouse_down(
                                                        MouseButton::Right,
                                                        {
                                                            let ctx_path = entry_path.clone();
                                                            cx.listener(
                                                                move |this,
                                                                      ev: &MouseDownEvent,
                                                                      window,
                                                                      cx| {
                                                                    cx.stop_propagation();
                                                                    this.open_item_context_menu(
                                                                        pane_id,
                                                                        ctx_path.clone(),
                                                                        ev.position,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )
                                                        },
                                                    )
                                                    .when(is_dir, |el| {
                                                        let mid_path = entry_path.clone();
                                                        el.on_mouse_down(
                                                            MouseButton::Middle,
                                                            cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.open_new_tab_in_background(
                                                                    pane_id,
                                                                    mid_path.clone(),
                                                                    cx,
                                                                );
                                                            }),
                                                        )
                                                    })
                                                    .on_click(cx.listener(
                                                        move |this,
                                                              event: &ClickEvent,
                                                              window,
                                                              cx| {
                                                            if event.click_count() >= 2 {
                                                                this.open_item(
                                                                    pane_id,
                                                                    entry_path.clone(),
                                                                    is_dir,
                                                                    window,
                                                                    cx,
                                                                );
                                                            } else {
                                                                this.select_entry_with_modifiers(
                                                                    pane_id,
                                                                    entry_path.clone(),
                                                                    event.modifiers(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    ))
                                                    .child(
                                                        div()
                                                            .relative()
                                                            .flex_shrink_0()
                                                            .child(
                                                                div()
                                                                    .when(
                                                                        is_dimmed_entry(entry),
                                                                        |d| {
                                                                            d.opacity(
                                                                                HIDDEN_ICON_OPACITY,
                                                                            )
                                                                        },
                                                                    )
                                                                    .child(icon_el),
                                                            )
                                                            .when(is_shortcut_entry(entry), |d| {
                                                                let badge = (icon_px as f32 * 0.30)
                                                                    .clamp(16.0, 22.0);
                                                                d.child(shortcut_overlay_badge(
                                                                    badge, 2.0,
                                                                ))
                                                            }),
                                                    )
                                                    .child(
                                                        if let Some(rename_el) = this
                                                            .render_inline_rename_input(
                                                                pane_id,
                                                                entry.path(),
                                                                true,
                                                                cx,
                                                            )
                                                        {
                                                            div()
                                                                .w_full()
                                                                .min_h(px(30.0))
                                                                .flex()
                                                                .items_start()
                                                                .child(rename_el)
                                                        } else {
                                                            div()
                                                                .w_full()
                                                                .h(px(30.0))
                                                                .text_size(px(12.0))
                                                                .line_height(px(15.0))
                                                                .text_center()
                                                                .overflow_hidden()
                                                                .text_ellipsis()
                                                                .line_clamp(2)
                                                                .text_color(if is_dimmed_entry(entry) {
                                                                    cx.theme().muted_foreground
                                                                } else {
                                                                    cx.theme().foreground
                                                                })
                                                                .child(wrap_grid_label(
                                                                    &entry.display_name(
                                                                        show_extensions,
                                                                    ),
                                                                    PHOTO_OTHER_W - 12.0,
                                                                ))
                                                        },
                                                    );
                                                row_el = row_el.child(tile);
                                            }
                                            row_el.into_any_element()
                                        }
                                    };

                                    out.push(
                                        div()
                                            .w_full()
                                            .h(unit)
                                            .child(
                                                div()
                                                    .relative()
                                                    .top(-above)
                                                    .w_full()
                                                    .child(whole),
                                            )
                                            .into_any_element(),
                                    );
                                }
                                out
                            }),
                        )
                        .size_full();
                        if let Some(handle) = grid_scroll_handle.as_ref() {
                            list = list.track_scroll(handle);
                        }

                        div()
                            .relative()
                            .size_full()
                            .children(measure_canvas)
                            .child(list)
                            .when_some(grid_scroll_handle, |container, handle| {
                                container.child(
                                    Scrollbar::vertical(&handle).id(ElementId::Name(
                                        format!("pictures-vscrollbar-{pane_key}").into(),
                                    )),
                                )
                            })
                            .into_any_element()
                    } else if matches!(
                        view_mode,
                        ViewMode::LargeIcons | ViewMode::Icons | ViewMode::SmallIcons
                    ) {
                        let is_small_icons = view_mode == ViewMode::SmallIcons;
                        let grid_metrics = tab_view_settings.icon_grid_metrics(view_mode);
                        let min_tile_w: f32 = grid_metrics.tile_w;
                        let icon_px = grid_metrics.icon_px;
                        let thumb_req_px = grid_metrics.thumb_request_px;
                        let min_gap: f32 = grid_metrics.min_gap;
                        let pad_x: f32 = 12.0;

                        let width_cell = self.pane_widths.get(&pane_id).cloned();
                        let pane_w = width_cell
                            .as_ref()
                            .map(|c| c.get())
                            .unwrap_or(1024.0);
                        let inner_w = (pane_w - pad_x * 2.0).max(min_tile_w);
                        let cols =
                            (((inner_w + min_gap) / (min_tile_w + min_gap)).floor() as usize)
                                .max(1);
                        let col_gap = px(min_gap);
                        let tile_w_f32 =
                            ((inner_w - ((cols - 1) as f32) * min_gap) / (cols as f32))
                                .floor()
                                .max(min_tile_w);
                        let tile_w = px(tile_w_f32);

                        let shell_for_measure = cx.entity().downgrade();
                        let measure_canvas = width_cell.map(|cell| {
                            canvas(
                                move |bounds, window, cx| {
                                    let measured: f32 = bounds.size.width.into();
                                    if measured > 0.0 && (measured - cell.get()).abs() > 1.0 {
                                        cell.set(measured);
                                        let shell = shell_for_measure.clone();
                                        window.defer(cx, move |_, cx| {
                                            let _ = shell.update(cx, |_, cx| cx.notify());
                                        });
                                    }
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0()
                        });

                        // Chunk each group's entries into virtualized rows of `cols` tiles,
                        // sliced into 4px units so group headers take 36px instead of a full
                        // tile row's height while staying O(visible rows) on 10k+ folders.
                        enum GridRow {
                            GroupHeader {
                                key: String,
                                label: String,
                                count: usize,
                                collapsed: bool,
                            },
                            Tiles(Vec<FileEntry>),
                        }
                        struct GridLine {
                            kind: GridRow,
                            first: usize,
                            units: usize,
                        }

                        const GRID_UNIT: f32 = 4.0;
                        let header_units: usize = 9; // 36px
                        let tile_row_units: usize = grid_metrics.tile_row_units;

                        let mut grid_lines: Vec<GridLine> = Vec::new();
                        let mut total_units: usize = 0;
                        let mut push_line = |kind: GridRow, units: usize| {
                            grid_lines.push(GridLine {
                                kind,
                                first: total_units,
                                units,
                            });
                            total_units += units;
                        };

                        let mut current_chunk: Vec<FileEntry> = Vec::with_capacity(cols);
                        for row in display_rows {
                            match row {
                                DisplayRow::GroupHeader {
                                    key,
                                    label,
                                    count,
                                    collapsed,
                                } => {
                                    if !current_chunk.is_empty() {
                                        push_line(
                                            GridRow::Tiles(std::mem::take(&mut current_chunk)),
                                            tile_row_units,
                                        );
                                    }
                                    push_line(
                                        GridRow::GroupHeader {
                                            key,
                                            label,
                                            count,
                                            collapsed,
                                        },
                                        header_units,
                                    );
                                }
                                DisplayRow::Entry { entry, .. } => {
                                    current_chunk.push(entry);
                                    if current_chunk.len() == cols {
                                        push_line(
                                            GridRow::Tiles(std::mem::take(&mut current_chunk)),
                                            tile_row_units,
                                        );
                                    }
                                }
                            }
                        }
                        if !current_chunk.is_empty() {
                            push_line(GridRow::Tiles(current_chunk), tile_row_units);
                        }

                        let unit = px(GRID_UNIT);
                        let selected_for_grid = selected_paths.clone();
                        let item_bounds_for_grid = item_bounds.clone();
                        let mut list = uniform_list(
                            ElementId::Name(format!("icon-grid-{pane_key}").into()),
                            total_units,
                            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                                let mut out = Vec::with_capacity(range.len());
                                let mut drawn: Option<usize> = None;
                                for u in range {
                                    if u >= total_units {
                                        break;
                                    }
                                    let li = grid_lines
                                        .partition_point(|l| l.first + l.units <= u)
                                        .min(grid_lines.len().saturating_sub(1));
                                    let line = &grid_lines[li];
                                    if drawn == Some(li) {
                                        out.push(div().w_full().h(unit).into_any_element());
                                        continue;
                                    }
                                    drawn = Some(li);
                                    let above = unit * (u - line.first) as f32;
                                    let line_h = unit * line.units as f32;

                                    let whole: AnyElement = match &line.kind {
                                        GridRow::GroupHeader {
                                            key,
                                            label,
                                            count,
                                            collapsed,
                                        } => {
                                            let key_owned = key.clone();
                                            h_flex()
                                                .w_full()
                                                .h(line_h)
                                                .px(px(pad_x))
                                                .pb(px(4.0))
                                                .items_end()
                                                .child(
                                                    h_flex()
                                                        .id(ElementId::Name(
                                                            format!("ig-grp-{pane_key}-{key}")
                                                                .into(),
                                                        ))
                                                        .h(px(ROW_HEIGHT))
                                                        .w_full()
                                                        .px(px(4.0))
                                                        .gap(px(6.0))
                                                        .rounded(px(4.0))
                                                        .items_center()
                                                        .hover(|style| {
                                                            style.bg(cx.theme().table_hover)
                                                        })
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.toggle_group_collapsed(
                                                                    pane_id, &key_owned, cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(
                                                            Icon::new(if *collapsed {
                                                                IconName::ChevronRight
                                                            } else {
                                                                IconName::ChevronDown
                                                            })
                                                            .size(px(14.0))
                                                            .text_color(
                                                                cx.theme().muted_foreground,
                                                            ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(12.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(cx.theme().foreground)
                                                                .child(label.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(11.0))
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .child(format!("({count})")),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .h(px(1.0))
                                                                .ml(px(4.0))
                                                                .bg(cx.theme().table_row_border),
                                                        ),
                                                )
                                                .into_any_element()
                                        }
                                        GridRow::Tiles(entries) => h_flex()
                                            .w_full()
                                            .h(line_h)
                                            .px(px(pad_x))
                                            .py(px(if is_small_icons {
                                                1.0
                                            } else {
                                                (min_gap * 0.5).min(4.0)
                                            }))
                                            .gap(col_gap)
                                            .when(is_small_icons, |r| r.items_center())
                                            .when(!is_small_icons, |r| r.items_start())
                                            .children(entries.iter().map(|entry| {
                                                let entry_path = entry.path().to_path_buf();
                                                let is_dir = entry.is_dir();
                                                let is_selected =
                                                    selected_for_grid.contains(entry.path());
                                                let (cache_key, img_kind) = image_cache_key(
                                                    entry,
                                                    thumb_req_px,
                                                    !is_small_icons,
                                                );
                                                let (shell_icon, is_loading) =
                                                    match this.icon_cache.get(&cache_key) {
                                                        Some(cached) => (cached.clone(), false),
                                                        None => {
                                                            this.icon_pool.request(
                                                                cache_key.clone(),
                                                                entry_path.clone(),
                                                                thumb_req_px,
                                                                img_kind,
                                                            );
                                                            (None, true)
                                                        }
                                                    };
                                                let drag_icon = shell_icon.clone();
                                                let drag_name = entry
                                                    .display_name(show_extensions)
                                                    .to_string();
                                                let is_focused = this
                                            .workspace
                                            .pane(pane_id)
                                            .is_some_and(|p| {
                                                let t = p.active_tab();
                                                t.focus_walk()
                                                    && t.focused_path()
                                                        == Some(entry_path.as_path())
                                            });
                                        let is_renaming = this
                                                    .inline_rename
                                                    .as_ref()
                                                    .is_some_and(|r| {
                                                        r.pane_id == pane_id
                                                            && r.path == entry_path
                                                    });
                                                let is_video =
                                                    !is_dir && this.is_video_entry(entry);
                                                let has_thumb =
                                                    img_kind == ImageKind::Thumbnail && shell_icon.is_some();
                                                let box_px = icon_px as f32;
                                                let icon_el: AnyElement =
                                                    if let Some(render_img) = shell_icon {
                                                        let img_size = render_img.size(0);
                                                        let iw = (img_size.width.0 as f32).max(1.0);
                                                        let ih = (img_size.height.0 as f32).max(1.0);
                                                        let (fw, fh) = if iw >= ih {
                                                            (box_px, box_px * (ih / iw))
                                                        } else {
                                                            (box_px * (iw / ih), box_px)
                                                        };
                                                        let base_img = img(render_img)
                                                            .w(px(fw))
                                                            .h(px(fh))
                                                            .object_fit(ObjectFit::Contain)
                                                            .flex_shrink_0()
                                                            .when(has_thumb && !is_dir, |i| i.rounded(px(4.0)));
                                                        if is_video && has_thumb {
                                                            let mark = (box_px * 0.28).max(18.0);
                                                            div()
                                                                .relative()
                                                                .size(px(box_px))
                                                                .flex()
                                                                .flex_shrink_0()
                                                                .items_center()
                                                                .justify_center()
                                                                .overflow_hidden()
                                                                .child(base_img)
                                                                .child(
                                                                    div()
                                                                        .absolute()
                                                                        .inset_0()
                                                                        .flex()
                                                                        .items_center()
                                                                        .justify_center()
                                                                        .child(
                                                                            div()
                                                                                .size(px(mark))
                                                                                .rounded_full()
                                                                                .bg(gpui_kit::black()
                                                                                    .opacity(0.55))
                                                                                .flex()
                                                                                .items_center()
                                                                                .justify_center()
                                                                                .child(
                                                                                    Icon::new(
                                                                                        IconName::Play,
                                                                                    )
                                                                                    .size(px(
                                                                                        mark * 0.55,
                                                                                    ))
                                                                                    .text_color(
                                                                                        gpui_kit::white(
                                                                                        ),
                                                                                    ),
                                                                                ),
                                                                        ),
                                                                )
                                                                .into_any_element()
                                                        } else {
                                                            div()
                                                                .size(px(box_px))
                                                                .flex()
                                                                .flex_shrink_0()
                                                                .items_center()
                                                                .justify_center()
                                                                .overflow_hidden()
                                                                .child(base_img)
                                                                .into_any_element()
                                                        }
                                                    } else if is_loading
                                                        && matches!(
                                                            img_kind,
                                                            ImageKind::Thumbnail
                                                                | ImageKind::FolderThumbnail
                                                        )
                                                    {
                                                        let spin_px =
                                                            (box_px * 0.42).clamp(18.0, 32.0);
                                                        div()
                                                            .size(px(box_px))
                                                            .flex()
                                                            .flex_shrink_0()
                                                            .items_center()
                                                            .justify_center()
                                                            .child(
                                                                svg()
                                                                    .path("icons/fe-spinner.svg")
                                                                    .size(px(spin_px))
                                                                    .text_color(
                                                                        cx.theme().muted_foreground,
                                                                    )
                                                                    .with_animation(
                                                                        ElementId::Name(
                                                                            format!(
                                                                                "spin-tile-{pane_key}-{}",
                                                                                entry
                                                                                    .path()
                                                                                    .to_string_lossy()
                                                                            )
                                                                            .into(),
                                                                        ),
                                                                        Animation::new(
                                                                            Duration::from_millis(
                                                                                1000,
                                                                            ),
                                                                        )
                                                                        .repeat(),
                                                                        |el, delta| {
                                                                            let step = (delta * 12.0).floor() / 12.0;
                                                                            el.with_transformation(
                                                                                Transformation::rotate(
                                                                                    radians(step * std::f32::consts::TAU),
                                                                                ),
                                                                            )
                                                                        },
                                                                    ),
                                                            )
                                                            .into_any_element()
                                                    } else {
                                                        let fallback = match entry.kind() {
                                                            EntryKind::Directory => {
                                                                IconName::Folder
                                                            }
                                                            EntryKind::Symlink => {
                                                                IconName::ExternalLink
                                                            }
                                                            EntryKind::File => IconName::File,
                                                        };
                                                        Icon::new(fallback)
                                                            .size(px(if is_small_icons {
                                                                ROW_ICON_SIZE
                                                            } else {
                                                                box_px
                                                            }))
                                                            .text_color(if is_dir {
                                                                cx.theme().foreground
                                                            } else {
                                                                cx.theme().muted_foreground
                                                            })
                                                            .into_any_element()
                                                    };

                                                let tile_container = if is_small_icons {
                                                    h_flex()
                                                        .h(px(ROW_HEIGHT))
                                                        .px(px(8.0))
                                                        .gap(px(6.0))
                                                        .items_center()
                                                        .rounded(px(4.0))
                                                } else {
                                                    v_flex()
                                                        .p(px(6.0))
                                                        .gap(px(4.0))
                                                        .items_center()
                                                        .rounded(px(6.0))
                                                };

                                                tile_container
                                                    .id(ElementId::Name(
                                                        format!(
                                                            "tile-{pane_key}-{}",
                                                            entry.path().to_string_lossy()
                                                        )
                                                        .into(),
                                                    ))
                                                    .relative()
                                                    .w(tile_w)
                                                    .child(record_item_bounds(
                                                        item_bounds_for_grid.clone(),
                                                        entry_path.clone(),
                                                    ))
                                                    .flex_shrink_0()
                                                    .when(this.cut_paths.contains(&entry_path), |tile| {
                                                        tile.opacity(0.5)
                                                    })
                                                    .when(is_selected, |tile| {
                                                        let is_active_pane =
                                                            this.workspace.active_pane_id()
                                                                == pane_id;
                                                        tile.bg(selection_bg(
                                                            is_active_pane,
                                                            cx.theme(),
                                                        ))
                                                    })
                                                    .when(!is_selected, |tile| {
                                                        let is_active_pane =
                                                            this.workspace.active_pane_id()
                                                                == pane_id;
                                                        tile.when(is_focused, |tile| {
                                                            tile.border_1().border_color(
                                                                selection_border(
                                                                    is_active_pane,
                                                                    cx.theme(),
                                                                ),
                                                            )
                                                        })
                                                        .hover(|style| {
                                                            style.bg(cx.theme().table_hover)
                                                        })
                                                    })
                                                    .when(!is_renaming, |tile| {
                                                        let payload = DraggedItems::from_selection(
                                                            &selected_for_grid,
                                                            &entry_path,
                                                            drag_name,
                                                            is_dir,
                                                            pane_id,
                                                            drag_icon,
                                                        );
                                                        tile.on_drag(payload, |d, offset, _, cx| {
                                                            cx.new(|_| {
                                                                DragPreview::from_dragged(d, offset)
                                                            })
                                                        })
                                                        .external_drag_payload::<DraggedItems>(
                                                            |d, _, _| d.to_external_payload(),
                                                        )
                                                    })
                                                    .when(is_dir, |tile| {
                                                        let dest_spring = entry_path.clone();
                                                        let dest_spring_ext = entry_path.clone();
                                                        tile.on_drag_move::<DraggedItems>(cx.listener(
                                                            move |this,
                                                                  ev: &DragMoveEvent<DraggedItems>,
                                                                  window,
                                                                  cx| {
                                                                let sources =
                                                                    ev.drag(cx).paths.clone();
                                                                this.handle_drag_move_over_folder(
                                                                    pane_id,
                                                                    dest_spring.clone(),
                                                                    &sources,
                                                                    ev.bounds
                                                                        .contains(&ev.event.position),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .on_drag_move::<ExternalPaths>(cx.listener(
                                                            move |this,
                                                                  ev: &DragMoveEvent<ExternalPaths>,
                                                                  window,
                                                                  cx| {
                                                                let sources =
                                                                    ev.drag(cx).paths().to_vec();
                                                                this.handle_drag_move_over_folder(
                                                                    pane_id,
                                                                    dest_spring_ext.clone(),
                                                                    &sources,
                                                                    ev.bounds
                                                                        .contains(&ev.event.position),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                    })
                                                    .when(
                                                        is_dir
                                                            || (!crate::archive_view::is_inside_archive_by_name(&entry_path)
                                                                && crate::archive_view::is_editable_by_name(&entry_path)),
                                                        |tile| {
                                                        let dest_over = entry_path.clone();
                                                        let dest_ext_over = entry_path.clone();
                                                        let dest_drop = entry_path.clone();
                                                        let dest_ext = entry_path.clone();
                                                        tile.drag_over::<DraggedItems>(
                                                            move |style, dragged, window, cx| {
                                                                if can_drop_into_dir(
                                                                    dragged,
                                                                    &dest_over,
                                                                    window.modifiers(),
                                                                ) {
                                                                    drop_target_style(style, cx)
                                                                } else {
                                                                    style
                                                                }
                                                            },
                                                        )
                                                        .drag_over::<ExternalPaths>(
                                                            move |style, external, window, cx| {
                                                                if can_drop_paths_into_dir(
                                                                    external.paths(),
                                                                    &dest_ext_over,
                                                                    window.modifiers(),
                                                                ) {
                                                                    drop_target_style(style, cx)
                                                                } else {
                                                                    style
                                                                }
                                                            },
                                                        )
                                                        .on_drop::<DraggedItems>(cx.listener(
                                                            move |this,
                                                                  dragged: &DraggedItems,
                                                                  window,
                                                                  cx| {
                                                                cx.stop_propagation();
                                                                this.handle_item_drop(
                                                                    dragged.paths.clone(),
                                                                    dest_drop.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                        .on_drop::<ExternalPaths>(cx.listener(
                                                            move |this,
                                                                  external: &ExternalPaths,
                                                                  window,
                                                                  cx| {
                                                                cx.stop_propagation();
                                                                this.handle_item_drop(
                                                                    external.paths().to_vec(),
                                                                    dest_ext.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                    })
                                                    .on_mouse_down(
                                                        MouseButton::Right,
                                                        {
                                                            let ctx_path = entry_path.clone();
                                                            cx.listener(
                                                                move |this,
                                                                      ev: &MouseDownEvent,
                                                                      window,
                                                                      cx| {
                                                                    cx.stop_propagation();
                                                                    this.open_item_context_menu(
                                                                        pane_id,
                                                                        ctx_path.clone(),
                                                                        ev.position,
                                                                        window,
                                                                        cx,
                                                                    );
                                                                },
                                                            )
                                                        },
                                                    )
                                                    .when(is_dir, |el| {
                                                        let mid_path = entry_path.clone();
                                                        el.on_mouse_down(
                                                            MouseButton::Middle,
                                                            cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.open_new_tab_in_background(
                                                                    pane_id,
                                                                    mid_path.clone(),
                                                                    cx,
                                                                );
                                                            }),
                                                        )
                                                    })
                                                    .on_click(cx.listener(
                                                        move |this,
                                                              event: &ClickEvent,
                                                              window,
                                                              cx| {
                                                            if event.click_count() >= 2 {
                                                                this.open_item(
                                                                    pane_id,
                                                                    entry_path.clone(),
                                                                    is_dir,
                                                                    window,
                                                                    cx,
                                                                );
                                                            } else {
                                                                this.select_entry_with_modifiers(
                                                                    pane_id,
                                                                    entry_path.clone(),
                                                                    event.modifiers(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        },
                                                    ))
                                                    .child(
                                                        div()
                                                            .relative()
                                                            .flex_shrink_0()
                                                            .child(
                                                                div()
                                                                    .when(
                                                                        is_dimmed_entry(entry),
                                                                        |d| {
                                                                            d.opacity(
                                                                                HIDDEN_ICON_OPACITY,
                                                                            )
                                                                        },
                                                                    )
                                                                    .child(icon_el),
                                                            )
                                                            .when(
                                                                !is_small_icons
                                                                    && is_shortcut_entry(entry),
                                                                |d| {
                                                                    let badge = (box_px * 0.30)
                                                                        .clamp(16.0, 22.0);
                                                                    d.child(shortcut_overlay_badge(
                                                                        badge, 2.0,
                                                                    ))
                                                                },
                                                            ),
                                                    )
                                                    .child(if is_small_icons {
                                                        if let Some(rename_el) = this
                                                            .render_inline_rename_input(
                                                                pane_id,
                                                                entry.path(),
                                                                false,
                                                                cx,
                                                            )
                                                        {
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .child(rename_el)
                                                        } else {
                                                            h_flex()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .items_center()
                                                                .gap(px(6.0))
                                                                .child(
                                                                    div()
                                                                        .min_w_0()
                                                                        .truncate()
                                                                        .text_size(px(ROW_FONT_SIZE))
                                                                        .text_color(if is_dimmed_entry(entry) {
                                                                            cx.theme().muted_foreground
                                                                        } else {
                                                                            cx.theme().foreground
                                                                        })
                                                                        .child(
                                                                            entry
                                                                                .display_name(
                                                                                    show_extensions,
                                                                                )
                                                                                .to_string(),
                                                                        ),
                                                                )
                                                                .when(
                                                                    is_shortcut_entry(entry),
                                                                    |row| {
                                                                        row.child(
                                                                            shortcut_inline_badge(
                                                                                cx.theme().muted,
                                                                                cx.theme()
                                                                                    .muted_foreground,
                                                                            ),
                                                                        )
                                                                    },
                                                                )
                                                        }
                                                    } else if let Some(rename_el) = this
                                                        .render_inline_rename_input(
                                                            pane_id,
                                                            entry.path(),
                                                            true,
                                                            cx,
                                                        )
                                                    {
                                                        div()
                                                            .w_full()
                                                            .min_h(px(30.0))
                                                            .flex()
                                                            .items_start()
                                                            .child(rename_el)
                                                    } else {
                                                        div()
                                                            .w_full()
                                                            .h(px(30.0))
                                                            .text_size(px(12.0))
                                                            .line_height(px(15.0))
                                                            .text_center()
                                                            .overflow_hidden()
                                                            .text_ellipsis()
                                                            .line_clamp(2)
                                                            .text_color(if is_dimmed_entry(entry) {
                                                                cx.theme().muted_foreground
                                                            } else {
                                                                cx.theme().foreground
                                                            })
                                                            .child(wrap_grid_label(
                                                                &entry.display_name(
                                                                    show_extensions,
                                                                ),
                                                                tile_w_f32 - 12.0,
                                                            ))
                                                    })
                                            }))
                                            .into_any_element(),
                                    };

                                    out.push(
                                        div()
                                            .w_full()
                                            .h(unit)
                                            .child(
                                                div()
                                                    .relative()
                                                    .top(-above)
                                                    .w_full()
                                                    .child(whole),
                                            )
                                            .into_any_element(),
                                    );
                                }
                                out
                            }),
                        )
                        .size_full();
                        if let Some(handle) = grid_scroll_handle.as_ref() {
                            list = list.track_scroll(handle);
                        }

                        div()
                            .relative()
                            .size_full()
                            .children(measure_canvas)
                            .child(list)
                            .when_some(grid_scroll_handle, |container, handle| {
                                container.child(
                                    Scrollbar::vertical(&handle).id(ElementId::Name(
                                        format!("icons-vscrollbar-{pane_key}").into(),
                                    )),
                                )
                            })
                            .into_any_element()
                    } else if view_mode == ViewMode::Columns {
                        // Columns start at the current folder (no ancestor columns);
                        // clicking a subfolder opens it as the next column on the right.
                        // Selecting a file highlights it without opening a preview column.
                        let mut columns: Vec<(usize, std::path::PathBuf, Vec<DisplayRow>, bool)> = Vec::new();
                        columns.push((0, current_path.clone(), display_rows, false));
                        for (idx, sub_dir) in column_chain.iter().enumerate() {
                            let is_loading = self.subdir_loading.contains(sub_dir);
                            let sub_entries = self
                                .subdir_cache
                                .get(sub_dir)
                                .cloned()
                                .unwrap_or_default();
                            let sub_rows = build_display_rows(
                                &sub_entries,
                                group_by,
                                group_order,
                                now_ms,
                                &collapsed_groups,
                            );
                            columns.push((idx + 1, sub_dir.clone(), sub_rows, is_loading));
                        }

                        let mut miller_strip = h_flex()
                            .id(ElementId::Name(format!("miller-scroll-{pane_key}").into()))
                            .size_full()
                            .items_stretch()
                            .overflow_x_scroll();
                        miller_strip.style().restrict_scroll_to_axis = Some(true);
                        if let Some(handle) = miller_scroll_handle.as_ref() {
                            miller_strip = miller_strip.track_scroll(handle);
                        }

                        for (col_ix, col_dir, col_rows, col_loading) in columns {
                            let active_sub = column_chain.get(col_ix).cloned();
                            let col_handle = self
                                .col_scroll_handles
                                .entry((pane_id, col_ix))
                                .or_insert_with(UniformListScrollHandle::new)
                                .clone();
                            let col_count = col_rows.len();
                            let selected_for_col = selected_paths.clone();
                            let item_bounds_for_col = item_bounds.clone();

                            let show_col_vscroll = !col_loading && !col_rows.is_empty();
                            let col_drop_over = col_dir.clone();
                            let col_ext_over = col_dir.clone();
                            let col_drop = col_dir.clone();
                            let col_ext_drop = col_dir.clone();

                            let col_el = div()
                                .id(ElementId::Name(
                                    format!("col-{pane_key}-{col_ix}").into(),
                                ))
                                .size_full()
                                .border_r_1()
                                .border_color(cx.theme().border)
                                .py(px(4.0))
                                .drag_over::<DraggedItems>(move |style, dragged, window, cx| {
                                    if can_drop_into_dir(dragged, &col_drop_over, window.modifiers()) {
                                        drop_target_style(style, cx)
                                    } else {
                                        style
                                    }
                                })
                                .drag_over::<ExternalPaths>(move |style, external, window, cx| {
                                    if can_drop_paths_into_dir(
                                        external.paths(),
                                        &col_ext_over,
                                        window.modifiers(),
                                    ) {
                                        drop_target_style(style, cx)
                                    } else {
                                        style
                                    }
                                })
                                .on_drop::<DraggedItems>(cx.listener(
                                    move |this, dragged: &DraggedItems, window, cx| {
                                        cx.stop_propagation();
                                        this.handle_item_drop(
                                            dragged.paths.clone(),
                                            col_drop.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                                .on_drop::<ExternalPaths>(cx.listener(
                                    move |this, external: &ExternalPaths, window, cx| {
                                        cx.stop_propagation();
                                        this.handle_item_drop(
                                            external.paths().to_vec(),
                                            col_ext_drop.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                                .on_mouse_down(
                                    MouseButton::Right,
                                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.workspace.set_active_pane(pane_id);
                                        let before = this.snapshot_selection(pane_id);
                                        if let Some(pane) = this.workspace.pane_mut(pane_id) {
                                            let tab = pane.active_tab_mut();
                                            tab.set_active_column(col_ix);
                                            tab.clear_selection();
                                        }
                                        this.record_selection_undo(pane_id, before);
                                        this.schedule_preview_upgrade(cx);
                                        this.open_background_context_menu(
                                            pane_id,
                                            ev.position,
                                            window,
                                            cx,
                                        );
                                    }),
                                )
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        // Do not stop propagation: allow pane_body's begin_marquee
                                        // to start a rubber-band selection on empty space, and do
                                        // not collapse open columns when clicking empty space.
                                        this.workspace.set_active_pane(pane_id);
                                        if let Some(pane) = this.workspace.pane_mut(pane_id) {
                                            pane.active_tab_mut().set_active_column(col_ix);
                                        }
                                        window.focus(&this.focus_handle, cx);
                                    }),
                                )
                                .child(if col_loading && col_rows.is_empty() {
                                    div()
                                        .p(px(12.0))
                                        .text_size(px(12.0))
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Loading…")
                                        .into_any_element()
                                } else if col_rows.is_empty() {
                                    div()
                                        .p(px(12.0))
                                        .text_size(px(12.0))
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Empty folder")
                                        .into_any_element()
                                } else {
                                    uniform_list(
                                        ElementId::Name(
                                            format!("col-list-{pane_key}-{col_ix}").into(),
                                        ),
                                        col_count,
                                        cx.processor(
                                            move |this,
                                                  range: std::ops::Range<usize>,
                                                  _window,
                                                  cx| {
                                                range
                                                    .map(|ix| match &col_rows[ix] {
                                                        DisplayRow::GroupHeader {
                                                            key,
                                                            label,
                                                            count,
                                                            collapsed,
                                                        } => {
                                                            let key_owned = key.clone();
                                                            h_flex()
                                                                .id(ElementId::Name(
                                                                    format!(
                                                                        "col-grp-{pane_key}-{col_ix}-{key}"
                                                                    )
                                                                    .into(),
                                                                ))
                                                                .h(px(ROW_HEIGHT))
                                                                .mx(px(ROW_INSET_X))
                                                                .px(px(6.0))
                                                                .gap(px(4.0))
                                                                .rounded(px(4.0))
                                                                .items_center()
                                                                .hover(|style| {
                                                                    style.bg(cx.theme().table_hover)
                                                                })
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.toggle_group_collapsed(
                                                                            pane_id, &key_owned, cx,
                                                                        );
                                                                    },
                                                                ))
                                                                .child(
                                                                    Icon::new(if *collapsed {
                                                                        IconName::ChevronRight
                                                                    } else {
                                                                        IconName::ChevronDown
                                                                    })
                                                                    .size(px(12.0))
                                                                    .text_color(
                                                                        cx.theme().muted_foreground,
                                                                    ),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(px(11.0))
                                                                        .font_weight(
                                                                            FontWeight::SEMIBOLD,
                                                                        )
                                                                        .truncate()
                                                                        .child(format!(
                                                                            "{label} ({count})"
                                                                        )),
                                                                )
                                                                .into_any_element()
                                                        }
                                                        DisplayRow::Entry { entry, .. } => {
                                                            let entry_path =
                                                                entry.path().to_path_buf();
                                                            let is_dir = entry.is_dir();
                                                            let is_in_chain = active_sub
                                                                .as_deref()
                                                                .is_some_and(|p| p == entry.path());
                                                            let is_selected = selected_for_col
                                                                .contains(entry.path());
                                                            let cache_key = icon_cache_key(entry);
                                                            let shell_icon =
                                                                match this.icon_cache.get(&cache_key)
                                                                {
                                                                    Some(c) => c.clone(),
                                                                    None => {
                                                                        this.icon_pool.request(
                                                                            cache_key,
                                                                            entry_path.clone(),
                                                                            24,
                                                                            ImageKind::Icon,
                                                                        );
                                                                        None
                                                                    }
                                                                };
                                                            let drag_icon = shell_icon.clone();
                                                            let drag_name = entry
                                                                .display_name(show_extensions)
                                                                .to_string();
                                                            let is_focused = this
                                            .workspace
                                            .pane(pane_id)
                                            .is_some_and(|p| {
                                                let t = p.active_tab();
                                                t.focus_walk()
                                                    && t.focused_path()
                                                        == Some(entry_path.as_path())
                                            });
                                        let is_renaming = this
                                                                .inline_rename
                                                                .as_ref()
                                                                .is_some_and(|r| {
                                                                    r.pane_id == pane_id
                                                                        && r.path == entry_path
                                                                });
                                                            let icon_el: AnyElement =
                                                                if let Some(img_ref) = shell_icon {
                                                                    img(img_ref)
                                                                        .size(px(ROW_ICON_SIZE))
                                                                        .flex_shrink_0()
                                                                        .into_any_element()
                                                                } else {
                                                                    Icon::new(if is_dir {
                                                                        IconName::Folder
                                                                    } else {
                                                                        IconName::File
                                                                    })
                                                                    .size(px(ROW_ICON_SIZE))
                                                                    .text_color(
                                                                        cx.theme().muted_foreground,
                                                                    )
                                                                    .into_any_element()
                                                                };
                                                            let icon_el: AnyElement = if is_dimmed_entry(entry) {
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .opacity(HIDDEN_ICON_OPACITY)
                                                                    .child(icon_el)
                                                                    .into_any_element()
                                                            } else {
                                                                icon_el
                                                            };

                                                            div()
                                                                .w_full()
                                                                .px(px(ROW_INSET_X))
                                                                .child(
                                                                    h_flex()
                                                                        .id(ElementId::Name(
                                                                            format!(
                                                                                "col-row-{pane_key}-{col_ix}-{}",
                                                                                entry
                                                                                    .path()
                                                                                    .to_string_lossy()
                                                                            )
                                                                            .into(),
                                                                        ))
                                                                        .relative()
                                                                        .h(px(ROW_HEIGHT))
                                                                        .child(record_item_bounds(
                                                                            item_bounds_for_col
                                                                                .clone(),
                                                                            entry_path.clone(),
                                                                        ))
                                                                        .w_full()
                                                                        .px(px(8.0))
                                                                        .gap(px(6.0))
                                                                        .rounded(px(4.0))
                                                                        .items_center()
                                                                        .justify_between()
                                                                        .text_size(px(ROW_FONT_SIZE))
                                                                        .when(this.cut_paths.contains(&entry_path), |row| {
                                                                            row.opacity(0.5)
                                                                        })
                                                                        .when(is_selected, |row| {
                                                                            let is_active_pane =
                                                                                this.workspace.active_pane_id()
                                                                                    == pane_id;
                                                                            row.bg(selection_bg(
                                                                                is_active_pane,
                                                                                cx.theme(),
                                                                            ))
                                                                        })
                                                                        .when(!is_selected, |row| {
                                                                            let is_active_pane =
                                                                                this.workspace.active_pane_id()
                                                                                    == pane_id;
                                                                            row.when(!is_in_chain && ix % 2 == 1, |row| {
                                                                                row.bg(cx.theme().secondary.opacity(0.28))
                                                                            })
                                                                            .when(is_in_chain, |row| {
                                                                                row.bg(cx.theme().table_hover)
                                                                            })
                                                                            .when(is_focused, |row| {
                                                                                row.border_1()
                                                                                    .border_color(
                                                                                        selection_border(
                                                                                            is_active_pane,
                                                                                            cx.theme(),
                                                                                        ),
                                                                                    )
                                                                            })
                                                                            .hover(|style| {
                                                                                style.bg(
                                                                                    cx.theme().table_hover,
                                                                                )
                                                                            })
                                                                        })
                                                                        .when(!is_renaming, |row| {
                                                                            let payload = DraggedItems::from_selection(
                                                                                &selected_for_col,
                                                                                &entry_path,
                                                                                drag_name,
                                                                                is_dir,
                                                                                pane_id,
                                                                                drag_icon,
                                                                            );
                                                                            row.on_drag(payload, |d, offset, _, cx| {
                                                                                cx.new(|_| DragPreview::from_dragged(d, offset))
                                                                            })
                                                                            .external_drag_payload::<DraggedItems>(|d, _, _| {
                                                                                d.to_external_payload()
                                                                            })
                                                                        })
                                                                        .when(is_dir, |row| {
                                                                            let dest_spring = entry_path.clone();
                                                                            let dest_spring_ext = entry_path.clone();
                                                                            row.on_drag_move::<DraggedItems>(cx.listener(
                                                                                move |this,
                                                                                      ev: &DragMoveEvent<DraggedItems>,
                                                                                      window,
                                                                                      cx| {
                                                                                    let sources = ev.drag(cx).paths.clone();
                                                                                    this.handle_drag_move_over_folder(
                                                                                        pane_id,
                                                                                        dest_spring.clone(),
                                                                                        &sources,
                                                                                        ev.bounds.contains(&ev.event.position),
                                                                                        window,
                                                                                        cx,
                                                                                    );
                                                                                },
                                                                            ))
                                                                            .on_drag_move::<ExternalPaths>(cx.listener(
                                                                                move |this,
                                                                                      ev: &DragMoveEvent<ExternalPaths>,
                                                                                      window,
                                                                                      cx| {
                                                                                    let sources = ev.drag(cx).paths().to_vec();
                                                                                    this.handle_drag_move_over_folder(
                                                                                        pane_id,
                                                                                        dest_spring_ext.clone(),
                                                                                        &sources,
                                                                                        ev.bounds.contains(&ev.event.position),
                                                                                        window,
                                                                                        cx,
                                                                                    );
                                                                                },
                                                                            ))
                                                                        })
                                                                        .when(
                                                                            is_dir
                                                                                || (!crate::archive_view::is_inside_archive_by_name(&entry_path)
                                                                                    && crate::archive_view::is_editable_by_name(&entry_path)),
                                                                            |row| {
                                                                            let dest_over = entry_path.clone();
                                                                            let dest_ext_over = entry_path.clone();
                                                                            let dest_drop = entry_path.clone();
                                                                            let dest_ext = entry_path.clone();
                                                                            row.drag_over::<DraggedItems>(
                                                                                move |style, dragged, window, cx| {
                                                                                    if can_drop_into_dir(
                                                                                        dragged,
                                                                                        &dest_over,
                                                                                        window.modifiers(),
                                                                                    ) {
                                                                                        drop_target_style(style, cx)
                                                                                    } else {
                                                                                        style
                                                                                    }
                                                                                },
                                                                            )
                                                                            .drag_over::<ExternalPaths>(
                                                                                move |style, external, window, cx| {
                                                                                    if can_drop_paths_into_dir(
                                                                                        external.paths(),
                                                                                        &dest_ext_over,
                                                                                        window.modifiers(),
                                                                                    ) {
                                                                                        drop_target_style(style, cx)
                                                                                    } else {
                                                                                        style
                                                                                    }
                                                                                },
                                                                            )
                                                                            .on_drop::<DraggedItems>(cx.listener(
                                                                                move |this,
                                                                                      dragged: &DraggedItems,
                                                                                      window,
                                                                                      cx| {
                                                                                    cx.stop_propagation();
                                                                                    this.handle_item_drop(
                                                                                        dragged.paths.clone(),
                                                                                        dest_drop.clone(),
                                                                                        window,
                                                                                        cx,
                                                                                    );
                                                                                },
                                                                            ))
                                                                            .on_drop::<ExternalPaths>(cx.listener(
                                                                                move |this,
                                                                                      external: &ExternalPaths,
                                                                                      window,
                                                                                      cx| {
                                                                                    cx.stop_propagation();
                                                                                    this.handle_item_drop(
                                                                                        external.paths().to_vec(),
                                                                                        dest_ext.clone(),
                                                                                        window,
                                                                                        cx,
                                                                                    );
                                                                                },
                                                                            ))
                                                                        })
                                                                        .on_mouse_down(
                                                                            MouseButton::Right,
                                                                            {
                                                                                let ctx_path = entry_path.clone();
                                                                                cx.listener(
                                                                                    move |this,
                                                                                          ev: &MouseDownEvent,
                                                                                          window,
                                                                                          cx| {
                                                                                        cx.stop_propagation();
                                                                                        this.open_item_context_menu(
                                                                                            pane_id,
                                                                                            ctx_path.clone(),
                                                                                            ev.position,
                                                                                            window,
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                )
                                                                            },
                                                                        )
                                                                        .when(is_dir, |el| {
                                                                            let mid_path =
                                                                                entry_path.clone();
                                                                            el.on_mouse_down(
                                                                                MouseButton::Middle,
                                                                                cx.listener(
                                                                                    move |this,
                                                                                          _,
                                                                                          _,
                                                                                          cx| {
                                                                                        cx.stop_propagation();
                                                                                        this.open_new_tab_in_background(
                                                                                            pane_id,
                                                                                            mid_path.clone(),
                                                                                            cx,
                                                                                        );
                                                                                    },
                                                                                ),
                                                                            )
                                                                        })
                                                                        .on_click(cx.listener(
                                                                            move |this,
                                                                                  event: &ClickEvent,
                                                                                  window,
                                                                                  cx| {
                                                                                cx.stop_propagation();
                                                                                if event.click_count() >= 2
                                                                                {
                                                                                    this.open_item(
                                                                                        pane_id,
                                                                                        entry_path.clone(),
                                                                                        is_dir,
                                                                                        window,
                                                                                        cx,
                                                                                    );
                                                                                } else {
                                                                                    this.select_column_entry(
                                                                                        pane_id,
                                                                                        col_ix,
                                                                                        entry_path.clone(),
                                                                                        is_dir,
                                                                                        event.modifiers(),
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
                                                                                .gap(px(6.0))
                                                                                .items_center()
                                                                                .child(icon_el)
                                                                                .child(
                                                                                    if let Some(rename_el) = this
                                                                                        .render_inline_rename_input(
                                                                                            pane_id,
                                                                                            entry.path(),
                                                                                            true,
                                                                                            cx,
                                                                                        )
                                                                                    {
                                                                                        div()
                                                                                            .flex_1()
                                                                                            .min_w_0()
                                                                                            .child(rename_el)
                                                                                    } else {
                                                                                        div()
                                                                                            .truncate()
                                                                                            .when(
                                                                                                is_dimmed_entry(entry),
                                                                                                |d| {
                                                                                                    d.text_color(
                                                                                                        cx.theme()
                                                                                                            .muted_foreground,
                                                                                                    )
                                                                                                },
                                                                                            )
                                                                                            .child(
                                                                                                entry
                                                                                                    .display_name(
                                                                                                        show_extensions,
                                                                                                    )
                                                                                                    .to_string(),
                                                                                            )
                                                                                    },
                                                                                )
                                                                                .when(
                                                                                    !is_renaming
                                                                                        && is_shortcut_entry(
                                                                                            entry,
                                                                                        ),
                                                                                    |row| {
                                                                                        row.child(
                                                                                            shortcut_inline_badge(
                                                                                                cx.theme()
                                                                                                    .muted,
                                                                                                cx.theme()
                                                                                                    .muted_foreground,
                                                                                            ),
                                                                                        )
                                                                                    },
                                                                                ),
                                                                        )
                                                                        .when(is_dir, |row| {
                                                                            row.child(
                                                                                Icon::new(
                                                                                    IconName::ChevronRight,
                                                                                )
                                                                                .size(px(12.0))
                                                                                .flex_shrink_0()
                                                                                .text_color(
                                                                                    cx.theme()
                                                                                        .muted_foreground,
                                                                                ),
                                                                            )
                                                                        }),
                                                                )
                                                                .into_any_element()
                                                        }
                                                    })
                                                    .collect()
                                            },
                                        ),
                                    )
                                    .track_scroll(&col_handle)
                                    .size_full()
                                    .into_any_element()
                                });
                            let col_el = div()
                                .relative()
                                .w(px(230.0))
                                .h_full()
                                .flex_shrink_0()
                                .child(col_el)
                                .when(show_col_vscroll, |container| {
                                    container.child(
                                        Scrollbar::vertical(&col_handle).id(ElementId::Name(
                                            format!("col-vscrollbar-{pane_key}-{col_ix}").into(),
                                        )),
                                    )
                                });
                            miller_strip = miller_strip.child(col_el);
                        }

                        div()
                            .relative()
                            .size_full()
                            .min_w_0()
                            .overflow_hidden()
                            .child(miller_strip)
                            .when_some(miller_scroll_handle, |container, handle| {
                                container.child(
                                    Scrollbar::horizontal(&handle).id(ElementId::Name(
                                        format!("columns-hscrollbar-{pane_key}").into(),
                                    )),
                                )
                            })
                            .into_any_element()
                    } else {
                        let is_tree_details = view_mode == ViewMode::TreeDetails;
                        let rows_for_list = if is_tree_details {
                            expand_tree_rows(display_rows, &expanded_dirs, &self.subdir_cache)
                        } else {
                            display_rows
                        };
                        let count = rows_for_list.len();
                        let expanded_for_list = expanded_dirs;
                        let selected_for_list = selected_paths;
                        let item_bounds_for_list = item_bounds;
                        let mut list = uniform_list(
                            ElementId::Name(format!("file-list-{pane_key}").into()),
                            count,
                            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                                range
                                    .map(|ix| match &rows_for_list[ix] {
                                        DisplayRow::GroupHeader {
                                            key,
                                            label,
                                            count,
                                            collapsed,
                                        } => {
                                            let key_owned = key.clone();
                                            let header_id = ElementId::Name(
                                                format!("grp-{pane_key}-{key}").into(),
                                            );
                                            div()
                                                .w_full()
                                                .px(px(ROW_INSET_X))
                                                .child(
                                                    h_flex()
                                                        .id(header_id)
                                                        .h(px(ROW_HEIGHT))
                                                        .w_full()
                                                        .px(px(8.0))
                                                        .gap(px(6.0))
                                                        .rounded(px(4.0))
                                                        .items_center()
                                                        .hover(|style| {
                                                            style.bg(cx.theme().table_hover)
                                                        })
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.toggle_group_collapsed(
                                                                    pane_id, &key_owned, cx,
                                                                );
                                                            },
                                                        ))
                                                        .child(
                                                            Icon::new(if *collapsed {
                                                                IconName::ChevronRight
                                                            } else {
                                                                IconName::ChevronDown
                                                            })
                                                            .size(px(14.0))
                                                            .text_color(cx.theme().muted_foreground),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(12.0))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(cx.theme().foreground)
                                                                .child(label.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_size(px(11.0))
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .child(format!("({count})")),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .h(px(1.0))
                                                                .ml(px(4.0))
                                                                .bg(cx.theme().table_row_border),
                                                        ),
                                                )
                                                .into_any_element()
                                        }
                                        DisplayRow::Entry { entry, depth } => {
                                        let entry_path = entry.path().to_path_buf();
                                        let click_path = entry_path.clone();
                                        let is_dir = entry.is_dir();
                                        let is_expanded = is_dir && expanded_for_list.contains(&entry_path);
                                        let indent_px = (*depth as f32) * 16.0;
                                        let is_selected = selected_for_list.contains(entry.path());

                                        let cache_key = icon_cache_key(entry);
                                        let shell_icon = match this.icon_cache.get(&cache_key) {
                                            Some(cached) => cached.clone(),
                                            None => {
                                                this.icon_pool.request(
                                                    cache_key,
                                                    entry_path.clone(),
                                                    24,
                                                    ImageKind::Icon,
                                                );
                                                None
                                            }
                                        };

                                        let drag_icon = shell_icon.clone();
                                        let drag_name =
                                            entry.display_name(show_extensions).to_string();
                                        let is_focused = this
                                            .workspace
                                            .pane(pane_id)
                                            .is_some_and(|p| {
                                                let t = p.active_tab();
                                                t.focus_walk()
                                                    && t.focused_path()
                                                        == Some(entry_path.as_path())
                                            });
                                        let is_renaming =
                                            this.inline_rename.as_ref().is_some_and(|r| {
                                                r.pane_id == pane_id && r.path == entry_path
                                            });
                                        let icon_el: AnyElement = if let Some(render_img) =
                                            shell_icon
                                        {
                                            img(render_img)
                                                .size(px(ROW_ICON_SIZE))
                                                .flex_shrink_0()
                                                .into_any_element()
                                        } else {
                                            let fallback = match entry.kind() {
                                                EntryKind::Directory => IconName::Folder,
                                                EntryKind::Symlink => IconName::ExternalLink,
                                                EntryKind::File => IconName::File,
                                            };
                                            Icon::new(fallback)
                                                .size(px(ROW_ICON_SIZE))
                                                .text_color(if is_dir {
                                                    cx.theme().foreground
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

                                        let row_group: SharedString =
                                            format!("tree-row-{pane_key}-{ix}").into();

                                        div().w_full().px(px(ROW_INSET_X)).child(
                                            h_flex()
                                                .id(row_id)
                                                .group(row_group.clone())
                                                .relative()
                                                .h(px(ROW_HEIGHT))
                                                .child(record_item_bounds(
                                                    item_bounds_for_list.clone(),
                                                    entry_path.clone(),
                                                ))
                                                .w_full()
                                                .px(px(4.0))
                                                .rounded(px(4.0))
                                                .items_center()
                                                .text_size(px(ROW_FONT_SIZE))
                                                .when(this.cut_paths.contains(&entry_path), |row| {
                                                    row.opacity(0.5)
                                                })
                                                .when(is_selected, |this_el| {
                                                    let is_active_pane =
                                                        this.workspace.active_pane_id() == pane_id;
                                                    this_el
                                                        .bg(selection_bg(is_active_pane, cx.theme()))
                                                        .text_color(cx.theme().foreground)
                                                })
                                                .when(!is_selected, |this_el| {
                                                    let is_active_pane =
                                                        this.workspace.active_pane_id() == pane_id;
                                                    this_el
                                                        .when(ix % 2 == 1, |row| {
                                                            row.bg(cx.theme().secondary.opacity(0.28))
                                                        })
                                                        .when(is_focused, |row| {
                                                            row.border_1().border_color(
                                                                selection_border(
                                                                    is_active_pane,
                                                                    cx.theme(),
                                                                ),
                                                            )
                                                        })
                                                        .hover(|style| {
                                                            style.bg(cx.theme().table_hover)
                                                        })
                                                })
                                                .when(!is_renaming, |row| {
                                                    let payload = DraggedItems::from_selection(
                                                        &selected_for_list,
                                                        &entry_path,
                                                        drag_name,
                                                        is_dir,
                                                        pane_id,
                                                        drag_icon,
                                                    );
                                                    row.on_drag(payload, |d, offset, _, cx| {
                                                        cx.new(|_| DragPreview::from_dragged(d, offset))
                                                    })
                                                    .external_drag_payload::<DraggedItems>(|d, _, _| {
                                                        d.to_external_payload()
                                                    })
                                                })
                                                .when(is_dir, |row| {
                                                    let dest_spring = entry_path.clone();
                                                    let dest_spring_ext = entry_path.clone();
                                                    row.on_drag_move::<DraggedItems>(cx.listener(
                                                        move |this,
                                                              ev: &DragMoveEvent<DraggedItems>,
                                                              window,
                                                              cx| {
                                                            let sources = ev.drag(cx).paths.clone();
                                                            this.handle_drag_move_over_folder(
                                                                pane_id,
                                                                dest_spring.clone(),
                                                                &sources,
                                                                ev.bounds
                                                                    .contains(&ev.event.position),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                    .on_drag_move::<ExternalPaths>(cx.listener(
                                                        move |this,
                                                              ev: &DragMoveEvent<ExternalPaths>,
                                                              window,
                                                              cx| {
                                                            let sources =
                                                                ev.drag(cx).paths().to_vec();
                                                            this.handle_drag_move_over_folder(
                                                                pane_id,
                                                                dest_spring_ext.clone(),
                                                                &sources,
                                                                ev.bounds
                                                                    .contains(&ev.event.position),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                })
                                                .when(
                                                    is_dir
                                                        || (!crate::archive_view::is_inside_archive_by_name(&entry_path)
                                                            && crate::archive_view::is_editable_by_name(&entry_path)),
                                                    |row| {
                                                    let dest_over = entry_path.clone();
                                                    let dest_ext_over = entry_path.clone();
                                                    let dest_drop = entry_path.clone();
                                                    let dest_ext = entry_path.clone();
                                                    row.drag_over::<DraggedItems>(
                                                        move |style, dragged, window, cx| {
                                                            if can_drop_into_dir(
                                                                dragged,
                                                                &dest_over,
                                                                window.modifiers(),
                                                            ) {
                                                                drop_target_style(style, cx)
                                                            } else {
                                                                style
                                                            }
                                                        },
                                                    )
                                                    .drag_over::<ExternalPaths>(
                                                        move |style, external, window, cx| {
                                                            if can_drop_paths_into_dir(
                                                                external.paths(),
                                                                &dest_ext_over,
                                                                window.modifiers(),
                                                            ) {
                                                                drop_target_style(style, cx)
                                                            } else {
                                                                style
                                                            }
                                                        },
                                                    )
                                                    .on_drop::<DraggedItems>(cx.listener(
                                                        move |this,
                                                              dragged: &DraggedItems,
                                                              window,
                                                              cx| {
                                                            cx.stop_propagation();
                                                            this.handle_item_drop(
                                                                dragged.paths.clone(),
                                                                dest_drop.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                    .on_drop::<ExternalPaths>(cx.listener(
                                                        move |this,
                                                              external: &ExternalPaths,
                                                              window,
                                                              cx| {
                                                            cx.stop_propagation();
                                                            this.handle_item_drop(
                                                                external.paths().to_vec(),
                                                                dest_ext.clone(),
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    ))
                                                })
                                                .on_mouse_down(
                                                    MouseButton::Right,
                                                    {
                                                        let ctx_path = click_path.clone();
                                                        cx.listener(
                                                            move |this,
                                                                  ev: &MouseDownEvent,
                                                                  window,
                                                                  cx| {
                                                                cx.stop_propagation();
                                                                this.open_item_context_menu(
                                                                    pane_id,
                                                                    ctx_path.clone(),
                                                                    ev.position,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        )
                                                    },
                                                )
                                                .when(is_dir, |el| {
                                                    let mid_path = click_path.clone();
                                                    el.on_mouse_down(
                                                        MouseButton::Middle,
                                                        cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.open_new_tab_in_background(
                                                                pane_id,
                                                                mid_path.clone(),
                                                                cx,
                                                            );
                                                        }),
                                                    )
                                                })
                                                .on_click(cx.listener(
                                                    move |this,
                                                          event: &ClickEvent,
                                                          window,
                                                          cx| {
                                                        if event.click_count() >= 2 {
                                                            this.open_item(
                                                                pane_id,
                                                                click_path.clone(),
                                                                is_dir,
                                                                window,
                                                                cx,
                                                            );
                                                        } else {
                                                            this.select_entry_with_modifiers(
                                                                pane_id,
                                                                click_path.clone(),
                                                                event.modifiers(),
                                                                window,
                                                                cx,
                                                            );
                                                        }
                                                    },
                                                ))
                                                .child(
                                                    h_flex()
                                                        .relative()
                                                        .h_full()
                                                        .flex_basis(px(300.0))
                                                        .flex_grow(1.0)
                                                        .flex_shrink(0.02)
                                                        .min_w_0()
                                                        .overflow_hidden()
                                                        .px(px(8.0))
                                                        .pl(px(8.0 + indent_px))
                                                        .gap(px(6.0))
                                                        .items_center()
                                                        .when(is_tree_details && *depth > 0, |row| {
                                                            let guide_color =
                                                                cx.theme().sidebar_border;
                                                            row.children((0..*depth).map(|level| {
                                                                div()
                                                                    .absolute()
                                                                    .top_0()
                                                                    .bottom_0()
                                                                    .left(px(
                                                                        8.0 + (level as f32) * 16.0
                                                                            + 7.5,
                                                                    ))
                                                                    .w(px(1.0))
                                                                    .bg(guide_color)
                                                            }))
                                                        })
                                                        .when(is_tree_details, |row| {
                                                            let chev_path = entry_path.clone();
                                                            row.child(
                                                                div()
                                                                    .id(ElementId::Name(
                                                                        format!(
                                                                            "tree-chev-{pane_key}-{}",
                                                                            entry_path.to_string_lossy()
                                                                        )
                                                                        .into(),
                                                                    ))
                                                                    .size(px(16.0))
                                                                    .flex_shrink_0()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_center()
                                                                    .rounded(px(3.0))
                                                                    .when(is_dir, |chev| {
                                                                        chev.hover(|style| {
                                                                            style.bg(
                                                                                cx.theme()
                                                                                    .secondary_hover,
                                                                            )
                                                                        })
                                                                        .on_mouse_down(
                                                                            MouseButton::Left,
                                                                            |_, _, cx| {
                                                                                cx.stop_propagation();
                                                                            },
                                                                        )
                                                                        .on_click(cx.listener(
                                                                            move |this,
                                                                                  ev: &ClickEvent,
                                                                                  _,
                                                                                  cx| {
                                                                                cx.stop_propagation();
                                                                                this.toggle_tree_dir_action(
                                                                                    pane_id,
                                                                                    chev_path.clone(),
                                                                                    ev.modifiers().shift,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        ))
                                                                        .child(
                                                                            Icon::new(
                                                                                if is_expanded {
                                                                                    IconName::ChevronDown
                                                                                } else {
                                                                                    IconName::ChevronRight
                                                                                },
                                                                            )
                                                                            .size(px(12.0))
                                                                            .text_color(
                                                                                cx.theme()
                                                                                    .muted_foreground,
                                                                            ),
                                                                        )
                                                                    }),
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .flex_shrink_0()
                                                                .when(is_dimmed_entry(entry), |d| {
                                                                    d.opacity(HIDDEN_ICON_OPACITY)
                                                                })
                                                                .child(icon_el),
                                                        )
                                                        .child({
                                                            let rename_el = this
                                                                .render_inline_rename_input(
                                                                    pane_id,
                                                                    entry.path(),
                                                                    false,
                                                                    cx,
                                                                );
                                                            if let Some(rename_el) = rename_el {
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .child(rename_el)
                                                            } else {
                                                                div()
                                                                    .min_w_0()
                                                                    .truncate()
                                                                    .when(is_dimmed_entry(entry), |this| {
                                                                        this.text_color(
                                                                            cx.theme()
                                                                                .muted_foreground,
                                                                        )
                                                                    })
                                                                    .child(
                                                                        entry
                                                                            .display_name(
                                                                                show_extensions,
                                                                            )
                                                                            .to_string(),
                                                                    )
                                                            }
                                                        })
                                                        .when(
                                                            !is_renaming
                                                                && is_shortcut_entry(entry),
                                                            |this| {
                                                                this.child(shortcut_inline_badge(
                                                                    cx.theme().muted,
                                                                    cx.theme().muted_foreground,
                                                                ))
                                                            },
                                                        )
                                                        .when(
                                                            entry.is_cloud_placeholder(),
                                                            |this| {
                                                                this.child(
                                                                    div()
                                                                        .text_size(px(11.0))
                                                                        .text_color(
                                                                            cx.theme()
                                                                                .muted_foreground,
                                                                        )
                                                                        .child("(cloud)"),
                                                                )
                                                            },
                                                        )
                                                        .when(
                                                            is_tree_details
                                                                && is_dir
                                                                && this.inline_rename.is_none(),
                                                            |row| {
                                                                let btn_path = entry_path.clone();
                                                                let hover_bg =
                                                                    cx.theme().secondary_hover;
                                                                let fg =
                                                                    cx.theme().muted_foreground;
                                                                let hover_fg =
                                                                    cx.theme().foreground;
                                                                row.child(div().flex_1()).child(
                                                                    div()
                                                                        .id(ElementId::Name(
                                                                            format!(
                                                                                "tree-row-toggle-{pane_key}-{ix}"
                                                                            )
                                                                            .into(),
                                                                        ))
                                                                        .flex_shrink_0()
                                                                        .px(px(6.0))
                                                                        .py(px(1.0))
                                                                        .rounded(px(3.0))
                                                                        .text_size(px(11.0))
                                                                        .text_color(fg)
                                                                        .cursor_pointer()
                                                                        .opacity(0.0)
                                                                        .group_hover(
                                                                            row_group.clone(),
                                                                            |s| s.opacity(1.0),
                                                                        )
                                                                        .hover(move |s| {
                                                                            s.bg(hover_bg)
                                                                                .text_color(hover_fg)
                                                                        })
                                                                        .on_mouse_down(
                                                                            MouseButton::Left,
                                                                            |_, _, cx| {
                                                                                cx.stop_propagation();
                                                                            },
                                                                        )
                                                                        .on_click(cx.listener(
                                                                            move |this, _, _, cx| {
                                                                                cx.stop_propagation();
                                                                                this.toggle_tree_dir_action(
                                                                                    pane_id,
                                                                                    btn_path.clone(),
                                                                                    true,
                                                                                    cx,
                                                                                );
                                                                            },
                                                                        ))
                                                                        .child(if is_expanded {
                                                                            "Collapse all"
                                                                        } else {
                                                                            "Expand all"
                                                                        }),
                                                                )
                                                            },
                                                        ),
                                                )
                                                .when(is_accessed_view, |row| {
                                                    let accessed_text = {
                                                        use chrono::{Local, TimeZone};
                                                        let ms = entry.accessed_ms();
                                                        if ms <= 0 {
                                                            String::new()
                                                        } else {
                                                            Local
                                                                .timestamp_millis_opt(ms)
                                                                .single()
                                                                .map(|dt| {
                                                                    dt.format("%Y-%m-%d %H:%M")
                                                                        .to_string()
                                                                })
                                                                .unwrap_or_default()
                                                        }
                                                    };
                                                    let location_text = entry_path
                                                        .parent()
                                                        .map(|p| p.to_string_lossy().into_owned())
                                                        .unwrap_or_default();
                                                    row.child(
                                                        div()
                                                            .flex_basis(px(132.0))
                                                            .flex_grow_0()
                                                            .flex_shrink(1.5)
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .px(px(8.0))
                                                            .text_size(px(12.0))
                                                            .text_color(cx.theme().muted_foreground)
                                                            .truncate()
                                                            .child(accessed_text),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_basis(px(200.0))
                                                            .flex_grow(0.25)
                                                            .flex_shrink(1.8)
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .px(px(8.0))
                                                            .text_size(px(12.0))
                                                            .text_color(cx.theme().muted_foreground)
                                                            .truncate()
                                                            .child(location_text),
                                                    )
                                                })
                                                .when(!is_accessed_view, |row| {
                                                    row.child(
                                                        div()
                                                            .flex_basis(px(132.0))
                                                            .flex_grow_0()
                                                            .flex_shrink(1.5)
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .px(px(8.0))
                                                            .text_size(px(12.0))
                                                            .text_color(cx.theme().muted_foreground)
                                                            .truncate()
                                                            .child(
                                                                entry
                                                                    .modified_label_value()
                                                                    .to_string(),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_basis(if is_recycle_bin {
                                                                px(180.0)
                                                            } else {
                                                                px(100.0)
                                                            })
                                                            .flex_grow_0()
                                                            .flex_shrink(1.8)
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .px(px(8.0))
                                                            .text_size(px(12.0))
                                                            .text_color(cx.theme().muted_foreground)
                                                            .truncate()
                                                            .child(if is_recycle_bin {
                                                                this.recycle_items
                                                                    .get(&entry_path)
                                                                    .map(|r| {
                                                                        r.original_location.clone()
                                                                    })
                                                                    .unwrap_or_default()
                                                            } else {
                                                                entry.type_label()
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_basis(px(82.0))
                                                            .flex_grow_0()
                                                            .flex_shrink(1.3)
                                                            .min_w_0()
                                                            .overflow_hidden()
                                                            .px(px(8.0))
                                                            .text_size(px(12.0))
                                                            .text_color(cx.theme().muted_foreground)
                                                            .text_right()
                                                            .truncate()
                                                            .child(size_text),
                                                    )
                                                }),
                                        )
                                        .into_any_element()
                                        }
                                    })
                                    .collect()
                            }),
                        )
                        .size_full();
                        if let Some(handle) = scroll_handle.as_ref() {
                            list = list.track_scroll(handle);
                        }
                        div()
                            .relative()
                            .size_full()
                            .child(list)
                            .when_some(scroll_handle, |container, handle| {
                                container.child(
                                    Scrollbar::vertical(&handle).id(ElementId::Name(
                                        format!("list-vscrollbar-{pane_key}").into(),
                                    )),
                                )
                            })
                            .into_any_element()
                    })
                    .when_some(marquee_overlay, |body, overlay| body.child(overlay)),
            )
            })
            .into_any_element()
    }

    fn render_sort_header(
        &self,
        pane_id: PaneId,
        label: &'static str,
        field: SortField,
        active_field: SortField,
        active_order: SortOrder,
        basis: Pixels,
        grow: f32,
        shrink: f32,
        show_right_border: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pane_key = pane_id.0;
        let sort_locked = self
            .workspace
            .pane(pane_id)
            .and_then(|p| VirtualLocation::from_path(p.active_tab().path()))
            .is_some_and(VirtualLocation::is_sort_locked);
        let is_active = !sort_locked && field == active_field;
        let sort_icon = match active_order {
            SortOrder::Asc => IconName::SortAscending,
            SortOrder::Desc => IconName::SortDescending,
        };

        h_flex()
            .id(ElementId::Name(format!("sort-{pane_key}-{label}").into()))
            .h_full()
            .px(px(8.0))
            .gap(px(4.0))
            .items_center()
            .flex_basis(basis)
            .flex_grow(grow)
            .flex_shrink(shrink)
            .min_w_0()
            .overflow_hidden()
            .when(show_right_border, |this| {
                this.border_r_1().border_color(cx.theme().table_row_border)
            })
            .when(field == SortField::Size, |this| this.justify_end())
            .when(!sort_locked, |this| {
                this.hover(|style| style.text_color(cx.theme().foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_sort(pane_id, field, cx);
                    }))
            })
            .child(div().min_w_0().truncate().child(label))
            .when(is_active, |this| {
                this.child(Icon::new(sort_icon).size(px(12.0)).flex_shrink_0())
            })
    }

    /// GNOME Nautilus-style floating status pill overlaid on the bottom-right corner.
    /// Auto-hides when there is no selection and stays visible while items are selected.
    pub(crate) fn render_floating_status_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (sel_count, sel_bytes) = self.selected_summary();
        if sel_count == 0 {
            return None;
        }

        let text = if sel_count == 1 {
            if let Some(entry) = self.selected_entry() {
                let show_extensions = self.workspace.active_pane().active_tab().show_extensions();
                let name = entry.display_name(show_extensions);
                if let Some(size) = entry.size_bytes_value() {
                    format!("“{name}” selected ({})", format_bytes(size))
                } else {
                    format!("“{name}” selected")
                }
            } else {
                "1 item selected".to_string()
            }
        } else if sel_bytes > 0 {
            format!("{sel_count} items selected ({})", format_bytes(sel_bytes))
        } else {
            format!("{sel_count} items selected")
        };

        let label = if self.dry_run {
            format!("DRY RUN · {text}")
        } else {
            text
        };

        Some(
            div()
                .absolute()
                .right(px(12.0))
                .bottom(px(10.0))
                .px(px(12.0))
                .py(px(4.0))
                .rounded_full()
                .bg(cx.theme().secondary)
                .border_1()
                .border_color(cx.theme().border)
                .shadow_sm()
                .text_size(px(12.0))
                .text_color(cx.theme().foreground)
                .max_w(px(420.0))
                .truncate()
                .child(label)
                .into_any_element(),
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

        let (sel_count, sel_bytes) = self.selected_summary();
        let selection_summary = if sel_count == 0 {
            "No selection".to_string()
        } else if sel_count == 1 {
            self.selected_entry()
                .map(|entry| {
                    if let Some(size) = entry.size_bytes_value() {
                        format!("1 selected ({})", format_bytes(size))
                    } else {
                        "1 folder selected".to_string()
                    }
                })
                .unwrap_or_else(|| "1 selected".to_string())
        } else if sel_bytes > 0 {
            format!("{sel_count} selected ({})", format_bytes(sel_bytes))
        } else {
            format!("{sel_count} selected")
        };

        let free_space = self
            .drive_for_path(active_path)
            .map(|d| format!("{} free", format_bytes(d.free_bytes())))
            .unwrap_or_default();

        let mut bar = StatusBar::new()
            .h(px(STATUS_BAR_HEIGHT))
            .px(px(STATUS_BAR_PX))
            .text_size(px(STATUS_BAR_FONT_SIZE))
            .left(format!("{item_count} items"))
            .left(selection_summary);

        if self.dry_run {
            let label = match &self.dry_run_note {
                Some(note) => format!("DRY RUN · {note}"),
                None => "DRY RUN".to_string(),
            };
            bar = bar.left(label);
        }

        bar.right(free_space)
            .right(if self.workspace.active_pane().active_tab().show_hidden() {
                "Hidden: On"
            } else {
                "Hidden: Off"
            })
            .right("Win11")
    }
}
