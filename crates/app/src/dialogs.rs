//! `gpui-kit`-styled confirmation, conflict, input, and error dialogs for file operations.
//! Button order follows Microsoft WinUI 3 ContentDialog guidance:
//! Primary (affirmative) on the left, Secondary in the middle, Cancel/Close on the right.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use fe_core::{
    FolderTreeNode, build_folder_tree, count_tree_folders, format_bytes, format_folder_tree_spec,
    is_folder_structure_spec, parse_folder_spec, rename_tree_node, validate_filename,
};
use fe_win::{FileOpError, FileOpErrorAction, FileOpErrorKind, Held, NoRoom};
use gpui_kit::base::Disableable as _;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Sizable as _, WindowExt,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::Scrollbar,
    v_flex,
};

use crate::folder_spec_input::{FolderSpecInput, FolderSpecInputEvent};
use crate::shell::bgra_to_render_image;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

fn item_display_name(path: &PathBuf) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Asynchronously load Windows shell icons at `size` px for dialog item lists.
/// Loads the first 5 items immediately so the initial preview populates fast,
/// then batches the remainder in chunks of 32 and stops early if the dialog closes.
fn load_dialog_item_icons(
    paths: Vec<PathBuf>,
    size: u32,
    window: &mut Window,
    cx: &mut App,
) -> Entity<HashMap<PathBuf, Arc<RenderImage>>> {
    let icons = cx.new(|_| HashMap::<PathBuf, Arc<RenderImage>>::new());
    if paths.is_empty() {
        return icons;
    }
    let weak_icons = icons.downgrade();
    window
        .spawn(cx, async move |cx| {
            let mut idx = 0;
            let mut first = true;
            let mut ext_cache: HashMap<String, Arc<RenderImage>> = HashMap::new();
            while idx < paths.len() {
                let chunk_size = if first { 5 } else { 32 };
                first = false;
                let end = (idx + chunk_size).min(paths.len());
                let chunk: Vec<PathBuf> = paths[idx..end].to_vec();
                idx = end;

                let cache_in = ext_cache;
                let (loaded, cache_out) = cx
                    .background_executor()
                    .spawn(async move {
                        let mut cache = cache_in;
                        let mut out = Vec::with_capacity(chunk.len());
                        for path in chunk {
                            let is_dir = path.is_dir();
                            let cache_key = if !is_dir {
                                path.extension()
                                    .and_then(|e| e.to_str())
                                    .map(|e| e.to_ascii_lowercase())
                                    .filter(|e| !fe_win::has_unique_icon(Some(e.as_str())))
                            } else {
                                None
                            };
                            if let Some(ref key) = cache_key
                                && let Some(img) = cache.get(key)
                            {
                                out.push((path, img.clone()));
                                continue;
                            }
                            if let Some(bgra) = fe_win::icons::fetch_shell_image(
                                &path,
                                size,
                                fe_win::ImageKind::Icon,
                            )
                                && let Some(img) = bgra_to_render_image(bgra)
                            {
                                if let Some(key) = cache_key {
                                    cache.insert(key, img.clone());
                                }
                                out.push((path, img));
                            }
                        }
                        (out, cache)
                    })
                    .await;
                ext_cache = cache_out;

                let alive = cx
                    .update(|window, cx| {
                        let ok = weak_icons
                            .update(cx, |map, cx| {
                                for (path, img) in loaded {
                                    map.insert(path, img);
                                }
                                cx.notify();
                            })
                            .is_ok();
                        if ok {
                            window.refresh();
                        }
                        ok
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    icons
}

fn dialog_item_icon(
    path: &Path,
    is_dir: bool,
    icons: &HashMap<PathBuf, Arc<RenderImage>>,
    muted_fg: Hsla,
) -> AnyElement {
    if let Some(icon_img) = icons.get(path) {
        img(icon_img.clone())
            .w(px(16.0))
            .h(px(16.0))
            .flex_shrink_0()
            .object_fit(ObjectFit::Contain)
            .into_any_element()
    } else {
        let fallback = if is_dir {
            IconName::Folder
        } else {
            IconName::File
        };
        div()
            .w(px(16.0))
            .h(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(Icon::new(fallback).size(px(14.0)).text_color(muted_fg))
            .into_any_element()
    }
}

fn dialog_large_item_icon(
    path: &Path,
    is_dir: bool,
    icons: &HashMap<PathBuf, Arc<RenderImage>>,
    muted_fg: Hsla,
) -> AnyElement {
    if let Some(icon_img) = icons.get(path) {
        img(icon_img.clone())
            .w(px(48.0))
            .h(px(48.0))
            .flex_shrink_0()
            .object_fit(ObjectFit::Contain)
            .into_any_element()
    } else {
        let fallback = if is_dir {
            IconName::Folder
        } else {
            IconName::File
        };
        div()
            .w(px(48.0))
            .h(px(48.0))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(Icon::new(fallback).size(px(32.0)).text_color(muted_fg))
            .into_any_element()
    }
}

/// Show a generic confirmation dialog with WinUI 3 button ordering (`[Confirm] [Cancel]`).
pub fn open_confirm_dialog(
    window: &mut Window,
    cx: &mut App,
    title: impl Into<String>,
    message: impl Into<String>,
    confirm_label: impl Into<String>,
    danger: bool,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let title = title.into();
    let message = message.into();
    let confirm_label = confirm_label.into();
    let on_confirm = Rc::new(on_confirm);

    window.open_dialog(cx, move |dialog, _, cx| {
        let on_confirm_btn = on_confirm.clone();
        let on_confirm_ok = on_confirm.clone();
        let title = title.clone();
        let message = message.clone();
        let confirm_label = confirm_label.clone();

        let confirm_btn = if danger {
            Button::new("generic-confirm-btn")
                .danger()
                .label(confirm_label)
                .on_click(move |_, window, cx| {
                    let cb = on_confirm_btn.clone();
                    window.close_dialog(cx);
                    window.refresh();
                    window.defer(cx, move |window, cx| (cb)(window, cx));
                })
        } else {
            Button::new("generic-confirm-btn")
                .primary()
                .label(confirm_label)
                .on_click(move |_, window, cx| {
                    let cb = on_confirm_btn.clone();
                    window.close_dialog(cx);
                    window.refresh();
                    window.defer(cx, move |window, cx| (cb)(window, cx));
                })
        };

        let cancel_btn = Button::new("generic-cancel-btn")
            .outline()
            .label("Cancel")
            .on_click(|_, window, cx| {
                window.close_dialog(cx);
                window.refresh();
            });

        dialog
            .title(title)
            .w(px(420.0))
            .on_ok(move |_, window, cx| {
                let cb = on_confirm_ok.clone();
                window.defer(cx, move |window, cx| (cb)(window, cx));
                true
            })
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(cx.theme().foreground)
                    .child(message),
            )
            .footer(DialogFooter::new().child(confirm_btn).child(cancel_btn))
    });
}

/// Show a confirmation dialog before moving items to the Recycle Bin or deleting permanently.
/// WinUI 3 button order: `[Delete Permanently / Move to Recycle Bin] [Cancel]`.
pub fn open_delete_confirm_dialog(
    window: &mut Window,
    cx: &mut App,
    paths: Vec<PathBuf>,
    permanent: bool,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    if paths.is_empty() {
        return;
    }

    let count = paths.len();
    let title = if permanent {
        if count == 1 {
            format!("Permanently delete \"{}\"?", item_display_name(&paths[0]))
        } else {
            format!("Permanently delete {count} items?")
        }
    } else if count == 1 {
        format!("Move \"{}\" to Recycle Bin?", item_display_name(&paths[0]))
    } else {
        format!("Move {count} items to Recycle Bin?")
    };

    let body = if permanent {
        if count == 1 {
            "This item will be permanently removed and cannot be recovered from the Recycle Bin."
                .to_string()
        } else {
            "These items will be permanently removed and cannot be recovered from the Recycle Bin."
                .to_string()
        }
    } else if count == 1 {
        "You can restore this item later from the Recycle Bin or press Ctrl+Z to undo.".to_string()
    } else {
        "You can restore these items later from the Recycle Bin or press Ctrl+Z to undo.".to_string()
    };

    let all_items: Rc<Vec<(PathBuf, String, bool)>> = Rc::new(
        paths
            .iter()
            .map(|p| (p.clone(), item_display_name(p), p.is_dir()))
            .collect(),
    );
    let icons_state = load_dialog_item_icons(
        paths.to_vec(),
        if count == 1 { 96 } else { 32 },
        window,
        cx,
    );
    let remaining = count.saturating_sub(5);
    let expanded_state = cx.new(|_| false);
    let confirm_label = if permanent {
        "Delete permanently"
    } else {
        "Move to Recycle Bin"
    };
    let on_confirm = Rc::new(on_confirm);

    window.open_dialog(cx, move |dialog, _, cx| {
        let on_confirm_btn = on_confirm.clone();
        let on_confirm_ok = on_confirm.clone();
        let all_items = all_items.clone();
        let icons_entity = icons_state.clone();
        let expanded_entity = expanded_state.clone();
        let is_expanded = *expanded_entity.read(cx);
        let title = title.clone();
        let body = body.clone();

        let confirm_btn = if permanent {
            Button::new("confirm-delete-btn")
                .danger()
                .label(confirm_label)
                .on_click(move |_, window, cx| {
                    let cb = on_confirm_btn.clone();
                    window.close_dialog(cx);
                    window.refresh();
                    window.defer(cx, move |window, cx| (cb)(window, cx));
                })
        } else {
            Button::new("confirm-delete-btn")
                .primary()
                .label(confirm_label)
                .on_click(move |_, window, cx| {
                    let cb = on_confirm_btn.clone();
                    window.close_dialog(cx);
                    window.refresh();
                    window.defer(cx, move |window, cx| (cb)(window, cx));
                })
        };

        dialog
            .title(title)
            .w(px(440.0))
            .on_ok(move |_, window, cx| {
                let cb = on_confirm_ok.clone();
                window.defer(cx, move |window, cx| (cb)(window, cx));
                true
            })
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(if count == 1 {
                        let (path, _, is_dir) = &all_items[0];
                        let icons = icons_entity.read(cx);
                        h_flex()
                            .gap_3()
                            .items_center()
                            .w_full()
                            .child(dialog_large_item_icon(
                                path,
                                *is_dir,
                                icons,
                                cx.theme().muted_foreground,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(body),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(body)
                            .into_any_element()
                    })
                    .when(count > 1, |el| {
                        let visible_count = if is_expanded { all_items.len() } else { 5.min(all_items.len()) };
                        let expanded_toggle = expanded_entity.clone();
                        let icons = icons_entity.read(cx);
                        el.child(
                            v_flex()
                                .gap_1()
                                .p_2()
                                .rounded(px(6.0))
                                .bg(cx.theme().tab_bar)
                                .border_1()
                                .border_color(cx.theme().border)
                                .child({
                                    let fg = cx.theme().foreground;
                                    let muted_fg = cx.theme().muted_foreground;
                                    let rows = v_flex().w_full().gap_1().children(
                                        all_items.iter().take(visible_count).enumerate().map(|(i, (path, name, is_dir))| {
                                            h_flex()
                                                .id(("del-preview", i))
                                                .flex_shrink_0()
                                                .w_full()
                                                .items_center()
                                                .gap_1p5()
                                                .child(dialog_item_icon(path, *is_dir, icons, muted_fg))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .text_xs()
                                                        .text_color(fg)
                                                        .truncate()
                                                        .child(name.clone()),
                                                )
                                        }),
                                    );
                                    if is_expanded {
                                        let h = ((visible_count as f32) * 20.0).min(220.0);
                                        div()
                                            .id("del-preview-scroll")
                                            .w_full()
                                            .h(px(h))
                                            .overflow_y_scroll()
                                            .child(rows)
                                            .into_any_element()
                                    } else {
                                        rows.into_any_element()
                                    }
                                })
                                .when(remaining > 0, |list| {
                                    list.child(
                                        div()
                                            .id("del-preview-toggle")
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .cursor_pointer()
                                            .hover(|s| s.text_color(cx.theme().foreground).underline())
                                            .on_click(move |_, window, cx| {
                                                expanded_toggle.update(cx, |v, cx| {
                                                    *v = !*v;
                                                    cx.notify();
                                                });
                                                window.refresh();
                                            })
                                            .child(if is_expanded {
                                                "Show less".to_string()
                                            } else {
                                                format!("…and {remaining} more")
                                            }),
                                    )
                                }),
                        )
                    }),
            )
            .footer(
                DialogFooter::new()
                    .child(confirm_btn)
                    .child(
                        Button::new("cancel-delete-btn")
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictKind {
    File,
    Folder,
}

#[derive(Clone, Debug)]
pub struct ConflictItem {
    pub source: PathBuf,
    pub dest: PathBuf,
    pub kind: ConflictKind,
    /// Optional relative destination folder path (e.g. `"Project\\sub"`) shown for nested
    /// file conflicts discovered while merging folders.
    pub rel_folder: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictAction {
    Replace,
    KeepBoth,
    Merge,
    Cancel,
}

/// Show a file-replace/keep-both or folder-merge conflict dialog with an optional
/// "Apply to all" checkbox when multiple conflicts exist.
/// WinUI 3 button order:
/// - File:   `[Replace] [Keep Both] [Cancel]`
/// - Folder: `[Merge] [Cancel]`
pub fn open_conflict_dialog(
    window: &mut Window,
    cx: &mut App,
    conflict: ConflictItem,
    index: usize,
    total: usize,
    show_apply_all: bool,
    on_resolve: impl Fn(ConflictAction, bool, &mut Window, &mut App) + 'static,
) {
    let name = item_display_name(&conflict.source);
    let dest_folder_name = conflict.rel_folder.clone().unwrap_or_else(|| {
        conflict
            .dest
            .parent()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.to_string_lossy().into_owned())
            })
            .unwrap_or_default()
    });

    let title = match conflict.kind {
        ConflictKind::File => format!("Replace or keep \"{name}\"?"),
        ConflictKind::Folder => format!("Merge folder \"{name}\"?"),
    };

    let body = match conflict.kind {
        ConflictKind::File => format!(
            "\"{dest_folder_name}\" already contains a file named \"{name}\". Choose whether to replace the existing file or keep both."
        ),
        ConflictKind::Folder => format!(
            "\"{dest_folder_name}\" already contains a folder named \"{name}\". Merging combines the contents of both folders."
        ),
    };

    let size_comparison = if conflict.kind == ConflictKind::File {
        let src_size = std::fs::metadata(&conflict.source).ok().map(|m| m.len());
        let dst_size = std::fs::metadata(&conflict.dest).ok().map(|m| m.len());
        match (src_size, dst_size) {
            (Some(s), Some(d)) => Some(format!(
                "Incoming: {}   ·   Existing: {}",
                format_bytes(s),
                format_bytes(d)
            )),
            _ => None,
        }
    } else {
        None
    };

    let apply_all_state = cx.new(|_| false);
    let on_resolve = Rc::new(on_resolve);
    let replied = Rc::new(std::cell::Cell::new(false));
    let kind = conflict.kind;

    window.open_dialog(cx, move |dialog, _, cx| {
        let title = title.clone();
        let body = body.clone();
        let size_comparison = size_comparison.clone();
        let apply_all_entity = apply_all_state.clone();
        let apply_all_checked = *apply_all_entity.read(cx);

        let on_primary = on_resolve.clone();
        let apply_primary = apply_all_entity.clone();
        let replied_primary = replied.clone();
        let on_secondary = on_resolve.clone();
        let apply_secondary = apply_all_entity.clone();
        let replied_secondary = replied.clone();
        let on_cancel = on_resolve.clone();
        let apply_cancel = apply_all_entity.clone();
        let replied_cancel = replied.clone();
        let apply_toggle = apply_all_entity.clone();

        let on_ok_resolve = on_resolve.clone();
        let apply_ok = apply_all_entity.clone();
        let replied_ok = replied.clone();
        let on_close_resolve = on_resolve.clone();
        let replied_close = replied.clone();
        let footer = match kind {
            ConflictKind::File => DialogFooter::new()
                .child(
                    Button::new("conflict-replace-btn")
                        .primary()
                        .label("Replace")
                        .on_click(move |_, window, cx| {
                            if replied_primary.replace(true) {
                                return;
                            }
                            let all = *apply_primary.read(cx);
                            let cb = on_primary.clone();
                            window.close_dialog(cx);
                            window.refresh();
                            window.defer(cx, move |window, cx| {
                                (cb)(ConflictAction::Replace, all, window, cx)
                            });
                        }),
                )
                .child(
                    Button::new("conflict-keep-both-btn")
                        .outline()
                        .label("Keep both")
                        .on_click(move |_, window, cx| {
                            if replied_secondary.replace(true) {
                                return;
                            }
                            let all = *apply_secondary.read(cx);
                            let cb = on_secondary.clone();
                            window.close_dialog(cx);
                            window.refresh();
                            window.defer(cx, move |window, cx| {
                                (cb)(ConflictAction::KeepBoth, all, window, cx)
                            });
                        }),
                )
                .child(
                    Button::new("conflict-cancel-btn")
                        .outline()
                        .label("Cancel")
                        .on_click(move |_, window, cx| {
                            if replied_cancel.replace(true) {
                                return;
                            }
                            let all = *apply_cancel.read(cx);
                            let cb = on_cancel.clone();
                            window.close_dialog(cx);
                            window.refresh();
                            window.defer(cx, move |window, cx| {
                                (cb)(ConflictAction::Cancel, all, window, cx)
                            });
                        }),
                ),
            ConflictKind::Folder => DialogFooter::new()
                .child(
                    Button::new("conflict-merge-btn")
                        .primary()
                        .label("Merge")
                        .on_click(move |_, window, cx| {
                            if replied_primary.replace(true) {
                                return;
                            }
                            let all = *apply_primary.read(cx);
                            let cb = on_primary.clone();
                            window.close_dialog(cx);
                            window.refresh();
                            window.defer(cx, move |window, cx| {
                                (cb)(ConflictAction::Merge, all, window, cx)
                            });
                        }),
                )
                .child(
                    Button::new("conflict-cancel-btn")
                        .outline()
                        .label("Cancel")
                        .on_click(move |_, window, cx| {
                            if replied_cancel.replace(true) {
                                return;
                            }
                            let all = *apply_cancel.read(cx);
                            let cb = on_cancel.clone();
                            window.close_dialog(cx);
                            window.refresh();
                            window.defer(cx, move |window, cx| {
                                (cb)(ConflictAction::Cancel, all, window, cx)
                            });
                        }),
                ),
        };

        dialog
            .title(title)
            .w(px(460.0))
            .on_ok(move |_, window, cx| {
                if replied_ok.replace(true) {
                    return true;
                }
                let all = *apply_ok.read(cx);
                let cb = on_ok_resolve.clone();
                let act = match kind {
                    ConflictKind::File => ConflictAction::Replace,
                    ConflictKind::Folder => ConflictAction::Merge,
                };
                window.defer(cx, move |window, cx| (cb)(act, all, window, cx));
                true
            })
            .on_close(move |_, window, cx| {
                if !replied_close.replace(true) {
                    let cb = on_close_resolve.clone();
                    window.defer(cx, move |window, cx| {
                        (cb)(ConflictAction::Cancel, false, window, cx)
                    });
                }
            })
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .when(total > 1, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("Conflict {} of {}", index + 1, total)),
                        )
                    })
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(body),
                    )
                    .when_some(size_comparison, |el, info| {
                        el.child(
                            div()
                                .p_2()
                                .rounded(px(6.0))
                                .bg(cx.theme().tab_bar)
                                .border_1()
                                .border_color(cx.theme().border)
                                .text_xs()
                                .text_color(cx.theme().foreground)
                                .child(info),
                        )
                    })
                    .when(show_apply_all, |el| {
                        el.child(
                            div().pt_1().child(
                                Checkbox::new("conflict-apply-all")
                                    .label("Apply to all")
                                    .checked(apply_all_checked)
                                    .on_click(move |checked, _, cx| {
                                        let next = *checked;
                                        apply_toggle.update(cx, |state, cx| {
                                            *state = next;
                                            cx.notify();
                                        });
                                    }),
                            ),
                        )
                    }),
            )
            .footer(footer)
    });
}

/// Show a modal text-input dialog (e.g. New Folder, New Empty File, New Folder from Selection).
/// WinUI 3 button order: `[Create] [Cancel]`.
pub fn open_name_input_dialog(
    window: &mut Window,
    cx: &mut App,
    title: impl Into<SharedString>,
    placeholder: impl Into<SharedString>,
    default_value: impl Into<SharedString>,
    confirm_label: impl Into<SharedString>,
    on_submit: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let title: SharedString = title.into();
    let placeholder: SharedString = placeholder.into();
    let default_value: SharedString = default_value.into();
    let confirm_label: SharedString = confirm_label.into();

    let input = cx.new(|cx| {
        let mut state = InputState::new(window, cx).placeholder(placeholder);
        state.set_value(default_value, window, cx);
        state
    });

    let on_submit = Rc::new(on_submit);
    let submitted = Rc::new(std::cell::Cell::new(false));
    let initial_focused = Rc::new(std::cell::Cell::new(false));

    let on_enter = on_submit.clone();
    let submitted_enter = submitted.clone();
    let win_handle = window.window_handle();
    let sub = cx.subscribe(&input, move |state, ev: &InputEvent, cx| {
        if matches!(ev, InputEvent::PressEnter { .. }) {
            let value = state.read(cx).value().trim().to_string();
            if !value.is_empty() && !submitted_enter.replace(true) {
                let on_enter = on_enter.clone();
                cx.defer(move |cx| {
                    let _ = win_handle.update(cx, |_, window, cx| {
                        window.close_dialog(cx);
                        window.refresh();
                        window.defer(cx, move |window, cx| (on_enter)(value, window, cx));
                    });
                });
            }
        }
    });
    let sub_holder = Rc::new(std::cell::RefCell::new(Some(sub)));

    window.open_dialog(cx, move |dialog, window, cx| {
        if !initial_focused.replace(true) {
            input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
        }
        let input = input.clone();
        let input_for_ok = input.clone();
        let input_for_dialog_ok = input.clone();
        let on_submit = on_submit.clone();
        let on_dialog_ok = on_submit.clone();
        let submitted_btn = submitted.clone();
        let submitted_dialog_ok = submitted.clone();
        let sub_holder = sub_holder.clone();
        let title = title.clone();
        let confirm_label = confirm_label.clone();

        dialog
            .title(title)
            .w(px(400.0))
            .on_ok(move |_, window, cx| {
                let value = input_for_dialog_ok.read(cx).value().trim().to_string();
                if value.is_empty() {
                    return false;
                }
                if !submitted_dialog_ok.replace(true) {
                    let cb = on_dialog_ok.clone();
                    window.defer(cx, move |window, cx| (cb)(value, window, cx));
                }
                true
            })
            .on_close(move |_, _, _| {
                let _ = sub_holder.borrow_mut().take();
            })
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(Input::new(&input).cleanable(false)),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("name-dialog-ok")
                            .primary()
                            .label(confirm_label)
                            .on_click(move |_, window, cx| {
                                let value = input_for_ok.read(cx).value().trim().to_string();
                                if !value.is_empty() && !submitted_btn.replace(true) {
                                    let cb = on_submit.clone();
                                    window.close_dialog(cx);
                                    window.refresh();
                                    window.defer(cx, move |window, cx| (cb)(value, window, cx));
                                }
                            }),
                    )
                    .child(
                        Button::new("name-dialog-cancel")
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

enum NewFolderValidation {
    Empty,
    Single,
    Structure {
        tree: Vec<FolderTreeNode>,
        total_folders: usize,
        leaf_count: usize,
    },
    Error(String),
}

fn validate_new_folder_input(raw: &str, allow_structure: bool) -> NewFolderValidation {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return NewFolderValidation::Empty;
    }
    if allow_structure && is_folder_structure_spec(trimmed) {
        match parse_folder_spec(trimmed) {
            Ok(paths) => {
                let leaf_count = paths.len();
                let tree = build_folder_tree(&paths);
                let total_folders = count_tree_folders(&tree);
                NewFolderValidation::Structure {
                    tree,
                    total_folders,
                    leaf_count,
                }
            }
            Err(err) => NewFolderValidation::Error(err.to_string()),
        }
    } else {
        if trimmed == "." || trimmed == ".." {
            return NewFolderValidation::Error(format!("Folder name '{trimmed}' is not allowed."));
        }
        match validate_filename(trimmed) {
            Ok(()) => NewFolderValidation::Single,
            Err(fe_core::RenameError::InvalidChars) => NewFolderValidation::Error(
                "Folder name contains characters not allowed in Windows filenames.".to_string(),
            ),
            Err(fe_core::RenameError::TrailingDotSpace) => {
                NewFolderValidation::Error("Folder name cannot end with a period or space.".to_string())
            }
            Err(fe_core::RenameError::Reserved) => {
                NewFolderValidation::Error(format!("'{trimmed}' is a reserved Windows device name."))
            }
            Err(fe_core::RenameError::TooLong) => {
                NewFolderValidation::Error("Folder name exceeds the 255-character limit.".to_string())
            }
            Err(_) => NewFolderValidation::Error("Invalid folder name.".to_string()),
        }
    }
}

struct PreviewRow {
    depth: usize,
    name: String,
    rel_path: PathBuf,
    has_children: bool,
    is_collapsed: bool,
    exists: bool,
}

fn collect_preview_rows(
    nodes: &[FolderTreeNode],
    depth: usize,
    base_dir: &std::path::Path,
    collapsed: &HashSet<PathBuf>,
    out: &mut Vec<PreviewRow>,
) {
    for node in nodes {
        let has_children = !node.children.is_empty();
        let is_collapsed = has_children && collapsed.contains(&node.rel_path);
        let exists = base_dir.join(&node.rel_path).exists();
        out.push(PreviewRow {
            depth,
            name: node.name.clone(),
            rel_path: node.rel_path.clone(),
            has_children,
            is_collapsed,
            exists,
        });
        if has_children && !is_collapsed {
            collect_preview_rows(&node.children, depth + 1, base_dir, collapsed, out);
        }
    }
}

fn collect_parent_paths(nodes: &[FolderTreeNode], out: &mut Vec<PathBuf>) {
    for node in nodes {
        if !node.children.is_empty() {
            out.push(node.rel_path.clone());
            collect_parent_paths(&node.children, out);
        }
    }
}

/// Show the New Folder dialog with live validation and an interactive collapsible tree preview
/// when using advanced structure syntax (`\`, `|`, `{a,b}`).
pub fn open_new_folder_dialog(
    window: &mut Window,
    cx: &mut App,
    base_dir: PathBuf,
    allow_structure: bool,
    on_submit: impl Fn(String, &mut Window, &mut App) + 'static,
) {
    let placeholder = if allow_structure {
        r"Folder name or structure (e.g. src\{core,ui}|docs)"
    } else {
        "Folder name"
    };

    let input = cx.new(|cx| FolderSpecInput::new(placeholder, "New folder", allow_structure, cx));

    struct PreviewRenameState {
        rel_path: PathBuf,
        input: Entity<InputState>,
        committed: Rc<std::cell::Cell<bool>>,
        _sub: Subscription,
    }

    fn commit_preview_rename(
        rel_path: &PathBuf,
        new_name: &str,
        main_input: &Entity<FolderSpecInput>,
        collapsed: &Rc<std::cell::RefCell<HashSet<PathBuf>>>,
        selected_preview: &Rc<std::cell::RefCell<Option<(PathBuf, Instant)>>>,
        renaming_preview: &Rc<std::cell::RefCell<Option<PreviewRenameState>>>,
        cx: &mut App,
    ) {
        let _ = renaming_preview.borrow_mut().take();
        let trimmed = new_name.trim();
        if trimmed.is_empty() || validate_filename(trimmed).is_err() {
            return;
        }
        let current = main_input.read(cx).value().to_string();
        let Ok(paths) = parse_folder_spec(&current) else {
            return;
        };
        let mut tree = build_folder_tree(&paths);
        if rename_tree_node(&mut tree, rel_path, trimmed).is_err() {
            return;
        }
        let new_rel = rel_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join(trimmed))
            .unwrap_or_else(|| PathBuf::from(trimmed));
        {
            let mut c = collapsed.borrow_mut();
            let remapped: HashSet<PathBuf> = c
                .drain()
                .map(|p| {
                    if let Ok(suffix) = p.strip_prefix(rel_path) {
                        if suffix.as_os_str().is_empty() {
                            new_rel.clone()
                        } else {
                            new_rel.join(suffix)
                        }
                    } else {
                        p
                    }
                })
                .collect();
            *c = remapped;
        }
        *selected_preview.borrow_mut() = Some((new_rel, Instant::now()));
        let formatted = format_folder_tree_spec(&tree);
        main_input.update(cx, |state, cx| {
            state.set_value(formatted, cx);
        });
    }

    let on_submit = Rc::new(on_submit);
    let submitted = Rc::new(std::cell::Cell::new(false));
    let initial_focused = Rc::new(std::cell::Cell::new(false));
    let collapsed = Rc::new(std::cell::RefCell::new(HashSet::<PathBuf>::new()));
    let selected_preview: Rc<std::cell::RefCell<Option<(PathBuf, Instant)>>> =
        Rc::new(std::cell::RefCell::new(None));
    let renaming_preview: Rc<std::cell::RefCell<Option<PreviewRenameState>>> =
        Rc::new(std::cell::RefCell::new(None));

    let on_enter = on_submit.clone();
    let submitted_enter = submitted.clone();
    let renaming_on_change = renaming_preview.clone();
    let win_handle = window.window_handle();
    let sub = cx.subscribe(&input, move |state, ev: &FolderSpecInputEvent, cx| match ev {
        FolderSpecInputEvent::Change => {
            let _ = renaming_on_change.borrow_mut().take();
            cx.defer(move |cx| {
                let _ = win_handle.update(cx, |_, window, _| {
                    window.refresh();
                });
            });
        }
        FolderSpecInputEvent::Submit => {
            let value = state.read(cx).value().trim().to_string();
            let valid = matches!(
                validate_new_folder_input(&value, allow_structure),
                NewFolderValidation::Single | NewFolderValidation::Structure { .. }
            );
            if valid && !submitted_enter.replace(true) {
                let on_enter = on_enter.clone();
                cx.defer(move |cx| {
                    let _ = win_handle.update(cx, |_, window, cx| {
                        window.close_dialog(cx);
                        window.refresh();
                        window.defer(cx, move |window, cx| (on_enter)(value, window, cx));
                    });
                });
            }
        }
    });
    let sub_holder = Rc::new(std::cell::RefCell::new(Some(sub)));

    window.open_dialog(cx, move |dialog, window, cx| {
        if !initial_focused.replace(true) {
            input.update(cx, |state, cx| {
                state.focus(window, cx);
                state.select_all(cx);
            });
        }
        let theme = cx.theme().clone();
        let raw_value = input.read(cx).value().to_string();
        let validation = validate_new_folder_input(&raw_value, allow_structure);
        let can_submit = matches!(
            validation,
            NewFolderValidation::Single | NewFolderValidation::Structure { .. }
        );
        let is_structure = matches!(validation, NewFolderValidation::Structure { .. });

        let input_for_ok = input.clone();
        let input_for_dialog_ok = input.clone();
        let on_submit_btn = on_submit.clone();
        let on_submit_dialog_ok = on_submit.clone();
        let submitted_btn = submitted.clone();
        let submitted_dialog_ok = submitted.clone();
        let sub_holder = sub_holder.clone();
        let collapsed_for_render = collapsed.clone();
        let selected_for_render = selected_preview.clone();
        let renaming_for_render = renaming_preview.clone();
        let renaming_for_dialog_ok = renaming_preview.clone();
        let renaming_for_close = renaming_preview.clone();
        let base_dir_for_render = base_dir.clone();

        let mut body = v_flex()
            .gap_2()
            .w_full()
            .child(input.clone());

        if allow_structure {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(r"Use \ for subfolders, | or Shift+Enter for branches, and {a,b} for groups"),
            );
        }

        match validation {
            NewFolderValidation::Error(msg) => {
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(msg),
                );
            }
            NewFolderValidation::Structure {
                tree,
                total_folders,
                leaf_count,
            } => {
                let mut rows = Vec::new();
                {
                    let collapsed_ref = collapsed_for_render.borrow();
                    collect_preview_rows(&tree, 0, &base_dir_for_render, &collapsed_ref, &mut rows);
                }

                let mut all_parents = Vec::new();
                collect_parent_paths(&tree, &mut all_parents);
                let has_any_parents = !all_parents.is_empty();
                let all_collapsed = has_any_parents && {
                    let c = collapsed_for_render.borrow();
                    all_parents.iter().all(|p| c.contains(p))
                };

                let existing_count = rows.iter().filter(|r| r.exists).count();
                let summary_text = if existing_count > 0 {
                    format!(
                        "{total_folders} folders ({leaf_count} paths, {existing_count} existing)"
                    )
                } else {
                    format!("{total_folders} folders ({leaf_count} paths)")
                };

                let collapsed_toggle_all = collapsed_for_render.clone();
                let parents_for_toggle = all_parents.clone();
                let mut header = h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(summary_text),
                    );

                if has_any_parents {
                    let toggle_hover_bg = theme.table_hover;
                    header = header.child(
                        div()
                            .id("new-folder-preview-toggle-all")
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .text_xs()
                            .text_color(theme.primary)
                            .cursor_pointer()
                            .hover(move |s| s.bg(toggle_hover_bg))
                            .on_click(move |_, window, _| {
                                let mut c = collapsed_toggle_all.borrow_mut();
                                if all_collapsed {
                                    c.clear();
                                } else {
                                    for p in &parents_for_toggle {
                                        c.insert(p.clone());
                                    }
                                }
                                window.refresh();
                            })
                            .child(if all_collapsed {
                                "Expand all"
                            } else {
                                "Collapse all"
                            }),
                    );
                }

                const MAX_VISIBLE_PREVIEW_ROWS: usize = 120;
                let overflow_count = rows.len().saturating_sub(MAX_VISIBLE_PREVIEW_ROWS);
                let mut list = v_flex().w_full().gap_0p5();

                let active_rename: Option<(
                    PathBuf,
                    Entity<InputState>,
                    Rc<std::cell::Cell<bool>>,
                )> = renaming_for_render
                    .borrow()
                    .as_ref()
                    .map(|r| (r.rel_path.clone(), r.input.clone(), r.committed.clone()));
                let active_selected: Option<PathBuf> = selected_for_render
                    .borrow()
                    .as_ref()
                    .map(|(p, _)| p.clone());

                for (idx, row) in rows.into_iter().take(MAX_VISIBLE_PREVIEW_ROWS).enumerate() {
                    let indent = px((row.depth as f32) * 16.0);
                    let has_children = row.has_children;
                    let hover_bg = theme.table_hover;
                    let is_selected = active_selected.as_ref() == Some(&row.rel_path);
                    let rename_info = active_rename
                        .as_ref()
                        .filter(|(p, _, _)| p == &row.rel_path)
                        .map(|(_, e, c)| (e.clone(), c.clone()));
                    let is_renaming = rename_info.is_some();

                    let chevron: AnyElement = if has_children {
                        let chev_collapsed = collapsed_for_render.clone();
                        let chev_rel = row.rel_path.clone();
                        let chev_hover = theme.accent;
                        div()
                            .id(("nf-preview-chev", idx))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded_sm()
                            .flex_shrink_0()
                            .cursor_pointer()
                            .hover(move |s| s.bg(chev_hover))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                let mut c = chev_collapsed.borrow_mut();
                                if !c.remove(&chev_rel) {
                                    c.insert(chev_rel.clone());
                                }
                                window.refresh();
                            })
                            .child(
                                Icon::new(if row.is_collapsed {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(px(12.0))
                                .text_color(theme.muted_foreground),
                            )
                            .into_any_element()
                    } else {
                        div().w(px(16.0)).flex_shrink_0().into_any_element()
                    };

                    let rel_for_click = row.rel_path.clone();
                    let name_for_click = row.name.clone();
                    let row_collapsed_dbl = collapsed_for_render.clone();
                    let collapsed_for_commit = collapsed_for_render.clone();
                    let sel_for_click = selected_for_render.clone();
                    let ren_for_click = renaming_for_render.clone();
                    let main_input_for_row = input.clone();

                    let name_el: AnyElement =
                        if let Some((rename_input_entity, committed_flag)) = rename_info {
                            let ren_for_esc = renaming_for_render.clone();
                            let main_for_esc = input.clone();
                            let committed_esc = committed_flag.clone();

                            let committed_out = committed_flag.clone();
                            let rename_input_out = rename_input_entity.clone();
                            let rel_out = row.rel_path.clone();
                            let main_out = input.clone();
                            let col_out = collapsed_for_render.clone();
                            let sel_out = selected_for_render.clone();
                            let ren_out = renaming_for_render.clone();

                            div()
                                .id(("nf-preview-rename-box", idx))
                                .flex_1()
                                .min_w_0()
                                .h(px(20.0))
                                .px(px(4.0))
                                .flex()
                                .items_center()
                                .rounded(px(3.0))
                                .bg(theme.background)
                                .border_1()
                                .border_color(theme.ring)
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(|_, _, cx| cx.stop_propagation())
                                .on_mouse_down_out(move |_: &MouseDownEvent, window, cx| {
                                    if committed_out.replace(true) {
                                        return;
                                    }
                                    let new_val = rename_input_out.read(cx).value().to_string();
                                    commit_preview_rename(
                                        &rel_out, &new_val, &main_out, &col_out, &sel_out,
                                        &ren_out, cx,
                                    );
                                    window.refresh();
                                })
                                .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                                    if ev.keystroke.key == "escape" {
                                        cx.stop_propagation();
                                        committed_esc.set(true);
                                        let _ = ren_for_esc.borrow_mut().take();
                                        main_for_esc.update(cx, |s, cx| s.focus(window, cx));
                                        window.refresh();
                                    }
                                })
                                .child(
                                    Input::new(&rename_input_entity)
                                        .appearance(false)
                                        .px_0()
                                        .text_xs()
                                        .h(px(18.0))
                                        .cleanable(false),
                                )
                                .into_any_element()
                        } else {
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(if row.exists {
                                    theme.muted_foreground
                                } else {
                                    theme.foreground
                                })
                                .child(row.name)
                                .into_any_element()
                        };

                    let mut row_el = h_flex()
                        .id(("nf-preview-row", idx))
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .pl(indent)
                        .pr_1()
                        .py_0p5()
                        .rounded_sm()
                        .when(is_selected && !is_renaming, |el| el.bg(hover_bg))
                        .when(!is_renaming, |el| {
                            el.cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .on_click(move |ev, window, cx| {
                                    if ev.click_count() >= 2 {
                                        if has_children {
                                            let mut c = row_collapsed_dbl.borrow_mut();
                                            if !c.remove(&rel_for_click) {
                                                c.insert(rel_for_click.clone());
                                            }
                                            window.refresh();
                                        }
                                        return;
                                    }

                                    let now = Instant::now();
                                    let should_rename = {
                                        let mut sel = sel_for_click.borrow_mut();
                                        match sel.as_ref() {
                                            Some((prev_path, prev_time))
                                                if prev_path == &rel_for_click
                                                    && now.duration_since(*prev_time)
                                                        >= Duration::from_millis(300) =>
                                            {
                                                true
                                            }
                                            _ => {
                                                *sel = Some((rel_for_click.clone(), now));
                                                false
                                            }
                                        }
                                    };

                                    if should_rename {
                                        let initial = name_for_click.clone();
                                        let sel_end = initial.len();
                                        let rename_input = cx.new(|cx| {
                                            InputState::new(window, cx).default_value(initial)
                                        });
                                        rename_input.update(cx, |s, cx| {
                                            s.focus(window, cx);
                                            s.set_selected_range(0..sel_end, cx);
                                        });
                                        let committed = Rc::new(std::cell::Cell::new(false));
                                        let committed_sub = committed.clone();
                                        let rel_commit = rel_for_click.clone();
                                        let main_commit = main_input_for_row.clone();
                                        let col_commit = collapsed_for_commit.clone();
                                        let sel_commit = sel_for_click.clone();
                                        let ren_commit = ren_for_click.clone();
                                        let win_h = window.window_handle();
                                        let sub = cx.subscribe(
                                            &rename_input,
                                            move |state, ev: &InputEvent, cx| match ev {
                                                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                                                    if committed_sub.replace(true) {
                                                        return;
                                                    }
                                                    let new_val =
                                                        state.read(cx).value().to_string();
                                                    let rel_c = rel_commit.clone();
                                                    let main_c = main_commit.clone();
                                                    let col_c = col_commit.clone();
                                                    let sel_c = sel_commit.clone();
                                                    let ren_c = ren_commit.clone();
                                                    cx.defer(move |cx| {
                                                        commit_preview_rename(
                                                            &rel_c, &new_val, &main_c, &col_c,
                                                            &sel_c, &ren_c, cx,
                                                        );
                                                        let _ = win_h.update(cx, |_, window, _| {
                                                            window.refresh();
                                                        });
                                                    });
                                                }
                                                _ => {}
                                            },
                                        );
                                        *ren_for_click.borrow_mut() = Some(PreviewRenameState {
                                            rel_path: rel_for_click.clone(),
                                            input: rename_input,
                                            committed,
                                            _sub: sub,
                                        });
                                    }
                                    window.refresh();
                                })
                        })
                        .child(chevron)
                        .child(
                            Icon::new(IconName::Folder)
                                .size(px(14.0))
                                .text_color(if row.exists {
                                    theme.muted_foreground
                                } else {
                                    theme.primary
                                }),
                        )
                        .child(name_el);

                    if row.exists {
                        row_el = row_el.child(
                            div()
                                .px_1()
                                .rounded_sm()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("exists"),
                        );
                    }

                    list = list.child(row_el);
                }

                if overflow_count > 0 {
                    list = list.child(
                        div()
                            .pt_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("… and {overflow_count} more folders")),
                    );
                }

                body = body.child(
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        .p_2()
                        .rounded_md()
                        .bg(theme.tab_bar)
                        .border_1()
                        .border_color(theme.border)
                        .child(header)
                        .child(
                            div()
                                .id("new-folder-tree-preview-scroll")
                                .w_full()
                                .max_h(px(220.0))
                                .overflow_y_scroll()
                                .child(list),
                        ),
                );
            }
            NewFolderValidation::Empty | NewFolderValidation::Single => {}
        }

        let create_label = if is_structure {
            "Create folders"
        } else {
            "Create"
        };

        dialog
            .title("New folder")
            .w(if is_structure { px(480.0) } else { px(420.0) })
            .on_ok(move |_, window, cx| {
                if renaming_for_dialog_ok.borrow().is_some() {
                    return false;
                }
                let value = input_for_dialog_ok.read(cx).value().trim().to_string();
                let valid = matches!(
                    validate_new_folder_input(&value, allow_structure),
                    NewFolderValidation::Single | NewFolderValidation::Structure { .. }
                );
                if !valid {
                    return false;
                }
                if !submitted_dialog_ok.replace(true) {
                    let cb = on_submit_dialog_ok.clone();
                    window.defer(cx, move |window, cx| (cb)(value, window, cx));
                }
                true
            })
            .on_close(move |_, _, _| {
                let _ = sub_holder.borrow_mut().take();
                let _ = renaming_for_close.borrow_mut().take();
            })
            .child(body)
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("new-folder-dialog-ok")
                            .primary()
                            .label(create_label)
                            .disabled(!can_submit)
                            .on_click(move |_, window, cx| {
                                let value = input_for_ok.read(cx).value().trim().to_string();
                                let valid = matches!(
                                    validate_new_folder_input(&value, allow_structure),
                                    NewFolderValidation::Single
                                        | NewFolderValidation::Structure { .. }
                                );
                                if valid && !submitted_btn.replace(true) {
                                    let cb = on_submit_btn.clone();
                                    window.close_dialog(cx);
                                    window.refresh();
                                    window.defer(cx, move |window, cx| (cb)(value, window, cx));
                                }
                            }),
                    )
                    .child(
                        Button::new("new-folder-dialog-cancel")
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

/// Show a modal error dialog when a file operation fails.
pub fn open_error_dialog(
    window: &mut Window,
    cx: &mut App,
    title: impl Into<SharedString>,
    message: impl Into<SharedString>,
) {
    let title: SharedString = title.into();
    let message: SharedString = message.into();

    window.open_dialog(cx, move |dialog, _, cx| {
        let title = title.clone();
        let message = message.clone();
        dialog
            .title(title)
            .w(px(440.0))
            .on_ok(|_, _, _| true)
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .size(px(18.0))
                            .text_color(cx.theme().danger),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(cx.theme().foreground)
                            .child(message),
                    ),
            )
            .footer(
                DialogFooter::new().child(
                    Button::new("error-dialog-close")
                        .primary()
                        .label("Close")
                        .on_click(|_, window, cx| {
                            window.close_dialog(cx);
                            window.refresh();
                        }),
                ),
            )
    });
}

