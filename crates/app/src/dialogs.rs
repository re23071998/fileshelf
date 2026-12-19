//! `gpui-kit`-styled confirmation, conflict, input, and error dialogs for file operations.
//! Button order follows Microsoft WinUI 3 ContentDialog guidance:
//! Primary (affirmative) on the left, Secondary in the middle, Cancel/Close on the right.

use std::path::PathBuf;
use std::rc::Rc;

use fe_core::format_bytes;
use fe_win::Held;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, WindowExt,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub(crate) const DIALOG_BTN_H: f32 = 30.0;
pub(crate) const DIALOG_PRIMARY_BTN_H: f32 = 28.0;

fn item_display_name(path: &PathBuf) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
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
        "These items will be permanently removed and cannot be recovered from the Recycle Bin."
            .to_string()
    } else if count == 1 {
        "You can restore this item later from the Recycle Bin or press Ctrl+Z to undo.".to_string()
    } else {
        "You can restore these items later from the Recycle Bin or press Ctrl+Z to undo.".to_string()
    };

    let preview_names: Vec<String> = paths.iter().take(5).map(item_display_name).collect();
    let remaining = count.saturating_sub(preview_names.len());
    let confirm_label = if permanent {
        "Delete Permanently"
    } else {
        "Move to Recycle Bin"
    };
    let on_confirm = Rc::new(on_confirm);

    window.open_dialog(cx, move |dialog, _, cx| {
        let on_confirm = on_confirm.clone();
        let preview_names = preview_names.clone();
        let title = title.clone();
        let body = body.clone();

        let confirm_btn = if permanent {
            Button::new("confirm-delete-btn")
                .danger()
                .h(px(DIALOG_BTN_H))
                .label(confirm_label)
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    (on_confirm)(window, cx);
                })
        } else {
            Button::new("confirm-delete-btn")
                .primary()
                .h(px(DIALOG_PRIMARY_BTN_H))
                .label(confirm_label)
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    (on_confirm)(window, cx);
                })
        };

        dialog
            .title(title)
            .w(px(440.0))
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(body),
                    )
                    .when(count > 1, |el| {
                        el.child(
                            v_flex()
                                .gap_1()
                                .p_2()
                                .rounded(px(6.0))
                                .bg(cx.theme().secondary)
                                .border_1()
                                .border_color(cx.theme().border)
                                .children(preview_names.into_iter().enumerate().map(|(i, name)| {
                                    div()
                                        .id(("del-preview", i))
                                        .text_xs()
                                        .text_color(cx.theme().foreground)
                                        .truncate()
                                        .child(name)
                                }))
                                .when(remaining > 0, |list| {
                                    list.child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(format!("…and {remaining} more")),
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
                            .h(px(DIALOG_BTN_H))
                            .label("Cancel")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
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
    let dest_folder_name = conflict
        .dest
        .parent()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.to_string_lossy().into_owned())
        })
        .unwrap_or_default();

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
    let kind = conflict.kind;

    window.open_dialog(cx, move |dialog, _, cx| {
        let title = title.clone();
        let body = body.clone();
        let size_comparison = size_comparison.clone();
        let apply_all_entity = apply_all_state.clone();
        let apply_all_checked = *apply_all_entity.read(cx);

        let on_primary = on_resolve.clone();
        let apply_primary = apply_all_entity.clone();
        let on_secondary = on_resolve.clone();
        let apply_secondary = apply_all_entity.clone();
        let on_cancel = on_resolve.clone();
        let apply_cancel = apply_all_entity.clone();
        let apply_toggle = apply_all_entity.clone();

        let footer = match kind {
            ConflictKind::File => DialogFooter::new()
                .child(
                    Button::new("conflict-replace-btn")
                        .primary()
                        .h(px(DIALOG_PRIMARY_BTN_H))
                        .label("Replace")
                        .on_click(move |_, window, cx| {
                            let all = *apply_primary.read(cx);
                            window.close_dialog(cx);
                            (on_primary)(ConflictAction::Replace, all, window, cx);
                        }),
                )
                .child(
                    Button::new("conflict-keep-both-btn")
                        .outline()
                        .h(px(DIALOG_BTN_H))
                        .label("Keep Both")
                        .on_click(move |_, window, cx| {
                            let all = *apply_secondary.read(cx);
                            window.close_dialog(cx);
                            (on_secondary)(ConflictAction::KeepBoth, all, window, cx);
                        }),
                )
                .child(
                    Button::new("conflict-cancel-btn")
                        .outline()
                        .h(px(DIALOG_BTN_H))
                        .label("Cancel")
                        .on_click(move |_, window, cx| {
                            let all = *apply_cancel.read(cx);
                            window.close_dialog(cx);
                            (on_cancel)(ConflictAction::Cancel, all, window, cx);
                        }),
                ),
            ConflictKind::Folder => DialogFooter::new()
                .child(
                    Button::new("conflict-merge-btn")
                        .primary()
                        .h(px(DIALOG_PRIMARY_BTN_H))
                        .label("Merge")
                        .on_click(move |_, window, cx| {
                            let all = *apply_primary.read(cx);
                            window.close_dialog(cx);
                            (on_primary)(ConflictAction::Merge, all, window, cx);
                        }),
                )
                .child(
                    Button::new("conflict-cancel-btn")
                        .outline()
                        .h(px(DIALOG_BTN_H))
                        .label("Cancel")
                        .on_click(move |_, window, cx| {
                            let all = *apply_cancel.read(cx);
                            window.close_dialog(cx);
                            (on_cancel)(ConflictAction::Cancel, all, window, cx);
                        }),
                ),
        };

        dialog
            .title(title)
            .w(px(460.0))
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
                                .bg(cx.theme().secondary)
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
    input.update(cx, |state, cx| {
        state.focus(window, cx);
    });

    let on_submit = Rc::new(on_submit);
    let on_enter = on_submit.clone();
    let input_for_enter = input.clone();
    let win_handle = window.window_handle();
    let sub = cx.subscribe(&input, move |_state, ev: &InputEvent, cx| {
        if matches!(ev, InputEvent::PressEnter { .. }) {
            let value = input_for_enter.read(cx).value().trim().to_string();
            if !value.is_empty() {
                let on_enter = on_enter.clone();
                let _ = win_handle.update(cx, |_, window, cx| {
                    window.close_dialog(cx);
                    (on_enter)(value, window, cx);
                });
            }
        }
    });
    let sub_holder = Rc::new(std::cell::RefCell::new(Some(sub)));

    window.open_dialog(cx, move |dialog, _, _cx| {
        let input = input.clone();
        let input_for_ok = input.clone();
        let on_submit = on_submit.clone();
        let sub_holder = sub_holder.clone();
        let title = title.clone();
        let confirm_label = confirm_label.clone();

        dialog
            .title(title)
            .w(px(400.0))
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
                            .h(px(DIALOG_PRIMARY_BTN_H))
                            .label(confirm_label)
                            .on_click(move |_, window, cx| {
                                let value = input_for_ok.read(cx).value().trim().to_string();
                                if !value.is_empty() {
                                    window.close_dialog(cx);
                                    (on_submit)(value, window, cx);
                                }
                            }),
                    )
                    .child(
                        Button::new("name-dialog-cancel")
                            .outline()
                            .h(px(DIALOG_BTN_H))
                            .label("Cancel")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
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
                            .text_sm()
                            .text_color(cx.theme().foreground)
                            .child(message),
                    ),
            )
            .footer(
                DialogFooter::new().child(
                    Button::new("error-dialog-close")
                        .primary()
                        .h(px(DIALOG_PRIMARY_BTN_H))
                        .label("Close")
                        .on_click(|_, window, cx| {
                            window.close_dialog(cx);
                        }),
                ),
            )
    });
}

/// Show a modal dialog when items are held open by another program during Delete or Move.
/// WinUI 3 button order: `[Try Again] [Skip]`.
#[allow(dead_code)]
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
    let names: Vec<String> = items.iter().take(5).map(item_display_name).collect();
    let remaining = items.len().saturating_sub(names.len());
    let on_decision = Rc::new(on_decision);

    window.open_dialog(cx, move |dialog, _, cx| {
        let on_retry = on_decision.clone();
        let on_skip = on_decision.clone();
        let names = names.clone();
        let title = title.clone();

        dialog
            .title(title)
            .w(px(440.0))
            .child(
                v_flex()
                    .gap_2()
                    .w_full()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Close the program using these items, then try again or skip them."),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .p_2()
                            .rounded(px(6.0))
                            .bg(cx.theme().secondary)
                            .border_1()
                            .border_color(cx.theme().border)
                            .children(names.into_iter().enumerate().map(|(i, n)| {
                                div()
                                    .id(("inuse-item", i))
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(n)
                            }))
                            .when(remaining > 0, |list| {
                                list.child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!("…and {remaining} more")),
                                )
                            }),
                    ),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("inuse-retry-btn")
                            .primary()
                            .h(px(DIALOG_PRIMARY_BTN_H))
                            .label("Try Again")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                (on_retry)(true, window, cx);
                            }),
                    )
                    .child(
                        Button::new("inuse-skip-btn")
                            .outline()
                            .h(px(DIALOG_BTN_H))
                            .label("Skip")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                (on_skip)(false, window, cx);
                            }),
                    ),
            )
    });
}
