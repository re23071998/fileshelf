//! Right Preview & Properties Panel (Group 2F):
//! Preserves adaptive thumbnail sizing & progressive fallback for media while showing shell
//! icons for non-media files (no text content preview, no action buttons) and matching
//! `rustyfiles`'s exact property items and ordering with `gpui-kit` styling.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use fe_core::{FileEntry, attrs, format_bytes};
use fe_win::{ImageKind, props, sta};
use gpui_kit::component::{ActiveTheme, Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::shell::{ExplorerShell, image_cache_key};

const TAB_STRIP_HEIGHT: f32 = 32.0;

#[derive(Default)]
pub(crate) struct RightPanelState {
    pub(crate) target: Option<PathBuf>,
    pub(crate) media_props: Vec<(&'static str, String)>,
    pub(crate) _load_task: Option<Task<()>>,
}

fn format_unix_ms(ms: i64) -> String {
    if ms <= 0 {
        return "—".to_string();
    }
    DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "—".to_string())
}

/// Skip ComfyUI / machine-generated JSON workflow graphs stored in Title/Comments metadata.
fn media_value_is_machine_graph(value: &str) -> bool {
    let value = value.trim_start();
    if value.starts_with("Workflow:") || value.starts_with("Prompt:") {
        return true;
    }
    value.chars().count() > 200 && value.starts_with('{') && value.ends_with('}')
}

fn item_property_rows(
    entry: &FileEntry,
    media: &[(&'static str, String)],
) -> Vec<(&'static str, String)> {
    let dir = entry.path().parent().map(Path::to_path_buf).unwrap_or_default();
    let mut rows: Vec<(&'static str, String)> = vec![("Type", entry.type_label())];
    if !entry.is_dir() {
        if let Some(bytes) = entry.size_bytes_value() {
            rows.push(("Size", format_bytes(bytes)));
        }
    }
    for (label, value) in media {
        if !media_value_is_machine_graph(value) {
            rows.push((label, value.clone()));
        }
    }
    rows.push(("Modified", entry.modified_label_value().to_string()));
    rows.push(("Created", format_unix_ms(entry.created_ms())));
    rows.push(("Location", dir.to_string_lossy().into_owned()));

    let mut flags = Vec::new();
    if entry.is_hidden() {
        flags.push("Hidden");
    }
    if entry.is_system() {
        flags.push("System");
    }
    if (entry.attrs_value() & attrs::READONLY) != 0 {
        flags.push("Read-only");
    }
    if entry.is_cloud_placeholder() {
        flags.push("Online-only");
    }
    if entry.is_link() {
        flags.push("Link");
    }
    if !flags.is_empty() {
        rows.push(("Attributes", flags.join(", ")));
    }
    rows
}

impl ExplorerShell {
    /// Load `IPropertyStore` metadata for the currently selected file asynchronously
    /// whenever selection or right-panel visibility changes.
    pub(crate) fn refresh_right_panel_metadata(&mut self, cx: &mut Context<Self>) {
        if !self.workspace.right_panel_visible() {
            return;
        }
        let (sel_count, _) = self.selected_summary();
        if sel_count != 1 {
            self.right_panel.target = None;
            self.right_panel.media_props.clear();
            self.right_panel._load_task = None;
            return;
        }
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        let path = entry.path().to_path_buf();
        if self.right_panel.target.as_ref() == Some(&path) {
            return;
        }

        self.right_panel.target = Some(path.clone());
        self.right_panel.media_props.clear();
        self.right_panel._load_task = None;

        if !entry.is_dir() {
            let path_for_props = path.clone();
            let path_check = path;
            self.right_panel._load_task = Some(cx.spawn(async move |this, cx| {
                let (tx, rx) =
                    std::sync::mpsc::sync_channel::<Vec<(&'static str, String)>>(1);
                sta::run_preview(move |_| {
                    let _ = tx.send(props::media_props(&path_for_props));
                });
                let media_props = cx
                    .background_executor()
                    .spawn(async move { rx.recv().unwrap_or_default() })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    if shell.right_panel.target.as_ref() == Some(&path_check) {
                        shell.right_panel.media_props = media_props;
                        cx.notify();
                    }
                });
            }));
        }
    }

    fn render_kv_row(label: &'static str, value: String, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .gap(px(8.0))
            .items_center()
            .child(
                div()
                    .w(px(92.0))
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.0))
                    .text_color(cx.theme().foreground)
                    .truncate()
                    .child(value),
            )
    }

    pub(crate) fn render_right_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (sel_count, sel_bytes) = self.selected_summary();
        let selected = self.selected_entry();
        let width_cell = self.preview_width.clone();

        // Always mounted on the scroll container so preview_width stays accurate across
        // folders, documents, and media without triggering second-frame resize jumps.
        let panel_shell = cx.entity().downgrade();
        let panel_measure_canvas = canvas(
            move |bounds, window, cx| {
                // Subtract outer p(12) * 2 + card p(8) * 2 + card border(1) * 2 = 42px
                let measured: f32 = (f32::from(bounds.size.width) - 42.0).max(120.0);
                if (measured - width_cell.get()).abs() > 1.0 {
                    width_cell.set(measured);
                    let shell = panel_shell.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = shell.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(
                h_flex()
                    .h(px(TAB_STRIP_HEIGHT))
                    .px(px(12.0))
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground)
                            .child("PREVIEW & PROPERTIES"),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(panel_measure_canvas)
                    .child(
                        v_flex()
                            .id("right-panel-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .p(px(12.0))
                            .gap(px(12.0))
                            .child(if sel_count > 1 {
                                let selected_paths = self.selected_paths_in_active_pane();
                                let dir_count = selected_paths.iter().filter(|p| p.is_dir()).count();
                                let file_count = selected_paths.len().saturating_sub(dir_count);
                                v_flex()
                                    .gap(px(10.0))
                                    .child(
                                        v_flex()
                                            .py(px(16.0))
                                            .items_center()
                                            .justify_center()
                                            .gap(px(6.0))
                                            .rounded(px(6.0))
                                            .bg(cx.theme().background)
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .child(
                                                Icon::new(IconName::Folder)
                                                    .size(px(28.0))
                                                    .text_color(cx.theme().muted_foreground),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(cx.theme().foreground)
                                                    .child(format!("{sel_count} items selected")),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .gap(px(6.0))
                                            .child(Self::render_kv_row(
                                                "Total size",
                                                format_bytes(sel_bytes),
                                                cx,
                                            ))
                                            .when(file_count > 0, |c| {
                                                c.child(Self::render_kv_row(
                                                    "Files",
                                                    file_count.to_string(),
                                                    cx,
                                                ))
                                            })
                                            .when(dir_count > 0, |c| {
                                                c.child(Self::render_kv_row(
                                                    "Folders",
                                                    dir_count.to_string(),
                                                    cx,
                                                ))
                                            }),
                                    )
                                    .into_any_element()
                            } else if let Some(entry) = selected {
                                let entry_path = entry.path().to_path_buf();
                                let is_media = fe_win::is_image_ext(entry.extension())
                                    || fe_win::is_video_ext(entry.extension());
                                let thumb_req = if is_media { 384 } else { 256 };
                                let (preview_key, preview_kind) =
                                    image_cache_key(entry, thumb_req, is_media);
                                let preview_img = match self.icon_cache.get(&preview_key) {
                                    Some(cached) => cached.clone(),
                                    None => {
                                        if is_media {
                                            self.best_cached_thumb(entry.path())
                                        } else {
                                            self.icon_pool.request(
                                                preview_key,
                                                entry_path.clone(),
                                                thumb_req,
                                                preview_kind,
                                            );
                                            None
                                        }
                                    }
                                };

                                // Keep our adaptive thumbnail sizing logic (9:16–21:9 clamp) + progressive fallback.
                                let preview_box = if is_media && preview_kind == ImageKind::Thumbnail
                                {
                                    let avail_w = self.preview_width.get().max(120.0);
                                    let raw_aspect = preview_img
                                        .as_ref()
                                        .map(|im| {
                                            let s = im.size(0);
                                            (s.width.0 as f32).max(1.0)
                                                / (s.height.0 as f32).max(1.0)
                                        })
                                        .or_else(|| {
                                            self.photo_aspects
                                                .get(entry.path())
                                                .copied()
                                                .filter(|a| a.is_finite() && *a > 0.0)
                                        })
                                        .unwrap_or(16.0 / 9.0);
                                    let aspect = raw_aspect.clamp(9.0 / 16.0, 21.0 / 9.0);
                                    let img_h = (avail_w / aspect).max(96.0);
                                    v_flex()
                                        .w_full()
                                        .flex_shrink_0()
                                        .p(px(8.0))
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(6.0))
                                        .bg(cx.theme().background)
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .child(
                                            div()
                                                .w_full()
                                                .h(px(img_h))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(if let Some(render_img) = preview_img {
                                                    img(render_img)
                                                        .size_full()
                                                        .object_fit(ObjectFit::Contain)
                                                        .into_any_element()
                                                } else {
                                                    Icon::new(IconName::File)
                                                        .size(px(36.0))
                                                        .text_color(cx.theme().muted_foreground)
                                                        .into_any_element()
                                                }),
                                        )
                                } else {
                                    v_flex()
                                        .h(px(148.0))
                                        .w_full()
                                        .flex_shrink_0()
                                        .p(px(8.0))
                                        .items_center()
                                        .justify_center()
                                        .rounded(px(6.0))
                                        .bg(cx.theme().background)
                                        .border_1()
                                        .border_color(cx.theme().border)
                                        .child(if let Some(render_img) = preview_img {
                                            img(render_img)
                                                .max_w_full()
                                                .max_h(px(132.0))
                                                .object_fit(ObjectFit::Contain)
                                                .into_any_element()
                                        } else {
                                            Icon::new(if entry.is_dir() {
                                                IconName::Folder
                                            } else {
                                                IconName::File
                                            })
                                            .size(px(36.0))
                                            .text_color(cx.theme().muted_foreground)
                                            .into_any_element()
                                        })
                                };

                                let media_props: &[(&'static str, String)] =
                                    if self.right_panel.target.as_ref() == Some(&entry_path) {
                                        self.right_panel.media_props.as_slice()
                                    } else {
                                        &[]
                                    };

                                let rows = item_property_rows(entry, media_props);

                                v_flex()
                                    .flex_shrink_0()
                                    .gap(px(10.0))
                                    .child(preview_box)
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(entry.name().to_string()),
                                    )
                                    .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .gap(px(6.0))
                                            .children(rows.into_iter().map(|(k, v)| {
                                                Self::render_kv_row(k, v, cx)
                                            })),
                                    )
                                    .into_any_element()
                            } else {
                                v_flex()
                                    .py(px(32.0))
                                    .items_center()
                                    .justify_center()
                                    .gap(px(8.0))
                                    .child(
                                        Icon::new(IconName::PanelRight)
                                            .size(px(28.0))
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(cx.theme().muted_foreground)
                                            .child("Select an item to preview"),
                                    )
                                    .into_any_element()
                            }),
                    ),
            )
    }
}