/// Show a modal dialog when items are held open by another program during Delete or Move.
/// WinUI 3 button order: `[Try Again] [Skip]`.
pub fn open_in_use_dialog(
    window: &mut Window,
    cx: &mut App,
    items: Vec<PathBuf>,
    held: Held,
    on_decision: impl Fn(bool, &mut Window, &mut App) + 'static,
) {
    let verb = if held == Held::Delete {
        "delete"
    } else {
        "move"
    };
    let title = format!("File in use — cannot {verb}");
    let all_items: Rc<Vec<(PathBuf, String, bool)>> = Rc::new(
        items
            .iter()
            .map(|p| (p.clone(), item_display_name(p), p.is_dir()))
            .collect(),
    );
    let icons_state = load_dialog_item_icons(
        items.to_vec(),
        if items.len() == 1 { 96 } else { 32 },
        window,
        cx,
    );
    let remaining = items.len().saturating_sub(5);
    let expanded_state = cx.new(|_| false);
    let on_decision = Rc::new(on_decision);
    let replied = Rc::new(std::cell::Cell::new(false));

    window.open_dialog(cx, move |dialog, _, cx| {
        let on_retry = on_decision.clone();
        let replied_retry = replied.clone();
        let on_retry_ok = on_decision.clone();
        let replied_ok = replied.clone();
        let on_skip = on_decision.clone();
        let replied_skip = replied.clone();
        let on_close = on_decision.clone();
        let replied_close = replied.clone();
        let all_items = all_items.clone();
        let icons_entity = icons_state.clone();
        let expanded_entity = expanded_state.clone();
        let is_expanded = *expanded_entity.read(cx);
        let title = title.clone();

        dialog
            .title(title)
            .w(px(440.0))
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                if replied_ok.replace(true) {
                    return true;
                }
                let cb = on_retry_ok.clone();
                window.defer(cx, move |window, cx| (cb)(true, window, cx));
                true
            })
            .on_close(move |_, window, cx| {
                if !replied_close.replace(true) {
                    let cb = on_close.clone();
                    window.defer(cx, move |window, cx| (cb)(false, window, cx));
                }
            })
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(if all_items.len() == 1 {
                                "Close the program using this item, then try again or skip it."
                            } else {
                                "Close the program using these items, then try again or skip them."
                            }),
                    )
                    .child(if all_items.len() == 1 {
                        let (path, name, is_dir) = &all_items[0];
                        let parent = path
                            .parent()
                            .map(|d| d.display().to_string())
                            .unwrap_or_default();
                        let icons = icons_entity.read(cx);
                        h_flex()
                            .gap_3()
                            .items_center()
                            .p_2()
                            .rounded(px(6.0))
                            .bg(cx.theme().tab_bar)
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(dialog_large_item_icon(
                                path,
                                *is_dir,
                                icons,
                                cx.theme().muted_foreground,
                            ))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(name.clone()),
                                    )
                                    .when(!parent.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .truncate()
                                                .child(parent),
                                        )
                                    }),
                            )
                            .into_any_element()
                    } else {
                        let visible_count = if is_expanded { all_items.len() } else { 5.min(all_items.len()) };
                        let expanded_toggle = expanded_entity.clone();
                        let icons = icons_entity.read(cx);
                        v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(px(6.0))
                            .bg(cx.theme().tab_bar)
                            .border_1()
                            .border_color(cx.theme().border)
                            .child({
                                let fg = cx.theme().foreground;
                                let muted_fg = cx.theme().muted_foreground;
                                let rows = v_flex().w_full().gap_1().children(
                                    all_items.iter().take(visible_count).enumerate().map(|(i, (path, n, is_dir))| {
                                        h_flex()
                                            .id(("inuse-item", i))
                                            .flex_shrink_0()
                                            .w_full()
                                            .items_center()
                                            .gap_1p5()
                                            .child(dialog_item_icon(path, *is_dir, icons, muted_fg))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_xs()
                                                    .text_color(fg)
                                                    .truncate()
                                                    .child(n.clone()),
                                            )
                                    }),
                                );
                                if is_expanded {
                                    let h = ((visible_count as f32) * 20.0).min(220.0);
                                    div()
                                        .id("inuse-items-scroll")
                                        .w_full()
                                        .h(px(h))
                                        .overflow_y_scroll()
                                        .child(rows)
                                        .into_any_element()
                                } else {
                                    rows.into_any_element()
                                }
                            })
                            .when(remaining > 0, |list| {
                                list.child(
                                    div()
                                        .id("inuse-items-toggle")
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .cursor_pointer()
                                        .hover(|s| s.text_color(cx.theme().foreground).underline())
                                        .on_click(move |_, window, cx| {
                                            expanded_toggle.update(cx, |v, cx| {
                                                *v = !*v;
                                                cx.notify();
                                            });
                                            window.refresh();
                                        })
                                        .child(if is_expanded {
                                            "Show less".to_string()
                                        } else {
                                            format!("…and {remaining} more")
                                        }),
                                )
                            })
                            .into_any_element()
                    }),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("inuse-retry-btn")
                            .primary()
                            .label("Try again")
                            .on_click(move |_, window, cx| {
                                if replied_retry.replace(true) {
                                    return;
                                }
                                let cb = on_retry.clone();
                                window.close_dialog(cx);
                                window.refresh();
                                window.defer(cx, move |window, cx| (cb)(true, window, cx));
                            }),
                    )
                    .child(
                        Button::new("inuse-skip-btn")
                            .outline()
                            .label("Skip")
                            .on_click(move |_, window, cx| {
                                if replied_skip.replace(true) {
                                    return;
                                }
                                let cb = on_skip.clone();
                                window.close_dialog(cx);
                                window.refresh();
                                window.defer(cx, move |window, cx| (cb)(false, window, cx));
                            }),
                    ),
            )
    });
}

