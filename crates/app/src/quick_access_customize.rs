//! Visual-only customization popup for pinned Quick Access items in the left sidebar.
//!
//! The popup is rendered as a root-level deferred overlay to the right of the sidebar
//! separator. It edits only the sidebar display label and a bundled Lucide icon; real
//! folder names and native Windows icons are never touched.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use fe_core::{QuickAccessCustomization, normalize_folder_key};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    ActiveTheme, Disableable as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::Scrollbar,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::shell::{ExplorerShell, SIDEBAR_RAIL_WIDTH};

const BUBBLE_WIDTH: f32 = 386.0;
const ICON_TILE_SIZE: f32 = 56.0;
const PICKER_COLS: usize = 5;
const PICKER_VISIBLE_ROWS: usize = 6;
const PICKER_CELL: f32 = 32.0;
const PICKER_GAP: f32 = 4.0;
const PICKER_ROW_HEIGHT: f32 = 36.0;
const PICKER_SCROLLBAR_GUTTER: f32 = 10.0;
const PICKER_GRID_WIDTH: f32 =
    PICKER_COLS as f32 * PICKER_CELL + (PICKER_COLS - 1) as f32 * PICKER_GAP;
const PICKER_PANEL_WIDTH: f32 = PICKER_GRID_WIDTH + PICKER_SCROLLBAR_GUTTER;

struct IconChoice {
    name: IconName,
    kebab: String,
    search: String,
}

fn pascal_to_kebab(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 4);
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            let prev_lower =
                i > 0 && (chars[i - 1].is_ascii_lowercase() || chars[i - 1].is_ascii_digit());
            let prev_upper = i > 0 && chars[i - 1].is_ascii_uppercase();
            let next_lower = chars.get(i + 1).is_some_and(|c| c.is_ascii_lowercase());
            if i > 0 && (prev_lower || (prev_upper && next_lower)) {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else if ch == '_' || ch == ' ' {
            out.push('-');
        } else {
            out.push(ch);
        }
    }
    out
}

fn all_icon_choices() -> &'static [IconChoice] {
    static ALL: OnceLock<Vec<IconChoice>> = OnceLock::new();
    ALL.get_or_init(|| {
        IconName::ALL
            .iter()
            .copied()
            .map(|name| {
                let debug = format!("{name:?}");
                let kebab = pascal_to_kebab(&debug);
                let search = format!(
                    "{debug} {kebab} {}",
                    kebab.replace('-', " ")
                )
                .to_ascii_lowercase();
                IconChoice {
                    name,
                    kebab,
                    search,
                }
            })
            .collect()
    })
}

fn stored_icon_name(icon: IconName) -> String {
    format!("{icon:?}")
}

pub(crate) fn resolve_stored_icon(stored: &str) -> Option<IconName> {
    static MAP: OnceLock<HashMap<String, IconName>> = OnceLock::new();
    let map = MAP.get_or_init(|| {
        let mut map = HashMap::new();
        for choice in all_icon_choices() {
            map.insert(format!("{:?}", choice.name), choice.name);
            map.insert(choice.kebab.clone(), choice.name);
        }
        map
    });
    map.get(stored).copied()
}

fn filter_icon_indices(query: &str) -> Vec<usize> {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return (0..all_icon_choices().len()).collect();
    }
    let tokens: Vec<&str> = query.split_whitespace().collect();
    all_icon_choices()
        .iter()
        .enumerate()
        .filter(|(_, choice)| tokens.iter().all(|token| choice.search.contains(token)))
        .map(|(ix, _)| ix)
        .collect()
}

