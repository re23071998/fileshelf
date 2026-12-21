//! Right Preview & Properties Panel (Group 2F):
//! Preserves adaptive thumbnail sizing & progressive fallback for media while showing shell
//! icons for non-media files (no text content preview, no action buttons) and matching
//! Windows 11 File Explorer's Details pane ordering, labels, and alignment.

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local};
use fe_core::{FileEntry, VirtualLocation, format_bytes};
use fe_win::{ImageKind, props, sta};
use gpui_kit::component::{ActiveTheme, Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::shell::{ExplorerShell, image_cache_key};

const TAB_STRIP_HEIGHT: f32 = 32.0;

#[derive(Default)]
pub(crate) struct RightPanelState {
    pub(crate) target: Option<PathBuf>,
    pub(crate) media_props: Vec<(String, String)>,
    pub(crate) dir_modified: Option<String>,
    pub(crate) _load_task: Option<Task<()>>,
}

fn format_item_count(count: usize) -> String {
    if count == 1 {
        "1 item".to_string()
    } else {
        format!("{count} items")
    }
}

/// Skip ComfyUI / machine-generated JSON workflow graphs stored in Title/Comments metadata.
fn media_value_is_machine_graph(value: &str) -> bool {
    let value = value.trim_start();
    if value.starts_with("Workflow:") || value.starts_with("Prompt:") {
        return true;
    }
    value.chars().count() > 200 && value.starts_with('{') && value.ends_with('}')
}

fn item_property_rows(entry: &FileEntry, media: &[(String, String)]) -> Vec<(String, String)> {
    let dir = entry.path().parent().map(Path::to_path_buf).unwrap_or_default();
    let mut rows: Vec<(String, String)> = vec![("Type".to_string(), entry.type_label())];
    if !entry.is_dir() {
        if let Some(bytes) = entry.size_bytes_value() {
            rows.push(("Size".to_string(), format_bytes(bytes)));
        }
    }
    rows.push(("File location".to_string(), dir.to_string_lossy().into_owned()));
    rows.push((
        "Date modified".to_string(),
        entry.modified_label_value().to_string(),
    ));
    for (label, value) in media {
        if !media_value_is_machine_graph(value) {
            rows.push((label.clone(), value.clone()));
        }
    }
    rows
}

impl ExplorerShell {
    /// Load `IPropertyStore` metadata for the currently selected item (or the current folder
    /// when nothing is selected) asynchronously whenever selection, folder, or panel visibility changes.
    pub(crate) fn refresh_right_panel_metadata(&mut self, cx: &mut Context<Self>) {
        if !self.workspace.right_panel_visible() {
            return;
        }
        let (sel_count, _) = self.selected_summary();
        if sel_count > 1 {
            self.right_panel.target = None;
            self.right_panel.media_props.clear();
            self.right_panel.dir_modified = None;
            self.right_panel._load_task = None;
            return;
        }
        let (path, is_dir) = if sel_count == 1 {
            let Some(entry) = self.selected_entry().cloned() else {
                return;
            };
            (entry.path().to_path_buf(), entry.is_dir())
        } else {
            (self.active_dir(), true)
        };
        if self.right_panel.target.as_ref() == Some(&path) {
            return;
        }

        self.right_panel.target = Some(path.clone());
        self.right_panel.media_props.clear();
        self.right_panel.dir_modified = None;
        self.right_panel._load_task = None;

        if VirtualLocation::from_path(&path).is_some()
            || crate::archive_view::split(&path).is_some()
        {
            return;
        }

        let path_for_props = path.clone();
        let path_check = path;
        self.right_panel._load_task = Some(cx.spawn(async move |this, cx| {
            let (tx, rx) =
                std::sync::mpsc::sync_channel::<(Vec<(String, String)>, Option<String>)>(1);
            sta::run_preview(move |_| {
                let props = props::media_props(&path_for_props);
                let dir_modified = if is_dir {
                    std::fs::metadata(&path_for_props)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .map(|st| {
                            DateTime::<Local>::from(st)
                                .format("%Y-%m-%d %H:%M")
                                .to_string()
                        })
                } else {
                    None
                };
                let _ = tx.send((props, dir_modified));
            });
            let (media_props, dir_modified) = cx
                .background_executor()
                .spawn(async move { rx.recv().unwrap_or_default() })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.right_panel.target.as_ref() == Some(&path_check) {
                    shell.right_panel.media_props = media_props;
                    shell.right_panel.dir_modified = dir_modified;
                    cx.notify();
                }
            });
        }));
    }

    fn render_kv_row(
        label: impl Into<SharedString>,
        value: impl Into<SharedString>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .w_full()
            .justify_between()
            .gap(px(12.0))
            .items_center()
            .child(
                div()
                    .max_w(relative(0.46))
                    .flex_shrink_0()
                    .text_size(px(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .child(label.into()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.0))
                    .text_color(cx.theme().foreground)
                    .text_right()
                    .truncate()
                    .child(value.into()),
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
                // Subtract outer p(12) * 2 + card border(1) * 2 = 26px
                let outer_w: f32 = f32::from(bounds.size.width);
                let measured: f32 = (outer_w - 26.0).max(120.0);
                if (measured - width_cell.get()).abs() > 1.0 {
                    width_cell.set(measured);
                    let shell = panel_shell.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = shell.update(cx, |s, cx| {
                            s.right_panel_width = outer_w.clamp(
                                fe_core::MIN_RIGHT_PANEL_WIDTH,
                                fe_core::MAX_RIGHT_PANEL_WIDTH,
                            );
                            s.persist_app_settings(true, cx);
                            cx.notify();
                        });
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
                                let is_audio = fe_win::is_audio_ext(entry.extension());
                                let is_media = fe_win::is_image_ext(entry.extension())
                                    || fe_win::is_video_ext(entry.extension())
                                    || is_audio;
                                let thumb_req = if is_media { 384 } else { 256 };
                                let (preview_key, preview_kind) =
                                    image_cache_key(entry, thumb_req, is_media || entry.is_dir());
                                let (preview_img, preview_loading) =
                                    match self.icon_cache.get(&preview_key) {
                                        Some(cached) => (cached.clone(), false),
                                        None => {
                                            if is_media {
                                                let best = self.best_cached_thumb(entry.path());
                                                let loading = best.is_none();
                                                (best, loading)
                                            } else {
                                                self.icon_pool.request(
                                                    preview_key.clone(),
                                                    entry_path.clone(),
                                                    thumb_req,
                                                    preview_kind,
                                                );
                                                (None, true)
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
                                        .unwrap_or(if is_audio { 1.0 } else { 16.0 / 9.0 });
                                    let aspect = raw_aspect.clamp(9.0 / 16.0, 21.0 / 9.0);
                                    let img_h = (avail_w / aspect).max(96.0);
                                    v_flex()
                                        .w_full()
                                        .flex_shrink_0()
                                        .items_center()
                                        .justify_center()
                                        .overflow_hidden()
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
                                                        .rounded(px(5.0))
                                                        .into_any_element()
                                                } else if preview_loading {
                                                    svg()
                                                        .path("icons/fe-spinner.svg")
                                                        .size(px(28.0))
                                                        .text_color(cx.theme().muted_foreground)
                                                        .with_animation(
                                                            ElementId::Name(
                                                                format!(
                                                                    "spin-preview-{}",
                                                                    entry_path.to_string_lossy()
                                                                )
                                                                .into(),
                                                            ),
                                                            Animation::new(Duration::from_millis(
                                                                1000,
                                                            ))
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

                                let media_props: &[(String, String)] =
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
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(cx.theme().foreground)
                                                    .child("Details"),
                                            )
                                            .children(rows.into_iter().map(|(k, v)| {
                                                Self::render_kv_row(k, v, cx)
                                            })),
                                    )
                                    .into_any_element()
                            } else {
                                let dir = self.active_dir();
                                let pane_id = self.workspace.active_pane_id();
                                let listing = self.listings.get(&pane_id);
                                let item_count = listing
                                    .filter(|l| !l.loading)
                                    .map(|l| l.entries.len());

                                let (folder_name, preview_img, rows) =
                                    if let Some(virt) = VirtualLocation::from_path(&dir) {
                                        let mut rows = vec![(
                                            "Type".to_string(),
                                            "System folder".to_string(),
                                        )];
                                        if virt != VirtualLocation::Home {
                                            if let Some(count) = item_count {
                                                rows.push((
                                                    "Items".to_string(),
                                                    format_item_count(count),
                                                ));
                                            }
                                        }
                                        (virt.label().to_string(), None, rows)
                                    } else if let Some((archive_path, inner)) =
                                        crate::archive_view::split(&dir)
                                    {
                                        let inner_empty = inner.as_os_str().is_empty();
                                        let name = if inner_empty {
                                            archive_path
                                                .file_name()
                                                .map(|n| n.to_string_lossy().into_owned())
                                                .unwrap_or_else(|| {
                                                    archive_path.to_string_lossy().into_owned()
                                                })
                                        } else {
                                            inner
                                                .file_name()
                                                .map(|n| n.to_string_lossy().into_owned())
                                                .unwrap_or_else(|| {
                                                    inner.to_string_lossy().into_owned()
                                                })
                                        };
                                        let type_label = if inner_empty {
                                            "Archive"
                                        } else {
                                            "Archive folder"
                                        };
                                        let mut rows =
                                            vec![("Type".to_string(), type_label.to_string())];
                                        if let Some(count) = item_count {
                                            rows.push((
                                                "Items".to_string(),
                                                format_item_count(count),
                                            ));
                                        }
                                        if let Some(parent) = dir.parent() {
                                            if !parent.as_os_str().is_empty() {
                                                rows.push((
                                                    "File location".to_string(),
                                                    parent.to_string_lossy().into_owned(),
                                                ));
                                            }
                                        }
                                        let preview_img = if inner_empty {
                                            let key = format!(
                                                "path:{}@256",
                                                archive_path.to_string_lossy()
                                            );
                                            match self.icon_cache.get(&key) {
                                                Some(cached) => cached.clone(),
                                                None => {
                                                    self.icon_pool.request(
                                                        key,
                                                        archive_path,
                                                        256,
                                                        ImageKind::Icon,
                                                    );
                                                    None
                                                }
                                            }
                                        } else {
                                            None
                                        };
                                        (name, preview_img, rows)
                                    } else {
                                        let is_drive_root = dir.parent().is_none();
                                        let name = fe_win::label_if_known(&dir)
                                            .map(|s| s.to_string())
                                            .or_else(|| {
                                                dir.file_name()
                                                    .map(|n| n.to_string_lossy().into_owned())
                                            })
                                            .unwrap_or_else(|| dir.to_string_lossy().into_owned());
                                        let (key, kind) = if is_drive_root {
                                            (
                                                format!("dir:{}@256", dir.to_string_lossy()),
                                                ImageKind::Icon,
                                            )
                                        } else {
                                            (
                                                format!("dirthumb:{}@256", dir.to_string_lossy()),
                                                ImageKind::Thumbnail,
                                            )
                                        };
                                        let preview_img = match self.icon_cache.get(&key) {
                                            Some(cached) => cached.clone(),
                                            None => {
                                                self.icon_pool.request(
                                                    key,
                                                    dir.clone(),
                                                    256,
                                                    kind,
                                                );
                                                None
                                            }
                                        };
                                        let type_label = if is_drive_root {
                                            "Local Disk"
                                        } else {
                                            "File folder"
                                        };
                                        let mut rows =
                                            vec![("Type".to_string(), type_label.to_string())];
                                        if let Some(count) = item_count {
                                            rows.push((
                                                "Items".to_string(),
                                                format_item_count(count),
                                            ));
                                        }
                                        if let Some(parent) = dir.parent() {
                                            if !parent.as_os_str().is_empty() {
                                                rows.push((
                                                    "File location".to_string(),
                                                    parent.to_string_lossy().into_owned(),
                                                ));
                                            }
                                        }
                                        if self.right_panel.target.as_ref() == Some(&dir) {
                                            if let Some(modified) =
                                                self.right_panel.dir_modified.as_ref()
                                            {
                                                rows.push((
                                                    "Date modified".to_string(),
                                                    modified.clone(),
                                                ));
                                            }
                                            for (k, v) in &self.right_panel.media_props {
                                                if !media_value_is_machine_graph(v) {
                                                    rows.push((k.clone(), v.clone()));
                                                }
                                            }
                                        }
                                        (name, preview_img, rows)
                                    };

                                let preview_box = v_flex()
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
                                        Icon::new(IconName::Folder)
                                            .size(px(36.0))
                                            .text_color(cx.theme().muted_foreground)
                                            .into_any_element()
                                    });

                                v_flex()
                                    .flex_shrink_0()
                                    .gap(px(10.0))
                                    .child(preview_box)
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(folder_name),
                                    )
                                    .child(div().w_full().h(px(1.0)).bg(cx.theme().border))
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(cx.theme().foreground)
                                                    .child("Details"),
                                            )
                                            .children(rows.into_iter().map(|(k, v)| {
                                                Self::render_kv_row(k, v, cx)
                                            })),
                                    )
                                    .into_any_element()
                            }),
                    ),
            )
    }
}