/// Show a modal dialog when the destination drive does not have enough free space for a transfer.
/// WinUI 3 button order: `[Try Again] [Continue Anyway] [Cancel]`.
pub fn open_low_disk_dialog(
    window: &mut Window,
    cx: &mut App,
    dest: PathBuf,
    needed: u64,
    free: u64,
    on_decision: impl Fn(NoRoom, &mut Window, &mut App) + 'static,
) {
    let dest_label = dest.display().to_string();
    let needed_str = format_bytes(needed);
    let free_str = format_bytes(free);
    let shortfall_str = format_bytes(needed.saturating_sub(free));
    let on_decision = Rc::new(on_decision);
    let replied = Rc::new(std::cell::Cell::new(false));

    window.open_dialog(cx, move |dialog, _, cx| {
        let on_retry = on_decision.clone();
        let replied_retry = replied.clone();
        let on_retry_ok = on_decision.clone();
        let replied_ok = replied.clone();
        let on_anyway = on_decision.clone();
        let replied_anyway = replied.clone();
        let on_cancel = on_decision.clone();
        let replied_cancel = replied.clone();
        let on_close = on_decision.clone();
        let replied_close = replied.clone();
        let dest_label = dest_label.clone();
        let needed_str = needed_str.clone();
        let free_str = free_str.clone();
        let shortfall_str = shortfall_str.clone();

        dialog
            .title("Not enough disk space")
            .w(px(460.0))
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                if replied_ok.replace(true) {
                    return true;
                }
                let cb = on_retry_ok.clone();
                window.defer(cx, move |window, cx| (cb)(NoRoom::Retry, window, cx));
                true
            })
            .on_close(move |_, window, cx| {
                if !replied_close.replace(true) {
                    let cb = on_close.clone();
                    window.defer(cx, move |window, cx| (cb)(NoRoom::Cancel, window, cx));
                }
            })
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().foreground)
                            .child(format!(
                                "There is not enough free space on \"{dest_label}\" to complete this operation."
                            )),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(px(6.0))
                            .bg(cx.theme().tab_bar)
                            .border_1()
                            .border_color(cx.theme().border)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("Required: {needed_str}"))
                            .child(format!("Available: {free_str}"))
                            .child(format!("Additional space needed: {shortfall_str}")),
                    ),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("lowdisk-retry-btn")
                            .primary()
                            .label("Try again")
                            .on_click(move |_, window, cx| {
                                if replied_retry.replace(true) {
                                    return;
                                }
                                let cb = on_retry.clone();
                                window.close_dialog(cx);
                                window.refresh();
                                window.defer(cx, move |window, cx| (cb)(NoRoom::Retry, window, cx));
                            }),
                    )
                    .child(
                        Button::new("lowdisk-continue-btn")
                            .outline()
                            .label("Continue anyway")
                            .on_click(move |_, window, cx| {
                                if replied_anyway.replace(true) {
                                    return;
                                }
                                let cb = on_anyway.clone();
                                window.close_dialog(cx);
                                window.refresh();
                                window.defer(cx, move |window, cx| (cb)(NoRoom::Anyway, window, cx));
                            }),
                    )
                    .child(
                        Button::new("lowdisk-cancel-btn")
                            .outline()
                            .label("Cancel")
                            .on_click(move |_, window, cx| {
                                if replied_cancel.replace(true) {
                                    return;
                                }
                                let cb = on_cancel.clone();
                                window.close_dialog(cx);
                                window.refresh();
                                window.defer(cx, move |window, cx| (cb)(NoRoom::Cancel, window, cx));
                            }),
                    ),
            )
    });
}