fn normalize_display_name(value: &str, original_name: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed == original_name.trim() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) struct QuickAccessCustomizeState {
    pub(crate) key: String,
    pub(crate) original_name: String,
    pub(crate) anchor: Point<Pixels>,
    pub(crate) default_icon: IconName,
    pub(crate) name_input: Entity<InputState>,
    pub(crate) picker_search: Entity<InputState>,
    pub(crate) picker_open: bool,
    pub(crate) picker_icon: Option<IconName>,
    pub(crate) applied_icon: Option<IconName>,
    pub(crate) filtered_icons: Vec<usize>,
    pub(crate) picker_scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl ExplorerShell {
    pub(crate) fn quick_access_display_name(&self, item: &fe_core::QuickAccessItem) -> String {
        let key = normalize_folder_key(item.path());
        self.quick_access_custom
            .get(&key)
            .and_then(|custom| custom.display_name.as_deref())
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| item.name().to_string())
    }

    pub(crate) fn quick_access_display_icon(
        &self,
        item: &fe_core::QuickAccessItem,
    ) -> gpui_kit::assets::IconName {
        let key = normalize_folder_key(item.path());
        self.quick_access_custom
            .get(&key)
            .and_then(|custom| custom.icon.as_deref())
            .and_then(resolve_stored_icon)
            .unwrap_or_else(|| Self::quick_access_icon(item))
    }

    fn set_quick_access_customization_entry(
        &mut self,
        key: &str,
        display_name: Option<String>,
        icon: Option<String>,
    ) {
        let display_name = display_name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        let icon = icon.filter(|icon| !icon.is_empty());
        if display_name.is_none() && icon.is_none() {
            self.quick_access_custom.remove(key);
        } else {
            self.quick_access_custom.insert(
                key.to_string(),
                QuickAccessCustomization { display_name, icon },
            );
        }
    }

    fn set_quick_access_display_name(&mut self, key: &str, value: &str, original_name: &str) {
        let icon = self
            .quick_access_custom
            .get(key)
            .and_then(|custom| custom.icon.clone());
        let display_name = normalize_display_name(value, original_name);
        self.set_quick_access_customization_entry(key, display_name, icon);
        self.apply_quick_access_custom_names_to_panes();
    }

    pub(crate) fn open_quick_access_customize(
        &mut self,
        path: PathBuf,
        click_position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = normalize_folder_key(&path);
        let Some((original_name, default_icon)) = self
            .quick_access
            .iter()
            .find(|item| normalize_folder_key(item.path()) == key)
            .map(|item| (item.name().to_string(), Self::quick_access_icon(item)))
        else {
            return;
        };
        let custom = self
            .quick_access_custom
            .get(&key)
            .cloned()
            .unwrap_or_default();
        let applied_icon = custom.icon.as_deref().and_then(resolve_stored_icon);
        let initial_name = custom
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| original_name.clone());

        let name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(original_name.clone())
                .default_value(initial_name)
        });
        let picker_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search icons...")
        });

        let name_sub = cx.subscribe_in(
            &name_input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let Some((key, original_name, value)) =
                        this.quick_access_customize.as_ref().map(|state| {
                            (
                                state.key.clone(),
                                state.original_name.clone(),
                                state.name_input.read(cx).value().to_string(),
                            )
                        })
                    else {
                        return;
                    };
                    this.set_quick_access_display_name(&key, &value, &original_name);
                    this.persist_app_settings(true, cx);
                    crate::windows::sync_quick_access_custom(
                        &this.quick_access_custom,
                        cx.entity_id(),
                        cx,
                    );
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.close_quick_access_customize(window, cx);
                }
                _ => {}
            },
        );

        let search_sub = cx.subscribe_in(
            &picker_search,
            window,
            |this, _, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {
                        let query = this
                            .quick_access_customize
                            .as_ref()
                            .map(|state| state.picker_search.read(cx).value().to_string())
                            .unwrap_or_default();
                        if let Some(state) = this.quick_access_customize.as_mut() {
                            state.filtered_icons = filter_icon_indices(&query);
                            state.picker_scroll.scroll_to_item(0, ScrollStrategy::Top);
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.apply_quick_access_picker(window, cx);
                    }
                    _ => {}
                }
            },
        );

        self.quick_access_customize = Some(QuickAccessCustomizeState {
            key,
            original_name,
            anchor: click_position,
            default_icon,
            name_input: name_input.clone(),
            picker_search,
            picker_open: false,
            picker_icon: applied_icon,
            applied_icon,
            filtered_icons: filter_icon_indices(""),
            picker_scroll: UniformListScrollHandle::new(),
            _subscriptions: vec![name_sub, search_sub],
        });

        let focus_input = name_input;
        window.defer(cx, move |window, cx| {
            focus_input.update(cx, |state, cx| {
                state.focus(window, cx);
                let len = state.value().len();
                if len > 0 {
                    state.set_selected_range(0..len, cx);
                }
            });
        });
        cx.notify();
    }

    fn focus_quick_access_name_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self
            .quick_access_customize
            .as_ref()
            .map(|state| state.name_input.clone())
        else {
            return;
        };
        input.update(cx, |state, cx| state.focus(window, cx));
    }

    pub(crate) fn close_quick_access_customize(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quick_access_customize.take().is_some() {
            window.focus(&self.focus_handle, cx);
            self.persist_app_settings(false, cx);
            cx.notify();
        }
    }

    pub(crate) fn cancel_quick_access_icon_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_open = self
            .quick_access_customize
            .as_ref()
            .is_some_and(|state| state.picker_open);
        if !was_open {
            return;
        }
        if let Some(state) = self.quick_access_customize.as_mut() {
            state.picker_open = false;
            state.picker_icon = state.applied_icon;
        }
        self.focus_quick_access_name_input(window, cx);
        cx.notify();
    }

    fn open_quick_access_icon_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((search_input, applied_icon)) = self
            .quick_access_customize
            .as_ref()
            .filter(|state| !state.picker_open)
            .map(|state| (state.picker_search.clone(), state.applied_icon))
        else {
            return;
        };
        if let Some(state) = self.quick_access_customize.as_mut() {
            state.picker_open = true;
            state.picker_icon = applied_icon;
            state.filtered_icons = filter_icon_indices("");
            state
                .picker_scroll
                .scroll_to_item(0, ScrollStrategy::Top);
        }
        search_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    fn select_quick_access_picker_icon(
        &mut self,
        icon: IconName,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.quick_access_customize.as_mut() {
            state.picker_icon = Some(icon);
            cx.notify();
        }
    }

    fn apply_quick_access_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((key, icon)) = self.quick_access_customize.as_ref().and_then(|state| {
            state
                .picker_icon
                .map(|icon| (state.key.clone(), icon))
        }) else {
            return;
        };
        let display_name = self
            .quick_access_custom
            .get(&key)
            .and_then(|custom| custom.display_name.clone());
        self.set_quick_access_customization_entry(
            &key,
            display_name,
            Some(stored_icon_name(icon)),
        );
        if let Some(state) = self.quick_access_customize.as_mut() {
            state.applied_icon = Some(icon);
            state.picker_open = false;
        }
        self.persist_app_settings(false, cx);
        crate::windows::sync_quick_access_custom(&self.quick_access_custom, cx.entity_id(), cx);
        self.focus_quick_access_name_input(window, cx);
        cx.notify();
    }

    fn reset_quick_access_icon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self
            .quick_access_customize
            .as_ref()
            .map(|state| state.key.clone())
        else {
            return;
        };
        let display_name = self
            .quick_access_custom
            .get(&key)
            .and_then(|custom| custom.display_name.clone());
        self.set_quick_access_customization_entry(&key, display_name, None);
        if let Some(state) = self.quick_access_customize.as_mut() {
            state.applied_icon = None;
            state.picker_icon = None;
            state.picker_open = false;
        }
        self.persist_app_settings(false, cx);
        crate::windows::sync_quick_access_custom(&self.quick_access_custom, cx.entity_id(), cx);
        self.focus_quick_access_name_input(window, cx);
        cx.notify();
    }

    fn reset_quick_access_customization(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((key, original_name, name_input)) =
            self.quick_access_customize.as_ref().map(|state| {
                (
                    state.key.clone(),
                    state.original_name.clone(),
                    state.name_input.clone(),
                )
            })
        else {
            return;
        };
        self.quick_access_custom.remove(&key);
        self.apply_quick_access_custom_names_to_panes();
        if let Some(state) = self.quick_access_customize.as_mut() {
            state.applied_icon = None;
            state.picker_icon = None;
            state.picker_open = false;
        }
        name_input.update(cx, |state, cx| {
            state.set_value(original_name, window, cx);
            state.focus(window, cx);
            let len = state.value().len();
            if len > 0 {
                state.set_selected_range(0..len, cx);
            }
        });
        self.persist_app_settings(false, cx);
        crate::windows::sync_quick_access_custom(&self.quick_access_custom, cx.entity_id(), cx);
        cx.notify();
    }

    pub(crate) fn render_quick_access_customize_backdrop(
        cx: &mut Context<Self>,
    ) -> AnyElement {
        deferred(
            div()
                .id("qa-customize-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_quick_access_customize(window, cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_quick_access_customize(window, cx);
                    }),
                ),
        )
        .with_priority(35)
        .into_any_element()
    }

    pub(crate) fn render_quick_access_customize(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(state) = self.quick_access_customize.as_ref() else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let left_width = if self.workspace.sidebar_expanded() {
            self.sidebar_width
        } else if self.workspace.sidebar_hidden() {
            0.0
        } else {
            SIDEBAR_RAIL_WIDTH
        };
        let anchor = point(px(left_width + 8.0), state.anchor.y);

        let left_panel: AnyElement = if state.picker_open {
            let pending = state.picker_icon;
            let has_applied_icon = state.applied_icon.is_some();
            let row_count =
                (state.filtered_icons.len() + PICKER_COLS - 1) / PICKER_COLS;
            let grid: AnyElement = if row_count == 0 {
                div()
                    .w(px(PICKER_PANEL_WIDTH))
                    .h(px(PICKER_VISIBLE_ROWS as f32 * PICKER_ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.0))
                    .text_color(theme.muted_foreground)
                    .child("No icons found")
                    .into_any_element()
            } else {
                let list = uniform_list(
                    "qa-icon-picker-grid",
                    row_count,
                    cx.processor(
                        move |this, range: std::ops::Range<usize>, _window, cx| {
                            let Some(state) = this.quick_access_customize.as_ref() else {
                                return Vec::new();
                            };
                            let pending = state.picker_icon;
                            let choices = all_icon_choices();
                            let row_data: Vec<Vec<(usize, IconName, String)>> = range
                                .map(|row_ix| {
                                    (0..PICKER_COLS)
                                        .filter_map(|col| {
                                            let ix = row_ix * PICKER_COLS + col;
                                            let &choice_ix = state.filtered_icons.get(ix)?;
                                            let choice = &choices[choice_ix];
                                            Some((choice_ix, choice.name, choice.kebab.clone()))
                                        })
                                        .collect()
                                })
                                .collect();
                            let mut rows = Vec::with_capacity(row_data.len());
                            for entries in row_data {
                                let mut row = h_flex()
                                    .h(px(PICKER_ROW_HEIGHT))
                                    .w(px(PICKER_GRID_WIDTH))
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap(px(PICKER_GAP));
                                for (choice_ix, icon_name, kebab) in entries {
                                    let selected = pending == Some(icon_name);
                                    let icon_color = if selected {
                                        cx.theme().primary_foreground
                                    } else {
                                        cx.theme().popover_foreground
                                    };
                                    let cell = Button::new(("qa-icon-pick", choice_ix))
                                        .p_0()
                                        .tab_stop(false)
                                        .size(px(PICKER_CELL))
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(6.0))
                                        .tooltip(kebab)
                                        .when(selected, |cell| cell.primary())
                                        .when(!selected, |cell| cell.ghost())
                                        .on_click(cx.listener(
                                            move |this, ev: &ClickEvent, window, cx| {
                                                this.select_quick_access_picker_icon(
                                                    icon_name, cx,
                                                );
                                                if ev.click_count() >= 2 {
                                                    this.apply_quick_access_picker(window, cx);
                                                }
                                            },
                                        ))
                                        .child(
                                            Icon::new(icon_name)
                                                .size(px(18.0))
                                                .text_color(icon_color),
                                        );
                                    row = row.child(cell);
                                }
                                rows.push(row.into_any_element());
                            }
                            rows
                        },
                    ),
                )
                .track_scroll(&state.picker_scroll)
                .w(px(PICKER_GRID_WIDTH))
                .h(px(PICKER_VISIBLE_ROWS as f32 * PICKER_ROW_HEIGHT));

                div()
                    .relative()
                    .w(px(PICKER_PANEL_WIDTH))
                    .h(px(PICKER_VISIBLE_ROWS as f32 * PICKER_ROW_HEIGHT))
                    .flex_shrink_0()
                    .child(list)
                    .child(
                        Scrollbar::vertical(&state.picker_scroll)
                            .id("qa-icon-picker-scrollbar"),
                    )
                    .into_any_element()
            };

            v_flex()
                .w(px(PICKER_PANEL_WIDTH))
                .flex_shrink_0()
                .gap(px(6.0))
                .child(
                    Input::new(&state.picker_search)
                        .small()
                        .cleanable(true)
                        .w_full(),
                )
                .child(grid)
                .child(
                    h_flex()
                        .w_full()
                        .h(px(28.0))
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div().when(has_applied_icon, |slot| {
                                slot.child(
                                    Button::new("qa-icon-picker-reset")
                                        .ghost()
                                        .xsmall()
                                        .label("Reset")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.reset_quick_access_icon(window, cx);
                                        })),
                                )
                            }),
                        )
                        .child(
                            h_flex()
                                .gap(px(6.0))
                                .child(
                                    Button::new("qa-icon-picker-select")
                                        .primary()
                                        .small()
                                        .label("Select")
                                        .disabled(pending.is_none())
                                        .on_click(cx.listener(
                                            |this, _, window, cx| {
                                                this.apply_quick_access_picker(window, cx);
                                            },
                                        )),
                                )
                                .child(
                                    Button::new("qa-icon-picker-cancel")
                                        .outline()
                                        .small()
                                        .label("Cancel")
                                        .on_click(cx.listener(
                                            |this, _, window, cx| {
                                                this.cancel_quick_access_icon_picker(
                                                    window, cx,
                                                );
                                            },
                                        )),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            let tile_icon = state.applied_icon.unwrap_or(state.default_icon);
            let group_name = "qa-customize-icon-tile";
            div()
                .id("qa-customize-icon-tile")
                .group(group_name)
                .relative()
                .size(px(ICON_TILE_SIZE))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(10.0))
                .bg(theme.muted)
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_quick_access_icon_picker(window, cx);
                }))
                .child(
                    Icon::new(tile_icon)
                        .size(px(26.0))
                        .text_color(theme.popover_foreground),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .rounded(px(10.0))
                        .bg(gpui_kit::black().opacity(0.45))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.0)
                        .group_hover(group_name, |style| style.opacity(1.0))
                        .child(
                            Icon::new(gpui_kit::assets::IconName::Pencil)
                                .size(px(20.0))
                                .text_color(gpui_kit::white()),
                        ),
                )
                .into_any_element()
        };

        let bubble = h_flex()
            .id("qa-customize-bubble")
            .occlude()
            .items_start()
            .gap(px(12.0))
            .p(px(12.0))
            .w(px(BUBBLE_WIDTH))
            .rounded(px(10.0))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .shadow_lg()
            .child(left_panel)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.0))
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(24.0))
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(theme.muted_foreground)
                                    .child("Display name"),
                            )
                            .when(
                                self.quick_access_custom.contains_key(&state.key),
                                |header| {
                                    header.child(
                                        Button::new("qa-customize-reset-all")
                                            .ghost()
                                            .xsmall()
                                            .label("Reset")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.reset_quick_access_customization(window, cx);
                                            })),
                                    )
                                },
                            ),
                    )
                    .child(
                        Input::new(&state.name_input)
                            .small()
                            .cleanable(true)
                            .w_full(),
                    ),
            );

        deferred(
            anchored()
                .position(anchor)
                .anchor(Anchor::TopLeft)
                .snap_to_window_with_margin(Edges::all(px(8.0)))
                .child(bubble),
        )
        .with_priority(40)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PICKER_COLS, PICKER_VISIBLE_ROWS, all_icon_choices, filter_icon_indices,
        normalize_display_name, pascal_to_kebab, resolve_stored_icon,
    };
    use gpui_kit::assets::IconName;

    #[test]
    fn converts_lucide_names_to_searchable_kebab() {
        assert_eq!(pascal_to_kebab("AArrowDown"), "a-arrow-down");
        assert_eq!(pascal_to_kebab("FolderOpen"), "folder-open");
        assert_eq!(pascal_to_kebab("FileText"), "file-text");
    }

    #[test]
    fn resolves_stored_icons_by_variant_or_kebab_and_ignores_unknown() {
        assert_eq!(resolve_stored_icon("Pencil"), Some(IconName::Pencil));
        assert_eq!(resolve_stored_icon("pencil"), Some(IconName::Pencil));
        assert_eq!(resolve_stored_icon("not-a-real-icon"), None);
        assert_eq!(resolve_stored_icon(""), None);
    }

    #[test]
    fn normalizes_display_name_against_original_folder_name() {
        assert_eq!(normalize_display_name("", "Projects"), None);
        assert_eq!(normalize_display_name("   ", "Projects"), None);
        assert_eq!(normalize_display_name("Projects", "Projects"), None);
        assert_eq!(normalize_display_name("  Projects  ", "Projects"), None);
        assert_eq!(
            normalize_display_name("  Work  ", "Projects"),
            Some("Work".to_string())
        );
    }

    #[test]
    fn filters_icon_catalog_by_tokens_and_compact_names() {
        let all = filter_icon_indices("");
        assert!(all.len() > PICKER_COLS * PICKER_VISIBLE_ROWS);

        let pencil = filter_icon_indices("pencil");
        assert!(pencil
            .iter()
            .any(|&ix| all_icon_choices()[ix].name == IconName::Pencil));

        let arrow_down = filter_icon_indices("arrow down");
        assert!(arrow_down
            .iter()
            .any(|&ix| all_icon_choices()[ix].name == IconName::ArrowDown));

        let compact = filter_icon_indices("arrowdown");
        assert!(compact
            .iter()
            .any(|&ix| all_icon_choices()[ix].name == IconName::ArrowDown));

        let none = filter_icon_indices("zzzzzz-no-such-icon");
        assert!(none.is_empty());
    }
}
