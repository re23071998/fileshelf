//! Single-item inline rename (`F2`, with stem-only initial selection, `Enter` commit,
//! `Esc` cancel, and `Tab`/`Shift+Tab` to next/previous item) and Multi-File Batch Rename
//! window launcher/executor.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use fe_core::{
    FileEntry, PaneId, RenameItem, UndoOp, ViewMode, plan_batch_rename, split_ext,
    validate_filename,
};
use fe_win::fileops;
use gpui_kit::component::{
    ActiveTheme, Sizable as _,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::batch_rename_window::{BatchRenameRequest, open_batch_rename_window};
use crate::dialogs::open_error_dialog;
use crate::shell::ExplorerShell;

pub(crate) enum RenameEditor {
    Single(Entity<InputState>),
    Multi(Entity<TextareaState>),
}

impl RenameEditor {
    pub(crate) fn value(&self, cx: &App) -> String {
        match self {
            Self::Single(s) => s.read(cx).value().to_string(),
            Self::Multi(s) => s.read(cx).value().to_string(),
        }
    }

    pub(crate) fn move_cursor_start(&self, cx: &mut App) {
        match self {
            Self::Single(s) => s.update(cx, |st, cx| {
                st.set_selected_range(0..0, cx);
                cx.notify();
            }),
            Self::Multi(s) => s.update(cx, |st, cx| {
                st.set_selected_range(0..0, cx);
                cx.notify();
            }),
        }
    }

    pub(crate) fn move_cursor_end(&self, cx: &mut App) {
        match self {
            Self::Single(s) => s.update(cx, |st, cx| {
                let len = st.value().len();
                st.set_selected_range(len..len, cx);
                cx.notify();
            }),
            Self::Multi(s) => s.update(cx, |st, cx| {
                let len = st.value().len();
                st.set_selected_range(len..len, cx);
                cx.notify();
            }),
        }
    }
}

pub(crate) struct InlineRename {
    pub(crate) pane_id: PaneId,
    pub(crate) path: PathBuf,
    pub(crate) original_name: String,
    pub(crate) hidden_ext: Option<String>,
    pub(crate) editor: RenameEditor,
    _sub: Subscription,
}

impl ExplorerShell {
    /// Triggered by `F2` (or Rename menu item): inline rename for 1 item, batch rename dialog for >1.
    pub(crate) fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.selected_paths_in_active_pane();
        if selected.is_empty() {
            return;
        }
        if selected.len() > 1 {
            self.open_batch_rename_dialog(selected, window, cx);
            return;
        }
        let pane_id = self.workspace.active_pane_id();
        self.start_inline_rename_for(pane_id, selected[0].clone(), window, cx);
    }

    pub(crate) fn schedule_slow_rename(
        &mut self,
        pane_id: PaneId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inline_rename.is_some() {
            return;
        }
        if self
            .pending_slow_rename
            .as_ref()
            .is_some_and(|(p, target, _)| *p == pane_id && target == &path)
        {
            return;
        }
        let target = path.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            let _ = this.update_in(cx, |shell, window, cx| {
                shell.pending_slow_rename = None;
                if shell.inline_rename.is_some()
                    || shell.context_menu.is_some()
                    || cx.has_active_drag()
                {
                    return;
                }
                let still_single_selected = shell
                    .workspace
                    .pane(pane_id)
                    .map(|p| {
                        let sel = p.active_tab().selected_paths();
                        sel.len() == 1 && sel.contains(&target)
                    })
                    .unwrap_or(false);
                if still_single_selected {
                    shell.start_inline_rename_for(pane_id, target, window, cx);
                }
            });
        });
        self.pending_slow_rename = Some((pane_id, path, task));
    }

    pub(crate) fn start_inline_rename_for(
        &mut self,
        pane_id: PaneId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_slow_rename = None;
        let original_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if original_name.is_empty() {
            return;
        }
        let is_dir = path.is_dir();
        let (stem, ext) = split_ext(&original_name, is_dir);
        let show_extensions = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().show_extensions())
            .unwrap_or(true);
        let is_lnk = !is_dir && ext.eq_ignore_ascii_case(".lnk");
        let hidden_ext = ((!show_extensions || is_lnk) && !is_dir && !ext.is_empty())
            .then(|| ext.to_string());
        let initial_text = if hidden_ext.is_some() {
            stem.to_string()
        } else {
            original_name.clone()
        };
        let sel_end = if is_dir {
            initial_text.len()
        } else {
            stem.len().min(initial_text.len())
        };

        let view_mode = self
            .workspace
            .pane(pane_id)
            .map(|p| p.active_tab().view_mode())
            .unwrap_or(ViewMode::Details);
        let use_multiline = matches!(view_mode, ViewMode::Icons | ViewMode::LargeIcons);

        let (editor, sub) = if use_multiline {
            let ta = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(1, 3)
                    .submit_on_enter(true)
                    .default_value(initial_text)
            });
            ta.update(cx, |state, cx| {
                state.focus(window, cx);
                state.set_selected_range(0..sel_end, cx);
            });
            let sub = cx.subscribe_in(&ta, window, |this, state, ev: &InputEvent, window, cx| {
                match ev {
                    InputEvent::Change => {
                        let val = state.read(cx).value();
                        if val.contains(['\r', '\n']) {
                            let clean = val.replace(['\r', '\n'], "");
                            state.update(cx, |s, cx| s.set_value(clean, window, cx));
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        this.commit_inline_rename(None, window, cx);
                    }
                    _ => {}
                }
            });
            (RenameEditor::Multi(ta), sub)
        } else {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(initial_text));
            input.update(cx, |state, cx| {
                state.focus(window, cx);
                state.set_selected_range(0..sel_end, cx);
            });
            let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
                match ev {
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        this.commit_inline_rename(None, window, cx);
                    }
                    InputEvent::Change => {
                        cx.notify();
                    }
                    _ => {}
                }
            });
            (RenameEditor::Single(input), sub)
        };

        self.inline_rename = Some(InlineRename {
            pane_id,
            path,
            original_name,
            hidden_ext,
            editor,
            _sub: sub,
        });
        cx.notify();
    }

    pub(crate) fn cancel_inline_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline_rename.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    pub(crate) fn commit_inline_rename(
        &mut self,
        advance: Option<isize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rename) = self.inline_rename.take() else {
            return;
        };

        let typed = rename
            .editor
            .value(cx)
            .replace(['\r', '\n'], "")
            .trim()
            .to_string();
        let new_name = match &rename.hidden_ext {
            Some(ext) if !typed.is_empty() => format!("{typed}{ext}"),
            _ => typed,
        };
        let pane_id = rename.pane_id;
        let old_path = rename.path.clone();

        // Compute next target before reloading if Tab / Shift+Tab was pressed.
        let next_path = advance.and_then(|delta| {
            let paths = self.visible_entry_paths(pane_id);
            let idx = paths.iter().position(|p| p == &old_path)?;
            let next_idx = (idx as isize + delta).rem_euclid(paths.len() as isize) as usize;
            (next_idx != idx).then(|| paths[next_idx].clone())
        });

        if new_name.is_empty() || new_name == rename.original_name {
            if let Some(next) = next_path {
                self.select_single_and_rename(pane_id, next, window, cx);
            } else {
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            return;
        }

        if let Err(err) = validate_filename(&new_name) {
            window.focus(&self.focus_handle, cx);
            open_error_dialog(window, cx, "Invalid name", err.to_string());
            cx.notify();
            return;
        }

        if self.dry_run {
            self.note_dry_run(
                format!("Would rename \"{}\" to \"{new_name}\"", rename.original_name),
                cx,
            );
            if let Some(next) = next_path {
                self.select_single_and_rename(pane_id, next, window, cx);
            } else {
                window.focus(&self.focus_handle, cx);
            }
            return;
        }

        let target_path = old_path.with_file_name(&new_name);
        let old_for_undo = old_path.clone();
        let new_for_op = new_name.clone();
        if let Some((archive, inner)) = crate::archive_view::split_inside(&old_path) {
            if !fe_archive::edit::is_editable(&archive) {
                window.focus(&self.focus_handle, cx);
                open_error_dialog(
                    window,
                    cx,
                    "Read-only archive",
                    "This archive format cannot be modified in place (supported: .zip, .7z, .tar*).",
                );
                return;
            }
            let inner_str = inner.to_string_lossy().replace('\\', "/");
            cx.spawn_in(window, async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let opts = crate::archive_view::options(&archive);
                        let out = fe_archive::edit::rename(
                            &archive,
                            &inner_str,
                            &new_for_op,
                            &opts,
                            &mut |_| {},
                            &|| false,
                        );
                        crate::archive_view::forget(&archive);
                        out
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| match res {
                    Ok(_) => {
                        if let Some(pane) = shell.workspace.pane_mut(pane_id) {
                            pane.active_tab_mut().select_all(&[target_path]);
                        }
                        shell.reload_all_panes(cx);
                        if let Some(next) = next_path {
                            shell.select_single_and_rename(pane_id, next, window, cx);
                        } else {
                            window.focus(&shell.focus_handle, cx);
                        }
                    }
                    Err(err) => {
                        window.focus(&shell.focus_handle, cx);
                        open_error_dialog(window, cx, "Archive rename failed", err.to_string());
                    }
                });
            })
            .detach();
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { fileops::rename(&old_path, &new_for_op) })
                .await;

            let _ = this.update_in(cx, |shell, window, cx| match res {
                Ok(true) => {
                    shell.undo_stack.push(UndoOp::Rename {
                        from: old_for_undo,
                        to: target_path.clone(),
                    });
                    if let Some(pane) = shell.workspace.pane_mut(pane_id) {
                        pane.active_tab_mut().select_all(&[target_path]);
                    }
                    shell.reload_all_panes(cx);
                    if let Some(next) = next_path {
                        shell.select_single_and_rename(pane_id, next, window, cx);
                    } else {
                        window.focus(&shell.focus_handle, cx);
                    }
                }
                Ok(false) => {
                    window.focus(&shell.focus_handle, cx);
                }
                Err(err) => {
                    window.focus(&shell.focus_handle, cx);
                    open_error_dialog(window, cx, "Rename failed", err.to_string());
                }
            });
        })
        .detach();
    }

    fn select_single_and_rename(
        &mut self,
        pane_id: PaneId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            pane.active_tab_mut().select_all(&[path.clone()]);
        }
        self.start_inline_rename_for(pane_id, path, window, cx);
    }

    /// Render the inline rename `Input` if `path` in `pane_id` is currently being renamed.
    /// Pass `fill_width = true` for grid/picture tiles, or `false` for list/column rows so the
    /// textbox sizes to at least the full length of the item name.
    pub(crate) fn render_inline_rename_input(
        &self,
        pane_id: PaneId,
        path: &Path,
        fill_width: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let rename = self.inline_rename.as_ref()?;
        if rename.pane_id != pane_id || rename.path != path {
            return None;
        }
        let current_len = rename.editor.value(cx).chars().count();
        let chars = current_len.max(rename.original_name.chars().count());
        let target_w = ((chars as f32) * 8.2 + 38.0).clamp(160.0, 480.0);

        let bg = cx.theme().background;
        let accent = cx.theme().primary;

        let attach_rename_keys = |el: Stateful<Div>, cx: &Context<Self>| {
            el.capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let mods = ev.keystroke.modifiers;
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.cancel_inline_rename(window, cx);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        window.prevent_default();
                        this.commit_inline_rename(None, window, cx);
                    }
                    "up" if !mods.control && !mods.alt => {
                        cx.stop_propagation();
                        window.prevent_default();
                        if let Some(rename) = &this.inline_rename {
                            rename.editor.move_cursor_start(cx);
                        }
                    }
                    "down" if !mods.control && !mods.alt => {
                        cx.stop_propagation();
                        window.prevent_default();
                        if let Some(rename) = &this.inline_rename {
                            rename.editor.move_cursor_end(cx);
                        }
                    }
                    _ => {}
                }
            }))
        };

        match &rename.editor {
            RenameEditor::Multi(ta) => {
                // Mirror rustyfiles' grid rename: deferred floating auto-grow (1..2 rows)
                // textarea with appearance(false) and exact label font size (12px / 15px lh).
                let box_el = attach_rename_keys(
                    div()
                        .id(("inline-rename-multi", pane_id.0))
                        .absolute()
                        .top(px(-2.0))
                        .left_0()
                        .right_0()
                        .occlude()
                        .rounded(px(4.0))
                        .bg(bg)
                        .border_1()
                        .border_color(accent)
                        .px(px(2.0)),
                    cx,
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.commit_inline_rename(None, window, cx);
                }))
                .child(
                    Textarea::new(ta)
                        .appearance(false)
                        .xsmall()
                        .text_size(px(12.0))
                        .line_height(px(15.0)),
                );
                Some(
                    div()
                        .w_full()
                        .min_h(px(18.0))
                        .relative()
                        .child(deferred(box_el).with_priority(1))
                        .into_any_element(),
                )
            }
            RenameEditor::Single(input) => {
                // Compensate for the 1px border + 4px horizontal padding with negative left margin
                // and tight vertical centering so the text stays on the exact same baseline/x-pos
                // as the label it replaces (zero shift when pressing F2).
                let text_px = if fill_width { px(12.0) } else { px(13.0) };
                let box_el = attach_rename_keys(
                    div()
                        .id(("inline-rename-single", pane_id.0))
                        .flex()
                        .items_center()
                        .h(px(22.0))
                        .rounded(px(4.0))
                        .bg(bg)
                        .border_1()
                        .border_color(accent)
                        .px(px(4.0))
                        .when(!fill_width, |d| d.ml(px(-5.0))),
                    cx,
                )
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.commit_inline_rename(None, window, cx);
                }))
                .child(
                    Input::new(input)
                        .appearance(false)
                        .small()
                        .px_0()
                        .font_family(cx.theme().font_family.clone())
                        .text_size(text_px)
                        .h(px(20.0))
                        .mt(px(-1.0))
                        .cleanable(false),
                );
                let sized = if fill_width {
                    box_el.w_full()
                } else {
                    box_el.w(px(target_w)).max_w_full()
                };
                Some(sized.into_any_element())
            }
        }
    }

    // -------------------------------------------------------------------------
    // Multi-file Batch Rename Dialog
    // -------------------------------------------------------------------------

    pub(crate) fn open_batch_rename_dialog(
        &mut self,
        selected: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if selected.len() < 2 {
            return;
        }
        let pane_id = self.workspace.active_pane_id();
        let parent_dir = match selected[0].parent() {
            Some(p) => p.to_path_buf(),
            None => return,
        };
        if selected.iter().any(|p| p.parent() != Some(parent_dir.as_path())) {
            open_error_dialog(
                window,
                cx,
                "Batch rename",
                "All selected items must be in the same folder.",
            );
            return;
        }

        let selected_set: HashSet<PathBuf> = selected.iter().cloned().collect();
        let entries_map: std::collections::HashMap<PathBuf, &FileEntry> = self
            .listings
            .get(&pane_id)
            .map(|l| l.entries.iter().map(|e| (e.path().to_path_buf(), e)).collect())
            .unwrap_or_default();

        let existing: Vec<String> = self
            .listings
            .get(&pane_id)
            .map(|l| {
                l.entries
                    .iter()
                    .filter(|e| !selected_set.contains(e.path()))
                    .map(|e| e.name().to_string())
                    .collect()
            })
            .unwrap_or_default();

        let items: Vec<RenameItem> = selected
            .iter()
            .map(|p| {
                if let Some(e) = entries_map.get(p) {
                    RenameItem::new(e.name(), e.is_dir(), e.modified_ms())
                        .with_created(e.created_ms())
                } else {
                    let name = p
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    RenameItem::new(name, p.is_dir(), 0)
                }
            })
            .collect();

        open_batch_rename_window(
            BatchRenameRequest {
                shell: cx.entity().downgrade(),
                main_window: window.window_handle(),
                main_bounds: window.bounds(),
                display_bounds: window.display(cx).map(|d| d.visible_bounds()),
                pane_id,
                parent_dir,
                items,
                existing,
            },
            cx,
        );
    }

    pub(crate) fn execute_batch_rename(
        &mut self,
        pane_id: PaneId,
        parent_dir: PathBuf,
        pairs: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if pairs.is_empty() {
            return;
        }
        if self.dry_run {
            self.note_dry_run(
                format!(
                    "Would batch-rename {} item(s) in {}",
                    pairs.len(),
                    parent_dir.display()
                ),
                cx,
            );
            return;
        }

        let pid = std::process::id();
        let steps = plan_batch_rename(&pairs, |i| format!(".fe_rename_tmp_{pid}_{i}"));
        let undo_pairs: Vec<(PathBuf, PathBuf)> = pairs
            .iter()
            .map(|(old, new)| (parent_dir.join(old), parent_dir.join(new)))
            .collect();
        let new_paths: Vec<PathBuf> = undo_pairs.iter().map(|(_, new)| new.clone()).collect();

        cx.spawn_in(window, async move |this, cx| {
            let res: anyhow::Result<()> = cx
                .background_executor()
                .spawn(async move {
                    for step in &steps {
                        let from = parent_dir.join(&step.from);
                        let to = parent_dir.join(&step.to);
                        fileops::rename_no_replace(&from, &to)?;
                    }
                    Ok(())
                })
                .await;

            let _ = this.update_in(cx, |shell, window, cx| match res {
                Ok(()) => {
                    shell
                        .undo_stack
                        .push(UndoOp::BatchRename { pairs: undo_pairs });
                    if let Some(pane) = shell.workspace.pane_mut(pane_id) {
                        pane.active_tab_mut().select_all(&new_paths);
                    }
                    shell.reload_all_panes(cx);
                }
                Err(err) => {
                    shell.reload_all_panes(cx);
                    open_error_dialog(window, cx, "Batch rename failed", err.to_string());
                }
            });
        })
        .detach();
    }
}