/// Show a modal mid-batch file operation error dialog (Access Denied, Path Too Long,
/// Read-Only / System file, Destination Unavailable, or other Windows shell error).
/// WinUI 3 button order: `[Try Again] [Skip] [Skip All] [Cancel]`.
pub fn open_file_op_error_dialog(
    window: &mut Window,
    cx: &mut App,
    error: FileOpError,
    on_decision: impl Fn(FileOpErrorAction, &mut Window, &mut App) + 'static,
) {
    let title = match error.kind {
        FileOpErrorKind::AccessDenied => "Access denied".to_string(),
        FileOpErrorKind::PathTooLong => "Path too long".to_string(),
        FileOpErrorKind::ReadOnlyOrSystem => "Read-only or system item".to_string(),
        FileOpErrorKind::DestinationUnavailable => "Location unavailable".to_string(),
        FileOpErrorKind::Other => format!("{} failed", error.op.what()),
    };
    let subtitle = format!(
        "While {} (0x{:08X})",
        error.op.what().to_lowercase(),
        error.hresult as u32
    );
    let item_info: Option<(PathBuf, String, String, bool)> = error.path.as_ref().map(|p| {
        let name = item_display_name(p);
        let parent = p
            .parent()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| p.display().to_string());
        (p.clone(), name, parent, p.is_dir())
    });
    let icons_state = load_dialog_item_icons(
        error.path.into_iter().collect(),
        96,
        window,
        cx,
    );
    let show_skip_all = error.remaining > 1;
    let detail = error.detail;
    let on_decision = Rc::new(on_decision);
    let replied = Rc::new(std::cell::Cell::new(false));

    window.open_dialog(cx, move |dialog, _, cx| {
        let title = title.clone();
        let detail = detail.clone();
        let subtitle = subtitle.clone();
        let item_info = item_info.clone();
        let icons_entity = icons_state.clone();

        let on_retry = on_decision.clone();
        let replied_retry = replied.clone();
        let on_retry_ok = on_decision.clone();
        let replied_ok = replied.clone();
        let on_skip = on_decision.clone();
        let replied_skip = replied.clone();
        let on_skip_all = on_decision.clone();
        let replied_skip_all = replied.clone();
        let on_cancel = on_decision.clone();
        let replied_cancel = replied.clone();
        let on_close = on_decision.clone();
        let replied_close = replied.clone();

        let mut footer = DialogFooter::new()
            .child(
                Button::new("fileop-err-retry-btn")
                    .primary()
                    .label("Try again")
                    .on_click(move |_, window, cx| {
                        if replied_retry.replace(true) {
                            return;
                        }
                        let cb = on_retry.clone();
                        window.close_dialog(cx);
                        window.refresh();
                        window.defer(cx, move |window, cx| {
                            (cb)(FileOpErrorAction::TryAgain, window, cx)
                        });
                    }),
            )
            .child(
                Button::new("fileop-err-skip-btn")
                    .outline()
                    .label("Skip")
                    .on_click(move |_, window, cx| {
                        if replied_skip.replace(true) {
                            return;
                        }
                        let cb = on_skip.clone();
                        window.close_dialog(cx);
                        window.refresh();
                        window.defer(cx, move |window, cx| {
                            (cb)(FileOpErrorAction::Skip, window, cx)
                        });
                    }),
            );

        if show_skip_all {
            footer = footer.child(
                Button::new("fileop-err-skip-all-btn")
                    .outline()
                    .label("Skip all")
                    .on_click(move |_, window, cx| {
                        if replied_skip_all.replace(true) {
                            return;
                        }
                        let cb = on_skip_all.clone();
                        window.close_dialog(cx);
                        window.refresh();
                        window.defer(cx, move |window, cx| {
                            (cb)(FileOpErrorAction::SkipAll, window, cx)
                        });
                    }),
            );
        }

        footer = footer.child(
            Button::new("fileop-err-cancel-btn")
                .outline()
                .label("Cancel")
                .on_click(move |_, window, cx| {
                    if replied_cancel.replace(true) {
                        return;
                    }
                    let cb = on_cancel.clone();
                    window.close_dialog(cx);
                    window.refresh();
                    window.defer(cx, move |window, cx| {
                        (cb)(FileOpErrorAction::Cancel, window, cx)
                    });
                }),
        );

        dialog
            .title(title)
            .w(px(460.0))
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                if replied_ok.replace(true) {
                    return true;
                }
                let cb = on_retry_ok.clone();
                window.defer(cx, move |window, cx| {
                    (cb)(FileOpErrorAction::TryAgain, window, cx)
                });
                true
            })
            .on_close(move |_, window, cx| {
                if !replied_close.replace(true) {
                    let cb = on_close.clone();
                    window.defer(cx, move |window, cx| {
                        (cb)(FileOpErrorAction::Cancel, window, cx)
                    });
                }
            })
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_start()
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .size(px(18.0))
                                    .text_color(cx.theme().danger),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(cx.theme().foreground)
                                            .child(detail),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(subtitle),
                                    ),
                            ),
                    )
                    .when_some(item_info, |el, (path, name, parent, is_dir)| {
                        let icons = icons_entity.read(cx);
                        el.child(
                            h_flex()
                                .gap_3()
                                .items_center()
                                .p_2()
                                .rounded(px(6.0))
                                .bg(cx.theme().tab_bar)
                                .border_1()
                                .border_color(cx.theme().border)
                                .child(dialog_large_item_icon(
                                    &path,
                                    is_dir,
                                    icons,
                                    cx.theme().muted_foreground,
                                ))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(cx.theme().foreground)
                                                .truncate()
                                                .child(name),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .truncate()
                                                .child(parent),
                                        ),
                                ),
                        )
                    }),
            )
            .footer(footer)
    });
}

