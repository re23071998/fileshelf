use std::path::{Path, PathBuf};
use std::sync::Arc;

use fe_core::{
    FileEntry, HomeViewMode, HomeWidget, HomeWidgetId, HomeWidgetSource, PaneId, SortField,
    SortOrder, format_bytes, sort_entries,
};
use fe_win::ImageKind;
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::{
    ActiveTheme, Icon, Sizable as _, WindowExt,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::dnd::{
    DraggedItems, can_drop_into_dir, can_drop_paths_into_dir, drop_target_style,
};
use crate::shell::{ExplorerShell, image_cache_key};

const GRID_GAP: f32 = 12.0;
const GRID_CELL_H: f32 = 128.0;
const CARD_HEADER_H: f32 = 34.0;
const CARD_BODY_PAD_X: f32 = 10.0;
const CARD_BODY_MIN_PAD_Y: f32 = 8.0;
const TILE_H: f32 = 64.0;
const LARGE_TILE_H: f32 = 144.0;
const TILE_GAP: f32 = 6.0;
const DETAIL_ROW_H: f32 = 28.0;
const DETAIL_ROW_GAP: f32 = 2.0;
const SMALL_ROW_H: f32 = DETAIL_ROW_H;
const SMALL_ROW_GAP: f32 = DETAIL_ROW_GAP;
const DRIVE_ROW_H: f32 = 58.0;
const DRIVE_ROW_GAP: f32 = 6.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HomeResizeAxis {
    Horizontal,
    Vertical,
    Both,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct HomeWidgetResizeDrag {
    pub(crate) widget_id: HomeWidgetId,
    pub(crate) axis: HomeResizeAxis,
    pub(crate) start_pos: Point<Pixels>,
    pub(crate) start_col_span: u8,
    pub(crate) start_row_span: u8,
    pub(crate) cell_w: f32,
    pub(crate) cell_h: f32,
    pub(crate) gap: f32,
    pub(crate) max_cols: u8,
}

#[derive(Clone, Debug)]
pub(crate) struct DraggedHomeWidget {
    pub(crate) id: HomeWidgetId,
    pub(crate) title: String,
}

struct HomeWidgetDragPreview {
    title: String,
}

impl Render for HomeWidgetDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().primary)
            .shadow_md()
            .text_size(px(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(cx.theme().popover_foreground)
            .child(self.title.clone())
    }
}

fn widget_source_icon(source: &HomeWidgetSource) -> AssetIcon {
    match source {
        HomeWidgetSource::QuickAccess => AssetIcon::Pin,
        HomeWidgetSource::ThisPc => AssetIcon::HardDrive,
        HomeWidgetSource::Favorites => AssetIcon::Star,
        HomeWidgetSource::Recent => AssetIcon::Clock,
        HomeWidgetSource::Frequent => AssetIcon::CalendarClock,
        HomeWidgetSource::Folder(_) => AssetIcon::Folder,
    }
}

/// Compute `(columns, tile_width)` that evenly fill `card_w` with `CARD_BODY_PAD_X` on both sides
/// and `TILE_GAP` between tiles.
fn dynamic_grid_cols(card_w: f32, min_tile_w: f32) -> (usize, f32) {
    let inner_w = (card_w - CARD_BODY_PAD_X * 2.0 - 2.0).max(min_tile_w);
    let cols = ((inner_w + TILE_GAP) / (min_tile_w + TILE_GAP))
        .floor()
        .max(1.0) as usize;
    let tile_w = ((inner_w - TILE_GAP * (cols.saturating_sub(1)) as f32) / cols as f32).floor();
    (cols, tile_w)
}

/// Compute `(visible_rows, dynamic_pad_y)` so an exact integer number of rows fits inside `body_h`
/// with equal top and bottom padding and zero partial row cutoff.
fn dynamic_vertical_fit(body_h: f32, row_h: f32, row_gap: f32) -> (usize, f32) {
    let usable = (body_h - CARD_BODY_MIN_PAD_Y * 2.0).max(row_h);
    let visible = ((usable + row_gap) / (row_h + row_gap)).floor().max(1.0) as usize;
    let content_h = visible as f32 * row_h + (visible.saturating_sub(1)) as f32 * row_gap;
    let pad_y = ((body_h - content_h) * 0.5).max(CARD_BODY_MIN_PAD_Y).floor();
    (visible, pad_y)
}

/// Wrap a card's visible row slice with dynamic vertical padding, rigid 1-row wheel scrolling,
/// and a subtle proportional scroll indicator when overflow exists.
fn wrap_rigid_body(
    id: ElementId,
    widget_id: HomeWidgetId,
    body_h: f32,
    pad_y: f32,
    scroll_row: usize,
    visible_rows: usize,
    total_rows: usize,
    content: AnyElement,
    cx: &mut Context<ExplorerShell>,
) -> AnyElement {
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let has_overflow = max_scroll > 0;

    div()
        .id(id)
        .relative()
        .size_full()
        .overflow_hidden()
        .px(px(CARD_BODY_PAD_X))
        .py(px(pad_y))
        .when(has_overflow, |el| {
            el.on_scroll(cx.listener(move |this, ev: &ScrollEvent, _, cx| {
                let dy: f32 = match ev.delta {
                    ScrollDelta::Lines(delta) => delta.y,
                    ScrollDelta::Pixels(delta) => f32::from(delta.y),
                };
                if dy.abs() < 0.01 {
                    return;
                }
                let cur = this
                    .home_widget_scroll
                    .get(&widget_id)
                    .copied()
                    .unwrap_or(0)
                    .min(max_scroll);
                let next = if dy < 0.0 {
                    (cur + 1).min(max_scroll)
                } else {
                    cur.saturating_sub(1)
                };
                if next != cur {
                    cx.stop_propagation();
                    this.home_widget_scroll.insert(widget_id, next);
                    cx.notify();
                }
            }))
        })
        .child(content)
        .when(has_overflow, |el| {
            let track_h = (body_h - pad_y * 2.0).max(20.0);
            let thumb_h = (track_h * (visible_rows as f32 / total_rows as f32)).clamp(16.0, track_h);
            let progress = scroll_row as f32 / max_scroll as f32;
            let thumb_top = pad_y + (track_h - thumb_h) * progress;
            el.child(
                div()
                    .absolute()
                    .right(px(3.0))
                    .top(px(thumb_top))
                    .w(px(3.0))
                    .h(px(thumb_h))
                    .rounded_full()
                    .bg(cx.theme().muted_foreground.opacity(0.35)),
            )
        })
        .into_any_element()
}

impl ExplorerShell {
    fn cached_shell_icon(&mut self, path: &Path, req_px: u32) -> Option<Arc<RenderImage>> {
        let key = format!("home-shell:{}@{req_px}", path.to_string_lossy());
        match self.icon_cache.get(&key) {
            Some(img) => img.clone(),
            None => {
                self.icon_pool
                    .request(key, path.to_path_buf(), req_px, ImageKind::Icon);
                None
            }
        }
    }

    pub(crate) fn update_home_widget_resize(
        &mut self,
        pos: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.home_resize else {
            return;
        };
        let step_x = (drag.cell_w + drag.gap).max(1.0);
        let step_y = (drag.cell_h + drag.gap).max(1.0);
        let new_col = match drag.axis {
            HomeResizeAxis::Horizontal | HomeResizeAxis::Both => {
                let dx_cells = (f32::from(pos.x - drag.start_pos.x) / step_x).round() as i32;
                (drag.start_col_span as i32 + dx_cells).clamp(1, drag.max_cols as i32) as u8
            }
            HomeResizeAxis::Vertical => drag.start_col_span,
        };
        let new_row = match drag.axis {
            HomeResizeAxis::Vertical | HomeResizeAxis::Both => {
                let dy_cells = (f32::from(pos.y - drag.start_pos.y) / step_y).round() as i32;
                (drag.start_row_span as i32 + dy_cells).clamp(1, 4) as u8
            }
            HomeResizeAxis::Horizontal => drag.start_row_span,
        };
        if self
            .home_layout
            .resize_widget(drag.widget_id, new_col, new_row)
        {
            cx.notify();
        }
    }

    pub(crate) fn finish_home_widget_resize(&mut self, cx: &mut Context<Self>) {
        if self.home_resize.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn add_home_widget(&mut self, source: HomeWidgetSource, cx: &mut Context<Self>) {
        self.home_layout.add_widget(source.clone());
        self.ensure_home_widget_loaded(&source, cx);
        cx.notify();
    }

    pub(crate) fn prompt_add_home_folder_widget(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let default_path = fe_win::known::profile_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| r"C:\".to_string());
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(r"C:\path\to\folder");
            state.set_value(default_path, window, cx);
            state
        });
        let shell = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let input_add = input.clone();
            let shell_add = shell.clone();
            dialog
                .title("Add folder widget")
                .child(
                    v_flex()
                        .gap_2()
                        .w_full()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Enter a folder path to pin as a live Home widget:"),
                        )
                        .child(Input::new(&input)),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("home-add-folder-confirm")
                                .primary()
                                .label("Add")
                                .on_click(move |_, window, cx| {
                                    let raw = input_add.read(cx).value().trim().to_string();
                                    window.close_dialog(cx);
                                    window.refresh();
                                    let path = PathBuf::from(&raw);
                                    if path.is_dir() {
                                        let _ = shell_add.update(cx, |s, cx| {
                                            s.add_home_widget(HomeWidgetSource::Folder(path), cx);
                                        });
                                    }
                                }),
                        )
                        .child(
                            Button::new("home-add-folder-cancel")
                                .outline()
                                .label("Cancel")
                                .on_click(|_, window, cx| {
                                    window.close_dialog(cx);
                                    window.refresh();
                                }),
                        ),
                )
        });
    }

    pub(crate) fn render_home_view(
        &mut self,
        pane_id: PaneId,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.ensure_all_home_widgets_loaded(cx);

        let pane_w = self
            .pane_widths
            .get(&pane_id)
            .map(|c| c.get())
            .unwrap_or(1024.0);
        let inner_w = (pane_w - 32.0).max(260.0);
        let cols: usize = if inner_w >= 680.0 { 4 } else { 2 };
        let cell_w = ((inner_w - GRID_GAP * (cols - 1) as f32) / cols as f32).max(120.0);

        let (placed, total_rows) = self.home_layout.pack(cols);
        let grid_h = if total_rows == 0 {
            160.0
        } else {
            total_rows as f32 * GRID_CELL_H
                + (total_rows.saturating_sub(1)) as f32 * GRID_GAP
                + GRID_GAP
        };

        let editing = self.home_editing;
        let shell_for_menu = cx.entity().downgrade();

        let mut grid_children: Vec<AnyElement> = Vec::with_capacity(placed.len() * 3);
        for p in placed {
            let Some(widget) = self.home_layout.widgets().get(p.index).cloned() else {
                continue;
            };
            let widget_id = widget.id;
            let col_span = widget.col_span;
            let row_span = widget.row_span;
            let left = p.col as f32 * (cell_w + GRID_GAP);
            let top = p.row as f32 * (GRID_CELL_H + GRID_GAP);
            let w = p.col_span as f32 * cell_w + (p.col_span.saturating_sub(1)) as f32 * GRID_GAP;
            let h = p.row_span as f32 * GRID_CELL_H
                + (p.row_span.saturating_sub(1)) as f32 * GRID_GAP;

            grid_children.push(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(w))
                    .h(px(h))
                    .child(self.render_home_widget_card(
                        pane_id,
                        &widget,
                        w,
                        h,
                        cell_w,
                        cols as u8,
                        cx,
                    ))
                    .into_any_element(),
            );

            if editing {
                let right_active = self.home_resize.is_some_and(|r| {
                    r.widget_id == widget_id && r.axis == HomeResizeAxis::Horizontal
                });
                grid_children.push(
                    div()
                        .id(ElementId::Name(
                            format!("home-gap-h-{}-{}", pane_id.0, widget_id.0).into(),
                        ))
                        .absolute()
                        .left(px(left + w))
                        .top(px(top))
                        .w(px(GRID_GAP))
                        .h(px(h))
                        .cursor_col_resize()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.home_resize = Some(HomeWidgetResizeDrag {
                                    widget_id,
                                    axis: HomeResizeAxis::Horizontal,
                                    start_pos: ev.position,
                                    start_col_span: col_span,
                                    start_row_span: row_span,
                                    cell_w,
                                    cell_h: GRID_CELL_H,
                                    gap: GRID_GAP,
                                    max_cols: cols as u8,
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .w(px(3.0))
                                .h(px(if right_active { 44.0 } else { 28.0 }))
                                .rounded_full()
                                .bg(if right_active {
                                    cx.theme().primary
                                } else {
                                    cx.theme().muted_foreground.opacity(0.4)
                                }),
                        )
                        .into_any_element(),
                );

                let bottom_active = self.home_resize.is_some_and(|r| {
                    r.widget_id == widget_id && r.axis == HomeResizeAxis::Vertical
                });
                grid_children.push(
                    div()
                        .id(ElementId::Name(
                            format!("home-gap-v-{}-{}", pane_id.0, widget_id.0).into(),
                        ))
                        .absolute()
                        .left(px(left))
                        .top(px(top + h))
                        .w(px(w))
                        .h(px(GRID_GAP))
                        .cursor_row_resize()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.home_resize = Some(HomeWidgetResizeDrag {
                                    widget_id,
                                    axis: HomeResizeAxis::Vertical,
                                    start_pos: ev.position,
                                    start_col_span: col_span,
                                    start_row_span: row_span,
                                    cell_w,
                                    cell_h: GRID_CELL_H,
                                    gap: GRID_GAP,
                                    max_cols: cols as u8,
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .h(px(3.0))
                                .w(px(if bottom_active { 44.0 } else { 28.0 }))
                                .rounded_full()
                                .bg(if bottom_active {
                                    cx.theme().primary
                                } else {
                                    cx.theme().muted_foreground.opacity(0.4)
                                }),
                        )
                        .into_any_element(),
                );
            }
        }

        let header = h_flex()
            .w_full()
            .px(px(16.0))
            .pt(px(12.0))
            .pb(px(8.0))
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child("Home"),
                    )
                    .when(editing, |row| {
                        row.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(cx.theme().muted_foreground)
                                .child("Drag headers to reorder, drag handles between or at corners to resize, or drop folders here"),
                        )
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .when(editing, |row| {
                        let s_menu = shell_for_menu.clone();
                        row.child(
                            Button::new(ElementId::Name(
                                format!("home-add-widget-{}", pane_id.0).into(),
                            ))
                            .outline()
                            .xsmall()
                            .label("Add widget")
                            .icon(Icon::new(AssetIcon::Plus).size(px(13.0)))
                            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                                let s_qa = s_menu.clone();
                                let s_pc = s_menu.clone();
                                let s_fav = s_menu.clone();
                                let s_rec = s_menu.clone();
                                let s_freq = s_menu.clone();
                                let s_folder = s_menu.clone();
                                let s_reset = s_menu.clone();

                                menu.min_w(px(190.0))
                                    .item(
                                        PopupMenuItem::new("Quick Access")
                                            .icon(Icon::new(AssetIcon::Pin).size(px(14.0)))
                                            .on_click(move |_, _, cx| {
                                                let _ = s_qa.update(cx, |s, cx| {
                                                    s.add_home_widget(
                                                        HomeWidgetSource::QuickAccess,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("This PC")
                                            .icon(Icon::new(AssetIcon::HardDrive).size(px(14.0)))
                                            .on_click(move |_, _, cx| {
                                                let _ = s_pc.update(cx, |s, cx| {
                                                    s.add_home_widget(HomeWidgetSource::ThisPc, cx);
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("Favorites")
                                            .icon(Icon::new(AssetIcon::Star).size(px(14.0)))
                                            .on_click(move |_, _, cx| {
                                                let _ = s_fav.update(cx, |s, cx| {
                                                    s.add_home_widget(
                                                        HomeWidgetSource::Favorites,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("Recent")
                                            .icon(Icon::new(AssetIcon::Clock).size(px(14.0)))
                                            .on_click(move |_, _, cx| {
                                                let _ = s_rec.update(cx, |s, cx| {
                                                    s.add_home_widget(HomeWidgetSource::Recent, cx);
                                                });
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("Frequent")
                                            .icon(
                                                Icon::new(AssetIcon::CalendarClock).size(px(14.0)),
                                            )
                                            .on_click(move |_, _, cx| {
                                                let _ = s_freq.update(cx, |s, cx| {
                                                    s.add_home_widget(
                                                        HomeWidgetSource::Frequent,
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new("Folder…")
                                            .icon(Icon::new(AssetIcon::FolderPlus).size(px(14.0)))
                                            .on_click(move |_, window, cx| {
                                                let _ = s_folder.update(cx, |s, cx| {
                                                    s.prompt_add_home_folder_widget(window, cx);
                                                });
                                            }),
                                    )
                                    .separator()
                                    .item(
                                        PopupMenuItem::new("Reset default layout")
                                            .icon(Icon::new(AssetIcon::RefreshCw).size(px(14.0)))
                                            .on_click(move |_, _, cx| {
                                                let _ = s_reset.update(cx, |s, cx| {
                                                    s.home_layout = fe_core::HomeLayout::default();
                                                    s.home_widget_scroll.clear();
                                                    s.ensure_all_home_widgets_loaded(cx);
                                                    cx.notify();
                                                });
                                            }),
                                    )
                            }),
                        )
                    })
                    .child(if editing {
                        Button::new(ElementId::Name(
                            format!("home-customize-done-{}", pane_id.0).into(),
                        ))
                        .primary()
                        .xsmall()
                        .label("Done")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.home_editing = false;
                            this.home_resize = None;
                            cx.notify();
                        }))
                        .into_any_element()
                    } else {
                        Button::new(ElementId::Name(
                            format!("home-customize-toggle-{}", pane_id.0).into(),
                        ))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(AssetIcon::SlidersHorizontal).size(px(13.0)))
                        .label("Customize")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.home_editing = true;
                            cx.notify();
                        }))
                        .into_any_element()
                    }),
            );

        v_flex()
            .id(ElementId::Name(format!("home-scroll-{}", pane_id.0).into()))
            .size_full()
            .overflow_y_scroll()
            .when(editing, |el| {
                el.drag_over::<DraggedItems>(|style, dragged, _, cx| {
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
                .on_drop::<DraggedItems>(cx.listener(|this, dragged: &DraggedItems, _, cx| {
                    cx.stop_propagation();
                    for path in &dragged.paths {
                        if path.is_dir() {
                            this.add_home_widget(HomeWidgetSource::Folder(path.clone()), cx);
                        }
                    }
                }))
                .on_drop::<ExternalPaths>(cx.listener(|this, external: &ExternalPaths, _, cx| {
                    cx.stop_propagation();
                    for path in external.paths() {
                        if path.is_dir() {
                            this.add_home_widget(HomeWidgetSource::Folder(path.clone()), cx);
                        }
                    }
                }))
            })
            .child(header)
            .child(
                div().w_full().px(px(16.0)).pb(px(16.0)).child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(grid_h))
                        .children(grid_children)
                        .when(self.home_layout.widgets().is_empty(), |el| {
                            el.flex().items_center().justify_center().child(
                                div()
                                    .text_size(px(13.0))
                                    .text_color(cx.theme().muted_foreground)
                                    .child("No widgets yet. Select Customize → Add widget to build your Home."),
                            )
                        }),
                ),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_home_widget_card(
        &mut self,
        pane_id: PaneId,
        widget: &HomeWidget,
        card_w: f32,
        card_h: f32,
        cell_w: f32,
        max_cols: u8,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editing = self.home_editing;
        let widget_id = widget.id;
        let title = widget.source.title();
        let icon = widget_source_icon(&widget.source);
        let open_path = widget.source.open_path();
        let view_mode = widget.view_mode;
        let sort_field = widget.sort_field;
        let sort_order = widget.sort_order;
        let col_span = widget.col_span;
        let row_span = widget.row_span;
        let supports_sort = !matches!(
            widget.source,
            HomeWidgetSource::QuickAccess | HomeWidgetSource::ThisPc
        );
        let body_h = (card_h - CARD_HEADER_H - 2.0).max(40.0);
        let shell_weak = cx.entity().downgrade();

        let body = match &widget.source {
            HomeWidgetSource::QuickAccess => {
                self.render_home_quick_access_body(pane_id, widget_id, view_mode, card_w, body_h, cx)
            }
            HomeWidgetSource::ThisPc => {
                self.render_home_this_pc_body(pane_id, widget_id, view_mode, card_w, body_h, cx)
            }
            HomeWidgetSource::Favorites
            | HomeWidgetSource::Recent
            | HomeWidgetSource::Frequent
            | HomeWidgetSource::Folder(_) => {
                self.render_home_entries_body(pane_id, widget, view_mode, card_w, body_h, cx)
            }
        };

        let open_for_menu = open_path.clone();
        let more_btn = Button::new(ElementId::Name(
            format!("home-widget-more-{}-{}", pane_id.0, widget_id.0).into(),
        ))
        .ghost()
        .xsmall()
        .compact()
        .min_w(px(22.0))
        .size(px(22.0))
        .p_0()
        .px_0()
        .rounded(px(4.0))
        .child(
            Icon::new(AssetIcon::Ellipsis)
                .size(px(14.0))
                .text_color(cx.theme().muted_foreground),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            let s_details = shell_weak.clone();
            let s_small = shell_weak.clone();
            let s_icons = shell_weak.clone();
            let s_large = shell_weak.clone();
            let s_open = shell_weak.clone();
            let open_p = open_for_menu.clone();

            menu = menu
                .min_w(px(180.0))
                .item(
                    PopupMenuItem::new("Details")
                        .checked(view_mode == HomeViewMode::Details)
                        .on_click(move |_, _, cx| {
                            let _ = s_details.update(cx, |s, cx| {
                                if let Some(w) = s.home_layout.widget_mut(widget_id) {
                                    w.view_mode = HomeViewMode::Details;
                                    s.home_widget_scroll.insert(widget_id, 0);
                                    cx.notify();
                                }
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Small icons")
                        .checked(view_mode == HomeViewMode::SmallIcons)
                        .on_click(move |_, _, cx| {
                            let _ = s_small.update(cx, |s, cx| {
                                if let Some(w) = s.home_layout.widget_mut(widget_id) {
                                    w.view_mode = HomeViewMode::SmallIcons;
                                    s.home_widget_scroll.insert(widget_id, 0);
                                    cx.notify();
                                }
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Medium icons")
                        .checked(view_mode == HomeViewMode::Icons)
                        .on_click(move |_, _, cx| {
                            let _ = s_icons.update(cx, |s, cx| {
                                if let Some(w) = s.home_layout.widget_mut(widget_id) {
                                    w.view_mode = HomeViewMode::Icons;
                                    s.home_widget_scroll.insert(widget_id, 0);
                                    cx.notify();
                                }
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Large icons")
                        .checked(view_mode == HomeViewMode::LargeIcons)
                        .on_click(move |_, _, cx| {
                            let _ = s_large.update(cx, |s, cx| {
                                if let Some(w) = s.home_layout.widget_mut(widget_id) {
                                    w.view_mode = HomeViewMode::LargeIcons;
                                    s.home_widget_scroll.insert(widget_id, 0);
                                    cx.notify();
                                }
                            });
                        }),
                );

            if supports_sort {
                let fields = [
                    ("Sort by name", SortField::Name),
                    ("Sort by modified", SortField::Modified),
                    ("Sort by size", SortField::Size),
                    ("Sort by type", SortField::Type),
                ];
                menu = menu.separator();
                for (label, field) in fields {
                    let s_f = shell_weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(sort_field == field)
                            .on_click(move |_, _, cx| {
                                let _ = s_f.update(cx, |s, cx| {
                                    if let Some(w) = s.home_layout.widget_mut(widget_id) {
                                        w.sort_field = field;
                                        s.home_widget_scroll.insert(widget_id, 0);
                                        cx.notify();
                                    }
                                });
                            }),
                    );
                }
                let s_asc = shell_weak.clone();
                let s_desc = shell_weak.clone();
                menu = menu
                    .separator()
                    .item(
                        PopupMenuItem::new("Ascending")
                            .checked(sort_order == SortOrder::Asc)
                            .on_click(move |_, _, cx| {
                                let _ = s_asc.update(cx, |s, cx| {
                                    if let Some(w) = s.home_layout.widget_mut(widget_id) {
                                        w.sort_order = SortOrder::Asc;
                                        s.home_widget_scroll.insert(widget_id, 0);
                                        cx.notify();
                                    }
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Descending")
                            .checked(sort_order == SortOrder::Desc)
                            .on_click(move |_, _, cx| {
                                let _ = s_desc.update(cx, |s, cx| {
                                    if let Some(w) = s.home_layout.widget_mut(widget_id) {
                                        w.sort_order = SortOrder::Desc;
                                        s.home_widget_scroll.insert(widget_id, 0);
                                        cx.notify();
                                    }
                                });
                            }),
                    );
            }

            if let Some(p) = open_p {
                menu = menu.separator().item(
                    PopupMenuItem::new("Open")
                        .icon(Icon::new(AssetIcon::FolderOpen).size(px(14.0)))
                        .on_click(move |_, window, cx| {
                            let p = p.clone();
                            let _ = s_open.update(cx, |s, cx| {
                                s.navigate_pane(pane_id, p, window, cx);
                            });
                        }),
                );
            }
            menu
        });

        let header = h_flex()
            .id(ElementId::Name(
                format!("home-widget-header-{}-{}", pane_id.0, widget_id.0).into(),
            ))
            .h(px(CARD_HEADER_H))
            .w_full()
            .px(px(12.0))
            .gap(px(6.0))
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().sidebar_border)
            .when(editing, |el| {
                let drag_title = title.clone();
                el.cursor_grab().on_drag(
                    DraggedHomeWidget {
                        id: widget_id,
                        title: drag_title,
                    },
                    |drag, _, _, cx| {
                        cx.new(|_| HomeWidgetDragPreview {
                            title: drag.title.clone(),
                        })
                    },
                )
            })
            .child(
                h_flex()
                    .id(ElementId::Name(
                        format!("home-widget-title-{}-{}", pane_id.0, widget_id.0).into(),
                    ))
                    .min_w_0()
                    .flex_1()
                    .gap(px(6.0))
                    .items_center()
                    .when(!editing && open_path.is_some(), |el| {
                        let target = open_path.clone().unwrap();
                        el.cursor_pointer()
                            .hover(|s| s.text_color(cx.theme().primary))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.navigate_pane(pane_id, target.clone(), window, cx);
                            }))
                    })
                    .child(
                        Icon::new(icon)
                            .size(px(14.0))
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(2.0))
                    .flex_shrink_0()
                    .child(more_btn)
                    .when(editing, |row| {
                        row.child(
                            Button::new(ElementId::Name(
                                format!("home-widget-remove-{}-{}", pane_id.0, widget_id.0).into(),
                            ))
                            .ghost()
                            .xsmall()
                            .compact()
                            .min_w(px(22.0))
                            .size(px(22.0))
                            .p_0()
                            .px_0()
                            .rounded(px(4.0))
                            .child(
                                Icon::new(AssetIcon::Close)
                                    .size(px(13.0))
                                    .text_color(cx.theme().muted_foreground),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.home_layout.remove_widget(widget_id);
                                this.home_widget_scroll.remove(&widget_id);
                                cx.notify();
                            })),
                        )
                    }),
            );

        v_flex()
            .id(ElementId::Name(
                format!("home-widget-card-{}-{}", pane_id.0, widget_id.0).into(),
            ))
            .relative()
            .size_full()
            .rounded(px(8.0))
            .bg(cx.theme().background)
            .border_1()
            .border_color(if editing {
                cx.theme().primary.opacity(0.45)
            } else {
                cx.theme().sidebar_border
            })
            .overflow_hidden()
            .when(editing, |card| {
                card.drag_over::<DraggedHomeWidget>(move |style, dragged, _, cx| {
                    if dragged.id != widget_id {
                        style.border_2().border_color(cx.theme().primary)
                    } else {
                        style
                    }
                })
                .on_drop::<DraggedHomeWidget>(cx.listener(
                    move |this, dragged: &DraggedHomeWidget, _, cx| {
                        cx.stop_propagation();
                        if this.home_layout.reorder_widget(dragged.id, widget_id) {
                            cx.notify();
                        }
                    },
                ))
            })
            .child(header)
            .child(div().flex_1().min_h_0().w_full().child(body))
            .when(editing, |card| {
                card.child(
                    div()
                        .id(ElementId::Name(
                            format!("home-widget-resize-{}-{}", pane_id.0, widget_id.0).into(),
                        ))
                        .absolute()
                        .right(px(2.0))
                        .bottom(px(2.0))
                        .size(px(16.0))
                        .cursor_nwse_resize()
                        .flex()
                        .items_end()
                        .justify_end()
                        .p(px(3.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                this.home_resize = Some(HomeWidgetResizeDrag {
                                    widget_id,
                                    axis: HomeResizeAxis::Both,
                                    start_pos: ev.position,
                                    start_col_span: col_span,
                                    start_row_span: row_span,
                                    cell_w,
                                    cell_h: GRID_CELL_H,
                                    gap: GRID_GAP,
                                    max_cols,
                                });
                                cx.notify();
                            }),
                        )
                        .child(
                            div()
                                .size(px(8.0))
                                .border_r_2()
                                .border_b_2()
                                .rounded_br(px(3.0))
                                .border_color(cx.theme().muted_foreground),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_home_quick_access_body(
        &mut self,
        pane_id: PaneId,
        widget_id: HomeWidgetId,
        view_mode: HomeViewMode,
        card_w: f32,
        body_h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.quick_access.is_empty() {
            return div()
                .p(px(12.0))
                .text_size(px(12.0))
                .text_color(cx.theme().muted_foreground)
                .child("No Quick Access items")
                .into_any_element();
        }

        let qa_items = self.quick_access.clone();
        let body_id = ElementId::Name(
            format!("home-widget-body-{}-{}", pane_id.0, widget_id.0).into(),
        );

        if view_mode == HomeViewMode::SmallIcons {
            let (cols, col_w) = dynamic_grid_cols(card_w, 148.0);
            let total_rows = qa_items.len().div_ceil(cols);
            let (visible_rows, pad_y) = dynamic_vertical_fit(body_h, SMALL_ROW_H, SMALL_ROW_GAP);
            let max_scroll = total_rows.saturating_sub(visible_rows);
            let scroll_row = self
                .home_widget_scroll
                .get(&widget_id)
                .copied()
                .unwrap_or(0)
                .min(max_scroll);

            let start_ix = scroll_row * cols;
            let end_ix = ((scroll_row + visible_rows) * cols).min(qa_items.len());
            let mut row_els = Vec::with_capacity(visible_rows);
            for chunk_start in (start_ix..end_ix).step_by(cols) {
                let chunk_end = (chunk_start + cols).min(end_ix);
                let mut cells = Vec::with_capacity(cols);
                for ix in chunk_start..chunk_end {
                    let item = &qa_items[ix];
                    let path = item.path().to_path_buf();
                    let name = self.quick_access_display_name(item);
                    let cached = self.cached_shell_icon(&path, 24);
                    let icon_el: AnyElement = if let Some(img) = cached {
                        gpui_kit::img(img)
                            .size(px(18.0))
                            .object_fit(ObjectFit::Contain)
                            .into_any_element()
                    } else {
                        Icon::new(Self::quick_access_icon(item))
                            .size(px(16.0))
                            .text_color(cx.theme().muted_foreground)
                            .into_any_element()
                    };
                    cells.push(
                        h_flex()
                            .id(ElementId::Name(
                                format!("home-qa-small-{}-{}-{ix}", pane_id.0, widget_id.0).into(),
                            ))
                            .w(px(col_w))
                            .h(px(SMALL_ROW_H))
                            .px(px(8.0))
                            .gap(px(8.0))
                            .rounded(px(5.0))
                            .items_center()
                            .text_size(px(12.0))
                            .hover(|s| s.bg(cx.theme().list_hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.navigate_pane(pane_id, path.clone(), window, cx);
                            }))
                            .child(icon_el)
                            .child(div().min_w_0().truncate().child(name)),
                    );
                }
                row_els.push(h_flex().w_full().gap(px(TILE_GAP)).children(cells));
            }
            let content = v_flex()
                .w_full()
                .gap(px(SMALL_ROW_GAP))
                .children(row_els)
                .into_any_element();
            return wrap_rigid_body(
                body_id,
                widget_id,
                body_h,
                pad_y,
                scroll_row,
                visible_rows,
                total_rows,
                content,
                cx,
            );
        }

        if matches!(view_mode, HomeViewMode::Icons | HomeViewMode::LargeIcons) {
            let is_large = view_mode == HomeViewMode::LargeIcons;
            let (min_tile_w, tile_h, img_sz, fallback_sz, req_px, text_sz) = if is_large {
                (136.0, LARGE_TILE_H, 96.0, 56.0, 128u32, 12.0)
            } else {
                (88.0, TILE_H, 36.0, 26.0, 64u32, 11.5)
            };
            let (cols, tile_w) = dynamic_grid_cols(card_w, min_tile_w);
            let total_rows = qa_items.len().div_ceil(cols);
            let (visible_rows, pad_y) = dynamic_vertical_fit(body_h, tile_h, TILE_GAP);
            let max_scroll = total_rows.saturating_sub(visible_rows);
            let scroll_row = self
                .home_widget_scroll
                .get(&widget_id)
                .copied()
                .unwrap_or(0)
                .min(max_scroll);

            let start_ix = scroll_row * cols;
            let end_ix = ((scroll_row + visible_rows) * cols).min(qa_items.len());
            let mut row_els = Vec::with_capacity(visible_rows);
            for chunk_start in (start_ix..end_ix).step_by(cols) {
                let chunk_end = (chunk_start + cols).min(end_ix);
                let mut tiles = Vec::with_capacity(cols);
                for ix in chunk_start..chunk_end {
                    let item = &qa_items[ix];
                    let path = item.path().to_path_buf();
                    let name = self.quick_access_display_name(item);
                    let cached = self.cached_shell_icon(&path, req_px);
                    let icon_el: AnyElement = if let Some(img) = cached {
                        gpui_kit::img(img)
                            .size(px(img_sz))
                            .object_fit(ObjectFit::Contain)
                            .into_any_element()
                    } else {
                        Icon::new(Self::quick_access_icon(item))
                            .size(px(fallback_sz))
                            .text_color(cx.theme().muted_foreground)
                            .into_any_element()
                    };
                    tiles.push(
                        v_flex()
                            .id(ElementId::Name(
                                format!("home-qa-tile-{}-{}-{ix}", pane_id.0, widget_id.0).into(),
                            ))
                            .w(px(tile_w))
                            .h(px(tile_h))
                            .px(px(6.0))
                            .gap(px(if is_large { 6.0 } else { 4.0 }))
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .hover(|s| s.bg(cx.theme().list_hover))
                            .drag_over::<DraggedItems>({
                                let dest = path.clone();
                                move |style, dragged, window, cx| {
                                    if can_drop_into_dir(dragged, &dest, window.modifiers()) {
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
                                let dest = path.clone();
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
                                this.navigate_pane(pane_id, path.clone(), window, cx);
                            }))
                            .child(icon_el)
                            .child(
                                div()
                                    .w_full()
                                    .text_center()
                                    .truncate()
                                    .text_size(px(text_sz))
                                    .child(name),
                            ),
                    );
                }
                row_els.push(h_flex().w_full().gap(px(TILE_GAP)).children(tiles));
            }

            let content = v_flex()
                .w_full()
                .gap(px(TILE_GAP))
                .children(row_els)
                .into_any_element();
            return wrap_rigid_body(
                body_id,
                widget_id,
                body_h,
                pad_y,
                scroll_row,
                visible_rows,
                total_rows,
                content,
                cx,
            );
        }

        let total_rows = qa_items.len();
        let (visible_rows, pad_y) = dynamic_vertical_fit(body_h, DETAIL_ROW_H, DETAIL_ROW_GAP);
        let max_scroll = total_rows.saturating_sub(visible_rows);
        let scroll_row = self
            .home_widget_scroll
            .get(&widget_id)
            .copied()
            .unwrap_or(0)
            .min(max_scroll);
        let end_ix = (scroll_row + visible_rows).min(total_rows);

        let mut rows = Vec::with_capacity(end_ix - scroll_row);
        for ix in scroll_row..end_ix {
            let item = &qa_items[ix];
            let path = item.path().to_path_buf();
            let name = self.quick_access_display_name(item);
            let cached = self.cached_shell_icon(&path, 24);
            let icon_el: AnyElement = if let Some(img) = cached {
                gpui_kit::img(img)
                    .size(px(18.0))
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            } else {
                Icon::new(Self::quick_access_icon(item))
                    .size(px(16.0))
                    .text_color(cx.theme().muted_foreground)
                    .into_any_element()
            };

            rows.push(
                h_flex()
                    .id(ElementId::Name(
                        format!("home-qa-row-{}-{}-{ix}", pane_id.0, widget_id.0).into(),
                    ))
                    .h(px(DETAIL_ROW_H))
                    .px(px(8.0))
                    .gap(px(8.0))
                    .rounded(px(5.0))
                    .items_center()
                    .text_size(px(12.0))
                    .hover(|s| s.bg(cx.theme().list_hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.navigate_pane(pane_id, path.clone(), window, cx);
                    }))
                    .child(icon_el)
                    .child(div().min_w_0().truncate().child(name)),
            );
        }
        let content = v_flex()
            .w_full()
            .gap(px(DETAIL_ROW_GAP))
            .children(rows)
            .into_any_element();
        wrap_rigid_body(
            body_id,
            widget_id,
            body_h,
            pad_y,
            scroll_row,
            visible_rows,
            total_rows,
            content,
            cx,
        )
    }

    fn render_home_this_pc_body(
        &mut self,
        pane_id: PaneId,
        widget_id: HomeWidgetId,
        view_mode: HomeViewMode,
        card_w: f32,
        body_h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.drives.is_empty() {
            return div()
                .p(px(12.0))
                .text_size(px(12.0))
                .text_color(cx.theme().muted_foreground)
                .child("No drives detected")
                .into_any_element();
        }

        let drives = self.drives.clone();
        let body_id = ElementId::Name(
            format!("home-widget-body-{}-{}", pane_id.0, widget_id.0).into(),
        );

        if view_mode == HomeViewMode::SmallIcons {
            let (cols, col_w) = dynamic_grid_cols(card_w, 148.0);
            let total_rows = drives.len().div_ceil(cols);
            let (visible_rows, pad_y) = dynamic_vertical_fit(body_h, SMALL_ROW_H, SMALL_ROW_GAP);
            let max_scroll = total_rows.saturating_sub(visible_rows);
            let scroll_row = self
                .home_widget_scroll
                .get(&widget_id)
                .copied()
                .unwrap_or(0)
                .min(max_scroll);

            let start_ix = scroll_row * cols;
            let end_ix = ((scroll_row + visible_rows) * cols).min(drives.len());
            let mut row_els = Vec::with_capacity(visible_rows);
            for chunk_start in (start_ix..end_ix).step_by(cols) {
                let chunk_end = (chunk_start + cols).min(end_ix);
                let mut cells = Vec::with_capacity(cols);
                for ix in chunk_start..chunk_end {
                    let drive = &drives[ix];
                    let root = drive.root().to_path_buf();
                    let cached = self.cached_shell_icon(&root, 24);
                    let icon_el: AnyElement = if let Some(img) = cached {
                        gpui_kit::img(img)
                            .size(px(18.0))
                            .object_fit(ObjectFit::Contain)
                            .into_any_element()
                    } else {
                        Icon::new(AssetIcon::HardDrive)
                            .size(px(16.0))
                            .text_color(cx.theme().muted_foreground)
                            .into_any_element()
                    };
                    cells.push(
                        h_flex()
                            .id(ElementId::Name(
                                format!("home-drive-small-{}-{}-{ix}", pane_id.0, widget_id.0)
                                    .into(),
                            ))
                            .w(px(col_w))
                            .h(px(SMALL_ROW_H))
                            .px(px(8.0))
                            .gap(px(8.0))
                            .rounded(px(5.0))
                            .items_center()
                            .text_size(px(12.0))
                            .hover(|s| s.bg(cx.theme().list_hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.navigate_pane(pane_id, root.clone(), window, cx);
                            }))
                            .child(icon_el)
                            .child(div().min_w_0().truncate().child(drive.display_name())),
                    );
                }
                row_els.push(h_flex().w_full().gap(px(TILE_GAP)).children(cells));
            }
            let content = v_flex()
                .w_full()
                .gap(px(SMALL_ROW_GAP))
                .children(row_els)
                .into_any_element();
            return wrap_rigid_body(
                body_id,
                widget_id,
                body_h,
                pad_y,
                scroll_row,
                visible_rows,
                total_rows,
                content,
                cx,
            );
        }

        let is_icons_mode = matches!(view_mode, HomeViewMode::Icons | HomeViewMode::LargeIcons);
        let (cols, tile_w) = if is_icons_mode {
            dynamic_grid_cols(card_w, 168.0)
        } else {
            (1, card_w)
        };
        let total_rows = drives.len().div_ceil(cols);
        let (visible_rows, pad_y) = dynamic_vertical_fit(body_h, DRIVE_ROW_H, DRIVE_ROW_GAP);
        let max_scroll = total_rows.saturating_sub(visible_rows);
        let scroll_row = self
            .home_widget_scroll
            .get(&widget_id)
            .copied()
            .unwrap_or(0)
            .min(max_scroll);

        let start_ix = scroll_row * cols;
        let end_ix = ((scroll_row + visible_rows) * cols).min(drives.len());
        let mut row_els = Vec::with_capacity(visible_rows);

        for chunk_start in (start_ix..end_ix).step_by(cols) {
            let chunk_end = (chunk_start + cols).min(end_ix);
            let mut cards = Vec::with_capacity(cols);
            for ix in chunk_start..chunk_end {
                let drive = &drives[ix];
                let root = drive.root().to_path_buf();
                let total = drive.total_bytes();
                let free = drive.free_bytes();
                let used_ratio = if total > 0 {
                    ((total.saturating_sub(free)) as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let bar_color = if used_ratio >= 0.95 {
                    cx.theme().danger
                } else if used_ratio >= 0.85 {
                    cx.theme().warning
                } else {
                    cx.theme().primary
                };
                let subtitle = if total > 0 {
                    format!("{} free of {}", format_bytes(free), format_bytes(total))
                } else {
                    "Removable / Unready".to_string()
                };
                let cached = self.cached_shell_icon(&root, 32);
                let icon_el: AnyElement = if let Some(img) = cached {
                    gpui_kit::img(img)
                        .size(px(18.0))
                        .object_fit(ObjectFit::Contain)
                        .into_any_element()
                } else {
                    Icon::new(AssetIcon::HardDrive)
                        .size(px(16.0))
                        .text_color(cx.theme().muted_foreground)
                        .into_any_element()
                };

                cards.push(
                    v_flex()
                        .id(ElementId::Name(
                            format!("home-drive-{}-{}-{ix}", pane_id.0, widget_id.0).into(),
                        ))
                        .when(is_icons_mode, |el| el.w(px(tile_w)))
                        .when(!is_icons_mode, |el| el.w_full())
                        .h(px(DRIVE_ROW_H))
                        .px(px(10.0))
                        .justify_center()
                        .gap(px(5.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(cx.theme().list_hover))
                        .drag_over::<DraggedItems>({
                            let dest = root.clone();
                            move |style, dragged, window, cx| {
                                if can_drop_into_dir(dragged, &dest, window.modifiers()) {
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
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.navigate_pane(pane_id, root.clone(), window, cx);
                        }))
                        .child(
                            h_flex()
                                .w_full()
                                .gap(px(8.0))
                                .items_center()
                                .child(icon_el)
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(drive.display_name()),
                                ),
                        )
                        .when(total > 0, |card| {
                            card.child(
                                div()
                                    .w_full()
                                    .h(px(4.0))
                                    .rounded_full()
                                    .bg(cx.theme().muted)
                                    .overflow_hidden()
                                    .child(div().h_full().w(relative(used_ratio)).bg(bar_color)),
                            )
                        })
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(subtitle),
                        ),
                );
            }
            if is_icons_mode {
                row_els.push(h_flex().w_full().gap(px(TILE_GAP)).children(cards).into_any_element());
            } else {
                for card in cards {
                    row_els.push(card.into_any_element());
                }
            }
        }

        let content = v_flex()
            .w_full()
            .gap(px(DRIVE_ROW_GAP))
            .children(row_els)
            .into_any_element();
        wrap_rigid_body(
            body_id,
            widget_id,
            body_h,
            pad_y,
            scroll_row,
            visible_rows,
            total_rows,
            content,
            cx,
        )
    }

    fn render_home_entries_body(
        &mut self,
        pane_id: PaneId,
        widget: &HomeWidget,
        view_mode: HomeViewMode,
        card_w: f32,
        body_h: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(key_path) = widget.source.open_path() else {
            return div().into_any_element();
        };
        if self.home_widget_loading.contains(&key_path)
            && !self.home_widget_entries.contains_key(&key_path)
        {
            return div()
                .p(px(12.0))
                .text_size(px(12.0))
                .text_color(cx.theme().muted_foreground)
                .child("Loading…")
                .into_any_element();
        }
        let mut entries: Vec<FileEntry> = self
            .home_widget_entries
            .get(&key_path)
            .cloned()
            .unwrap_or_default();
        if entries.is_empty() {
            return div()
                .p(px(12.0))
                .text_size(px(12.0))
                .text_color(cx.theme().muted_foreground)
                .child("No items")
                .into_any_element();
        }

        if !matches!(
            widget.source,
            HomeWidgetSource::Recent | HomeWidgetSource::Frequent
        ) {
            sort_entries(&mut entries, widget.sort_field, widget.sort_order);
        }
        let show_extensions = crate::settings::global_view_settings(cx).show_extensions;
        let widget_id = widget.id;
        let body_id = ElementId::Name(
            format!("home-widget-body-{}-{}", pane_id.0, widget_id.0).into(),
        );

        if view_mode == HomeViewMode::SmallIcons {
            let (cols, col_w) = dynamic_grid_cols(card_w, 148.0);
            let total_rows = entries.len().div_ceil(cols);
            let (visible_rows, pad_y) = dynamic_vertical_fit(body_h, SMALL_ROW_H, SMALL_ROW_GAP);
            let max_scroll = total_rows.saturating_sub(visible_rows);
            let scroll_row = self
                .home_widget_scroll
                .get(&widget_id)
                .copied()
                .unwrap_or(0)
                .min(max_scroll);

            let start_ix = scroll_row * cols;
            let end_ix = ((scroll_row + visible_rows) * cols).min(entries.len());
            let mut row_els = Vec::with_capacity(visible_rows);
            for chunk_start in (start_ix..end_ix).step_by(cols) {
                let chunk_end = (chunk_start + cols).min(end_ix);
                let mut cells = Vec::with_capacity(cols);
                for ix in chunk_start..chunk_end {
                    let entry = &entries[ix];
                    let path = entry.path().to_path_buf();
                    let is_dir = entry.is_dir();
                    let label = entry.display_name(show_extensions).to_string();
                    let (cache_key, img_kind) = image_cache_key(entry, 24, false);
                    let cached = match self.icon_cache.get(&cache_key) {
                        Some(img) => img.clone(),
                        None => {
                            self.icon_cache.insert(cache_key.clone(), None);
                            self.icon_pool
                                .request(cache_key, path.clone(), 24, img_kind);
                            None
                        }
                    };
                    let icon_el: AnyElement = if let Some(img) = cached {
                        gpui_kit::img(img)
                            .size(px(18.0))
                            .object_fit(ObjectFit::Contain)
                            .into_any_element()
                    } else {
                        Icon::new(if is_dir {
                            AssetIcon::Folder
                        } else {
                            AssetIcon::File
                        })
                        .size(px(16.0))
                        .text_color(cx.theme().muted_foreground)
                        .into_any_element()
                    };

                    cells.push(
                        h_flex()
                            .id(ElementId::Name(
                                format!("home-small-{}-{}-{ix}", pane_id.0, widget_id.0).into(),
                            ))
                            .w(px(col_w))
                            .h(px(SMALL_ROW_H))
                            .px(px(8.0))
                            .gap(px(8.0))
                            .rounded(px(5.0))
                            .items_center()
                            .text_size(px(12.0))
                            .hover(|s| s.bg(cx.theme().list_hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_item(pane_id, path.clone(), is_dir, window, cx);
                            }))
                            .child(icon_el)
                            .child(div().min_w_0().truncate().child(label)),
                    );
                }
                row_els.push(h_flex().w_full().gap(px(TILE_GAP)).children(cells));
            }

            let content = v_flex()
                .w_full()
                .gap(px(SMALL_ROW_GAP))
                .children(row_els)
                .into_any_element();
            return wrap_rigid_body(
                body_id,
                widget_id,
                body_h,
                pad_y,
                scroll_row,
                visible_rows,
                total_rows,
                content,
                cx,
            );
        }

        if matches!(view_mode, HomeViewMode::Icons | HomeViewMode::LargeIcons) {
            let is_large = view_mode == HomeViewMode::LargeIcons;
            let (min_tile_w, tile_h, img_sz, fallback_sz, req_px, text_sz) = if is_large {
                (136.0, LARGE_TILE_H, 96.0, 56.0, 128u32, 12.0)
            } else {
                (88.0, TILE_H, 36.0, 26.0, 64u32, 11.5)
            };
            let (cols, tile_w) = dynamic_grid_cols(card_w, min_tile_w);
            let total_rows = entries.len().div_ceil(cols);
            let (visible_rows, pad_y) = dynamic_vertical_fit(body_h, tile_h, TILE_GAP);
            let max_scroll = total_rows.saturating_sub(visible_rows);
            let scroll_row = self
                .home_widget_scroll
                .get(&widget_id)
                .copied()
                .unwrap_or(0)
                .min(max_scroll);

            let start_ix = scroll_row * cols;
            let end_ix = ((scroll_row + visible_rows) * cols).min(entries.len());
            let mut row_els = Vec::with_capacity(visible_rows);

            for chunk_start in (start_ix..end_ix).step_by(cols) {
                let chunk_end = (chunk_start + cols).min(end_ix);
                let mut tiles = Vec::with_capacity(cols);
                for ix in chunk_start..chunk_end {
                    let entry = &entries[ix];
                    let path = entry.path().to_path_buf();
                    let is_dir = entry.is_dir();
                    let label = entry.display_name(show_extensions).to_string();
                    let (cache_key, img_kind) = image_cache_key(entry, req_px, true);
                    let cached = match self.icon_cache.get(&cache_key) {
                        Some(img) => img.clone(),
                        None => {
                            self.icon_cache.insert(cache_key.clone(), None);
                            self.icon_pool
                                .request(cache_key, path.clone(), req_px, img_kind);
                            None
                        }
                    };
                    let icon_el: AnyElement = if let Some(img) = cached {
                        gpui_kit::img(img)
                            .size(px(img_sz))
                            .object_fit(ObjectFit::Contain)
                            .into_any_element()
                    } else {
                        Icon::new(if is_dir {
                            AssetIcon::Folder
                        } else {
                            AssetIcon::File
                        })
                        .size(px(fallback_sz))
                        .text_color(cx.theme().muted_foreground)
                        .into_any_element()
                    };

                    tiles.push(
                        v_flex()
                            .id(ElementId::Name(
                                format!("home-tile-{}-{}-{ix}", pane_id.0, widget_id.0).into(),
                            ))
                            .w(px(tile_w))
                            .h(px(tile_h))
                            .px(px(6.0))
                            .gap(px(if is_large { 6.0 } else { 4.0 }))
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .hover(|s| s.bg(cx.theme().list_hover))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_item(pane_id, path.clone(), is_dir, window, cx);
                            }))
                            .child(icon_el)
                            .child(
                                div()
                                    .w_full()
                                    .text_center()
                                    .truncate()
                                    .text_size(px(text_sz))
                                    .child(label),
                            ),
                    );
                }
                row_els.push(h_flex().w_full().gap(px(TILE_GAP)).children(tiles));
            }

            let content = v_flex()
                .w_full()
                .gap(px(TILE_GAP))
                .children(row_els)
                .into_any_element();
            return wrap_rigid_body(
                body_id,
                widget_id,
                body_h,
                pad_y,
                scroll_row,
                visible_rows,
                total_rows,
                content,
                cx,
            );
        }

        let total_rows = entries.len();
        let (visible_rows, pad_y) = dynamic_vertical_fit(body_h, DETAIL_ROW_H, DETAIL_ROW_GAP);
        let max_scroll = total_rows.saturating_sub(visible_rows);
        let scroll_row = self
            .home_widget_scroll
            .get(&widget_id)
            .copied()
            .unwrap_or(0)
            .min(max_scroll);
        let end_ix = (scroll_row + visible_rows).min(total_rows);

        let mut rows = Vec::with_capacity(end_ix - scroll_row);
        for ix in scroll_row..end_ix {
            let entry = &entries[ix];
            let path = entry.path().to_path_buf();
            let is_dir = entry.is_dir();
            let label = entry.display_name(show_extensions).to_string();
            let meta = if !entry.modified_label_value().is_empty() {
                entry.modified_label_value().to_string()
            } else {
                String::new()
            };
            let (cache_key, img_kind) = image_cache_key(entry, 24, false);
            let cached = match self.icon_cache.get(&cache_key) {
                Some(img) => img.clone(),
                None => {
                    self.icon_cache.insert(cache_key.clone(), None);
                    self.icon_pool
                        .request(cache_key, path.clone(), 24, img_kind);
                    None
                }
            };
            let icon_el: AnyElement = if let Some(img) = cached {
                gpui_kit::img(img)
                    .size(px(18.0))
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
            } else {
                Icon::new(if is_dir {
                    AssetIcon::Folder
                } else {
                    AssetIcon::File
                })
                .size(px(16.0))
                .text_color(cx.theme().muted_foreground)
                .into_any_element()
            };

            rows.push(
                h_flex()
                    .id(ElementId::Name(
                        format!("home-row-{}-{}-{ix}", pane_id.0, widget_id.0).into(),
                    ))
                    .h(px(DETAIL_ROW_H))
                    .px(px(8.0))
                    .gap(px(8.0))
                    .rounded(px(5.0))
                    .items_center()
                    .text_size(px(12.0))
                    .hover(|s| s.bg(cx.theme().list_hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_item(pane_id, path.clone(), is_dir, window, cx);
                    }))
                    .child(icon_el)
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when(!meta.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.0))
                                .text_color(cx.theme().muted_foreground)
                                .child(meta),
                        )
                    }),
            );
        }

        let content = v_flex()
            .w_full()
            .gap(px(DETAIL_ROW_GAP))
            .children(rows)
            .into_any_element();
        wrap_rigid_body(
            body_id,
            widget_id,
            body_h,
            pad_y,
            scroll_row,
            visible_rows,
            total_rows,
            content,
            cx,
        )
    }
}