/// Show a confirmation dialog when one or more items are too large for the Recycle Bin,
/// prompting whether to permanently delete them instead.
/// WinUI 3 button order: `[Delete Permanently] [Cancel]`.
pub fn open_too_large_for_recycle_dialog(
    window: &mut Window,
    cx: &mut App,
    paths: Vec<PathBuf>,
    on_decision: impl Fn(bool, &mut Window, &mut App) + 'static,
) {
    let count = paths.len();
    let title = if count == 1 {
        "File too large for Recycle Bin".to_string()
    } else {
        format!("{count} items too large for Recycle Bin")
    };
    let body = if count == 1 {
        "This item is too large for the Recycle Bin. Do you want to permanently delete it? It cannot be recovered."
            .to_string()
    } else {
        "These items are too large for the Recycle Bin. Do you want to permanently delete them? They cannot be recovered."
            .to_string()
    };
    let all_previews: Rc<Vec<(PathBuf, String, Option<String>, bool)>> = Rc::new(
        paths
            .iter()
            .map(|p| {
                let name = item_display_name(p);
                let meta = std::fs::metadata(p).ok();
                let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                let size = meta
                    .filter(|m| m.is_file())
                    .map(|m| format_bytes(m.len()));
                (p.clone(), name, size, is_dir)
            })
            .collect(),
    );
    let icons_state = load_dialog_item_icons(
        paths.to_vec(),
        if count == 1 { 96 } else { 32 },
        window,
        cx,
    );
    let remaining = count.saturating_sub(5);
    let expanded_state = cx.new(|_| false);
    let on_decision = Rc::new(on_decision);
    let replied = Rc::new(std::cell::Cell::new(false));

    window.open_dialog(cx, move |dialog, _, cx| {
        let title = title.clone();
        let body = body.clone();
        let all_previews = all_previews.clone();
        let icons_entity = icons_state.clone();
        let expanded_entity = expanded_state.clone();
        let is_expanded = *expanded_entity.read(cx);
        let on_delete = on_decision.clone();
        let replied_delete = replied.clone();
        let on_delete_ok = on_decision.clone();
        let replied_ok = replied.clone();
        let on_cancel = on_decision.clone();
        let replied_cancel = replied.clone();
        let on_close = on_decision.clone();
        let replied_close = replied.clone();

        dialog
            .title(title)
            .w(px(450.0))
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                if replied_ok.replace(true) {
                    return true;
                }
                let cb = on_delete_ok.clone();
                window.defer(cx, move |window, cx| (cb)(true, window, cx));
                true
            })
            .on_close(move |_, window, cx| {
                if !replied_close.replace(true) {
                    let cb = on_close.clone();
                    window.defer(cx, move |window, cx| (cb)(false, window, cx));
                }
            })
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_start()
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .size(px(18.0))
                                    .flex_shrink_0()
                                    .text_color(cx.theme().danger),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(cx.theme().foreground)
                                    .child(body),
                            ),
                    )
                    .child(if all_previews.len() == 1 {
                        let (path, name, size, is_dir) = &all_previews[0];
                        let icons = icons_entity.read(cx);
                        h_flex()
                            .gap_3()
                            .items_center()
                            .p_2()
                            .rounded(px(6.0))
                            .bg(cx.theme().tab_bar)
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(dialog_large_item_icon(
                                path,
                                *is_dir,
                                icons,
                                cx.theme().muted_foreground,
                            ))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(name.clone()),
                                    )
                                    .when_some(size.clone(), |col, sz| {
                                        col.child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(sz),
                                        )
                                    }),
                            )
                            .into_any_element()
                    } else {
                        let visible_count = if is_expanded { all_previews.len() } else { 5.min(all_previews.len()) };
                        let expanded_toggle = expanded_entity.clone();
                        let icons = icons_entity.read(cx);
                        v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(px(6.0))
                            .bg(cx.theme().tab_bar)
                            .border_1()
                            .border_color(cx.theme().border)
                            .child({
                                let fg = cx.theme().foreground;
                                let muted_fg = cx.theme().muted_foreground;
                                let rows = v_flex().w_full().gap_1().children(
                                    all_previews.iter().take(visible_count).enumerate().map(|(i, (path, name, size, is_dir))| {
                                        h_flex()
                                            .id(("recycle-large-item", i))
                                            .flex_shrink_0()
                                            .w_full()
                                            .items_center()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                h_flex()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(dialog_item_icon(path, *is_dir, icons, muted_fg))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_xs()
                                                            .text_color(fg)
                                                            .truncate()
                                                            .child(name.clone()),
                                                    ),
                                            )
                                            .when_some(size.clone(), |row, sz| {
                                                row.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_xs()
                                                        .text_color(muted_fg)
                                                        .child(sz),
                                                )
                                            })
                                    }),
                                );
                                if is_expanded {
                                    let h = ((visible_count as f32) * 20.0).min(220.0);
                                    div()
                                        .id("recycle-large-items-scroll")
                                        .w_full()
                                        .h(px(h))
                                        .overflow_y_scroll()
                                        .child(rows)
                                        .into_any_element()
                                } else {
                                    rows.into_any_element()
                                }
                            })
                            .when(remaining > 0, |list| {
                                list.child(
                                    div()
                                        .id("recycle-large-items-toggle")
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .cursor_pointer()
                                        .hover(|s| s.text_color(cx.theme().foreground).underline())
                                        .on_click(move |_, window, cx| {
                                            expanded_toggle.update(cx, |v, cx| {
                                                *v = !*v;
                                                cx.notify();
                                            });
                                            window.refresh();
                                        })
                                        .child(if is_expanded {
                                            "Show less".to_string()
                                        } else {
                                            format!("…and {remaining} more")
                                        }),
                                )
                            })
                            .into_any_element()
                    }),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("recycle-large-delete-btn")
                            .danger()
                            .label("Delete permanently")
                            .on_click(move |_, window, cx| {
                                if replied_delete.replace(true) {
                                    return;
                                }
                                let cb = on_delete.clone();
                                window.close_dialog(cx);
                                window.refresh();
                                window.defer(cx, move |window, cx| (cb)(true, window, cx));
                            }),
                    )
                    .child(
                        Button::new("recycle-large-cancel-btn")
                            .outline()
                            .label("Cancel")
                            .on_click(move |_, window, cx| {
                                if replied_cancel.replace(true) {
                                    return;
                                }
                                let cb = on_cancel.clone();
                                window.close_dialog(cx);
                                window.refresh();
                                window.defer(cx, move |window, cx| (cb)(false, window, cx));
                            }),
                    ),
            )
    });
}

#[cfg(windows)]
fn app_icon_render_image() -> Option<std::sync::Arc<RenderImage>> {
    static ICON: std::sync::OnceLock<Option<std::sync::Arc<RenderImage>>> =
        std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/fileshelf_128.bgra")).to_vec();
        let buf = image::RgbaImage::from_raw(128, 128, bytes)?;
        Some(std::sync::Arc::new(RenderImage::new(vec![
            image::Frame::new(buf),
        ])))
    })
    .clone()
}

#[cfg(not(windows))]
fn app_icon_render_image() -> Option<std::sync::Arc<RenderImage>> {
    None
}

const APP_REPOSITORY: &str = "https://github.com/re23071998/fileshelf";

fn about_info_row(label: &'static str, value: String, cx: &App) -> AnyElement {
    let theme = cx.theme();
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .text_xs()
        .child(div().text_color(theme.muted_foreground).child(label))
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .child(value),
        )
        .into_any_element()
}

/// Show the About dialog styled after xvw.
pub fn open_about_dialog(window: &mut Window, cx: &mut App) {
    let version = env!("CARGO_PKG_VERSION");
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let icon_img = app_icon_render_image();

    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let icon_img = icon_img.clone();
        let platform = platform.clone();

        let icon_el: AnyElement = if let Some(render_img) = icon_img {
            div()
                .size(px(64.0))
                .rounded_lg()
                .overflow_hidden()
                .flex_shrink_0()
                .child(img(render_img).size(px(64.0)))
                .into_any_element()
        } else {
            div()
                .size(px(64.0))
                .rounded_lg()
                .bg(theme.secondary)
                .border_1()
                .border_color(theme.border)
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(
                    Icon::new(IconName::Folder)
                        .size(px(32.0))
                        .text_color(theme.primary),
                )
                .into_any_element()
        };

        let header = h_flex()
            .w_full()
            .items_center()
            .gap_3()
            .child(icon_el)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .items_baseline()
                            .gap_2()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child("Fileshelf"),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_md()
                                    .bg(theme.secondary)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child(format!("v{version}")),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("A multi-pane file manager for Windows."),
                    ),
            );

        let repo_row = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .text_xs()
            .child(div().text_color(theme.muted_foreground).child("Repository"))
            .child(
                Button::new("about-repo-link")
                    .text()
                    .p_0()
                    .h_auto()
                    .tab_stop(false)
                    .text_xs()
                    .text_color(theme.link)
                    .tooltip(APP_REPOSITORY)
                    .on_click(|_, _, cx| {
                        cx.open_url(APP_REPOSITORY);
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child("re23071998/fileshelf")
                            .child(Icon::new(IconName::ExternalLink).size(px(12.0))),
                    ),
            );

        let info_card = v_flex()
            .w_full()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.tab_bar)
            .p_3()
            .gap_2()
            .child(about_info_row("Version", version.to_string(), cx))
            .child(about_info_row("Platform", platform, cx))
            .child(about_info_row("License", "MIT".to_string(), cx))
            .child(repo_row);

        let credits_btn = Button::new("about-credits-btn")
            .primary()
            .label("Credits")
            .on_click(|_, window, cx| {
                window.close_dialog(cx);
                window.refresh();
                window.defer(cx, |window, cx| open_credits_dialog(window, cx));
            });

        dialog
            .w(px(440.0))
            .title(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::Info)
                            .size(px(20.0))
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child("About"),
                    ),
            )
            .child(v_flex().w_full().gap_4().py_2().child(header).child(info_card))
            .footer(DialogFooter::new().child(credits_btn))
    });
}

/// Show the Credits dialog listing contributors, icon artist, and open-source projects.
pub fn open_credits_dialog(window: &mut Window, cx: &mut App) {
    const CREDITS: &[(&str, &str)] = &[
        ("re", "Ideas & UI/UX"),
        ("Gemini models", "Maintainers"),
        ("gelenmedya (rustyfiles)", "Core, Win32, Archive & Dialog Base"),
        ("HuhDept (WinRust)", "#32770 Dialog Catcher & IShellWindows"),
        ("vinceliuice", "Application Icon"),
        ("Zed Industries", "GPUI Framework"),
        ("Longbridge", "GPUI Kit"),
		("Lucide", "Lucide Icons"),
        ("Microsoft", "windows-rs Win32 & COM Bindings"),
        ("hxyulin", "hadris (ISO & UDF)"),
        ("hasenbanck", "sevenz-rust2 & lzma-rust2"),
        ("zip-rs, notify-rs & Linebender", "Archive, Watch & resvg Crates"),
    ];

    window.open_dialog(cx, move |dialog, _, cx| {
        let theme = cx.theme();
        let mut card = v_flex()
            .w_full()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.tab_bar)
            .p_3()
            .gap_2();

        for &(name, role) in CREDITS {
            card = card.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .text_xs()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(name),
                    )
                    .child(div().text_color(theme.muted_foreground).child(role)),
            );
        }

        let back_btn = Button::new("credits-back-btn")
            .outline()
            .label("Back")
            .on_click(|_, window, cx| {
                window.close_dialog(cx);
                window.refresh();
                window.defer(cx, |window, cx| open_about_dialog(window, cx));
            });

        let close_btn = Button::new("credits-close-btn")
            .primary()
            .label("Close")
            .on_click(|_, window, cx| {
                window.close_dialog(cx);
                window.refresh();
            });

        dialog
            .w(px(460.0))
            .title(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(IconName::Info)
                            .size(px(20.0))
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child("Credits"),
                    ),
            )
            .child(div().py_2().child(card))
            .footer(DialogFooter::new().child(back_btn).child(close_btn))
    });
}

/// Show the Keyboard shortcuts dialog listing all active shortcuts grouped by category.
pub fn open_shortcuts_dialog(window: &mut Window, cx: &mut App) {
    const SECTIONS: &[(&str, &[(&str, &str)])] = &[
        (
            "Window, tabs, and panes",
            &[
                ("New window", "Ctrl+N"),
                ("New tab", "Ctrl+T"),
                ("Close tab", "Ctrl+W"),
                ("Next tab", "Ctrl+Tab"),
                ("Previous tab", "Ctrl+Shift+Tab"),
                ("Split pane right", "Ctrl+\\"),
                ("Split pane down", "Ctrl+Shift+\\"),
                ("Show/hide navigation pane", "Ctrl+B"),
                ("Show/hide preview & details", "Alt+Shift+P / Alt+P"),
                ("Toggle bottom panel", "Ctrl+J"),
                ("Quit", "Alt+F4"),
            ],
        ),
        (
            "Navigation and view",
            &[
                ("Back", "Alt+Left"),
                ("Forward", "Alt+Right"),
                ("Up one level", "Alt+Up / Backspace"),
                ("Refresh", "F5"),
                ("Focus address bar", "Ctrl+L / Alt+D"),
                ("Focus search", "Ctrl+F"),
                ("Show/hide hidden files", "Ctrl+H"),
            ],
        ),
        (
            "File list selection",
            &[
                ("Move selection", "Arrow keys"),
                ("First / last item", "Home / End"),
                ("Page up / down", "PageUp / PageDown"),
                ("Extend selection", "Shift + Navigation"),
                ("Move focus only", "Ctrl + Navigation"),
                ("Toggle focused item", "Ctrl+Space"),
                ("Select all", "Ctrl+A"),
                ("Clear selection", "Esc"),
                ("Open selected item", "Enter"),
            ],
        ),
        (
            "File operations",
            &[
                ("Cut", "Ctrl+X"),
                ("Copy", "Ctrl+C"),
                ("Paste", "Ctrl+V"),
                ("Copy as path", "Ctrl+Shift+C"),
                ("Move to Recycle Bin", "Delete"),
                ("Delete permanently", "Shift+Delete"),
                ("Undo", "Ctrl+Z"),
                ("Redo", "Ctrl+Y"),
                ("Rename", "F2"),
                ("Rename next / previous", "Tab / Shift+Tab"),
                ("New folder", "Ctrl+Shift+N"),
                ("Properties", "Alt+Enter"),
            ],
        ),
        (
            "Search, address bar, and rename",
            &[
                ("Navigate results / suggestions", "Up / Down"),
                ("Open file location (search)", "Ctrl+Enter"),
                ("Properties (search)", "Alt+Enter"),
                ("Apply suggestion (address bar)", "Tab"),
                ("Commit / cancel rename", "Enter / Esc"),
            ],
        ),
    ];

    let scroll_handle = ScrollHandle::new();
    let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search shortcuts…"));
    let initial_focused = Rc::new(std::cell::Cell::new(false));

    let win_handle = window.window_handle();
    let sub = cx.subscribe(&search_input, move |_, ev: &InputEvent, cx| {
        if matches!(ev, InputEvent::Change) {
            cx.defer(move |cx| {
                let _ = win_handle.update(cx, |_, window, _| {
                    window.refresh();
                });
            });
        }
    });
    let sub_holder = Rc::new(std::cell::RefCell::new(Some(sub)));

    window.open_dialog(cx, move |dialog, window, cx| {
        if !initial_focused.replace(true) {
            search_input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
        }
        let sub_holder = sub_holder.clone();
        let query = search_input.read(cx).value().trim().to_lowercase();
        let terms: Vec<&str> = query.split_whitespace().collect();

        let theme = cx.theme();
        let mut content = v_flex().w_full().gap_3().pr_3();
        let mut matched_any = false;

        for &(heading, items) in SECTIONS {
            let heading_lc = heading.to_lowercase();
            let matching_items: Vec<(&str, &str)> = items
                .iter()
                .copied()
                .filter(|&(label, keys)| {
                    if terms.is_empty() {
                        return true;
                    }
                    let label_lc = label.to_lowercase();
                    let keys_lc = keys.to_lowercase();
                    terms.iter().all(|term| {
                        label_lc.contains(term)
                            || keys_lc.contains(term)
                            || heading_lc.contains(term)
                    })
                })
                .collect();

            if matching_items.is_empty() {
                continue;
            }
            matched_any = true;

            let mut card = v_flex()
                .w_full()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.tab_bar)
                .p_3()
                .gap_2();

            for (label, keys) in matching_items {
                card = card.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .text_xs()
                        .child(div().text_color(theme.foreground).child(label))
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_md()
                                .bg(theme.secondary)
                                .border_1()
                                .border_color(theme.border)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.muted_foreground)
                                .child(keys),
                        ),
                );
            }

            content = content.child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(heading),
                    )
                    .child(card),
            );
        }

        if !matched_any {
            content = content.child(
                v_flex()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .py(px(36.0))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No matching shortcuts"),
            );
        }

        let close_btn = Button::new("shortcuts-close-btn")
            .primary()
            .label("Close")
            .on_click(|_, window, cx| {
                window.close_dialog(cx);
                window.refresh();
            });

        dialog
            .w(px(500.0))
            .on_close(move |_, _, _| {
                let _ = sub_holder.borrow_mut().take();
            })
            .title(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(gpui_kit::assets::IconName::Keyboard)
                            .size(px(20.0))
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child("Keyboard shortcuts"),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .pt_2()
                    .child(
                        Input::new(&search_input)
                            .small()
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search).size(px(14.0))),
                    )
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(420.0))
                            .child(
                                div()
                                    .id("shortcuts-dialog-scroll")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&scroll_handle)
                                    .py_1()
                                    .child(content),
                            )
                            .child(
                                Scrollbar::vertical(&scroll_handle)
                                    .id("shortcuts-dialog-scrollbar"),
                            ),
                    ),
            )
            .footer(DialogFooter::new().child(close_btn))
    });
}
