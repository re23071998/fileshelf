//! File operation workflows on `ExplorerShell`: Cut, Copy, Paste, Delete, Undo/Redo,
//! New Folder / Empty File / New Folder from Selection, Properties, Copy as Path,
//! Create Shortcut, Open in Terminal, and Invert Selection.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use fe_core::UndoOp;
use fe_win::{Transfer, clipboard, fileops, shortcut, sta};
use gpui_kit::*;

use crate::dialogs::{
    ConflictAction, ConflictItem, ConflictKind, open_conflict_dialog, open_delete_confirm_dialog,
    open_error_dialog, open_name_input_dialog,
};
use crate::progress_window::{ProgressIconKind, open_progress_window};
use crate::shell::ExplorerShell;

impl ExplorerShell {
    pub(crate) fn toggle_dry_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dry_run = !self.dry_run;
        self.dry_run_clipboard = None;
        self.dry_run_note = self
            .dry_run
            .then(|| "Simulation active — no disk changes".to_string());
        window.set_window_title(if self.dry_run {
            "file-explorer-re [DRY RUN]"
        } else {
            "file-explorer-re"
        });
        cx.notify();
    }

    pub(crate) fn note_dry_run(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let msg = message.into();
        log::info!("[DRY RUN] {msg}");
        self.dry_run_note = Some(msg);
        cx.notify();
    }
    /// Return the currently selected paths in the active pane (ordered by visible display order).
    pub(crate) fn selected_paths_in_active_pane(&self) -> Vec<PathBuf> {
        let pane_id = self.workspace.active_pane_id();
        let tab = self.workspace.active_pane().active_tab();
        let visible = self.visible_entry_paths(pane_id);
        let ordered: Vec<PathBuf> = visible
            .into_iter()
            .filter(|p| tab.selected_paths().contains(p))
            .collect();
        if !ordered.is_empty() {
            return ordered;
        }
        tab.selected_paths().iter().cloned().collect()
    }

    pub(crate) fn pane_active_dir(&self, pane_id: fe_core::PaneId) -> PathBuf {
        if let Some(pane) = self.workspace.pane(pane_id) {
            let tab = pane.active_tab();
            if tab.view_mode() == fe_core::ViewMode::Columns {
                let col = tab.active_column();
                if col > 0 {
                    if let Some(dir) = tab.column_chain().get(col - 1) {
                        return dir.clone();
                    }
                }
            }
            return tab.path().to_path_buf();
        }
        self.workspace.active_pane().active_tab().path().to_path_buf()
    }

    pub(crate) fn active_dir(&self) -> PathBuf {
        self.pane_active_dir(self.workspace.active_pane_id())
    }

    pub(crate) fn invert_selection(&mut self, cx: &mut Context<Self>) {
        let pane_id = self.workspace.active_pane_id();
        let visible = if self.workspace.active_pane().active_tab().view_mode()
            == fe_core::ViewMode::Columns
        {
            let col = self.active_column_for_pane(pane_id);
            self.column_entry_paths(pane_id, col)
        } else {
            self.visible_entry_paths(pane_id)
        };
        if let Some(pane) = self.workspace.pane_mut(pane_id) {
            let tab = pane.active_tab_mut();
            let next: Vec<PathBuf> = visible
                .into_iter()
                .filter(|p| !tab.selected_paths().contains(p))
                .collect();
            tab.select_all(&next);
        }
        self.schedule_preview_upgrade(cx);
        cx.notify();
    }

    pub(crate) fn cut_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths_in_active_pane();
        if paths.is_empty() {
            return;
        }
        self.cut_paths = paths.iter().cloned().collect();
        if self.dry_run {
            let count = paths.len();
            self.dry_run_clipboard = Some((paths, Transfer::Move));
            self.note_dry_run(format!("Cut {count} item(s) (simulated clipboard)"), cx);
            return;
        }
        cx.notify();
        self.put_files_on_clipboard(paths, Transfer::Move, window, cx);
    }

    pub(crate) fn copy_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths_in_active_pane();
        if paths.is_empty() {
            return;
        }
        self.cut_paths.clear();
        if self.dry_run {
            let count = paths.len();
            self.dry_run_clipboard = Some((paths, Transfer::Copy));
            self.note_dry_run(format!("Copied {count} item(s) (simulated clipboard)"), cx);
            return;
        }
        cx.notify();
        self.put_files_on_clipboard(paths, Transfer::Copy, window, cx);
    }

    fn put_files_on_clipboard(
        &mut self,
        paths: Vec<PathBuf>,
        kind: Transfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (tx, rx) = std::sync::mpsc::sync_channel::<anyhow::Result<()>>(1);
        sta::run_clipboard(move |owner| {
            let _ = tx.send(clipboard::set_files(owner, &paths, kind));
        });
        cx.spawn_in(window, async move |_, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { rx.recv().unwrap_or_else(|e| Err(e.into())) })
                .await;
            if let Err(err) = res {
                let _ = cx.update(|window, cx| {
                    open_error_dialog(window, cx, "Clipboard Error", err.to_string());
                });
            }
        })
        .detach();
    }

    pub(crate) fn paste_items(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dest_dir = self.active_dir();
        if self.dry_run {
            if let Some((sources, kind)) = self.dry_run_clipboard.clone() {
                if !sources.is_empty() {
                    self.run_transfer(kind, sources, dest_dir, window, cx);
                }
            } else {
                self.note_dry_run("Paste: simulated clipboard is empty (Ctrl+C/Ctrl+X first)", cx);
            }
            return;
        }
        let (tx, rx) = std::sync::mpsc::sync_channel::<
            anyhow::Result<(Option<(Vec<PathBuf>, Transfer)>, Option<clipboard::Content>)>,
        >(1);
        sta::run_clipboard(move |owner| {
            let files = clipboard::get_files(owner);
            match files {
                Ok(Some(f)) => {
                    let _ = tx.send(Ok((Some(f), None)));
                }
                Ok(None) => match clipboard::get_content(owner) {
                    Ok(content) => {
                        let _ = tx.send(Ok((None, content)));
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                    }
                },
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            let fetched = cx
                .background_executor()
                .spawn(async move { rx.recv().unwrap_or_else(|e| Err(e.into())) })
                .await;

            match fetched {
                Ok((Some((sources, kind)), _)) if !sources.is_empty() => {
                    let _ = this.update_in(cx, |shell, window, cx| {
                        shell.run_transfer(kind, sources, dest_dir, window, cx);
                    });
                }
                Ok((None, Some(content))) => {
                    let dest = dest_dir.clone();
                    let created = cx
                        .background_executor()
                        .spawn(async move { write_clipboard_content(&dest, content) })
                        .await;
                    let _ = this.update_in(cx, |shell, window, cx| match created {
                        Ok(path) => {
                            shell.undo_stack.push(UndoOp::NewItem { path });
                            shell.reload_all_panes(cx);
                        }
                        Err(err) => {
                            open_error_dialog(window, cx, "Paste Failed", err.to_string());
                        }
                    });
                }
                Ok(_) => {}
                Err(err) => {
                    let _ = cx.update(|window, cx| {
                        open_error_dialog(window, cx, "Clipboard Error", err.to_string());
                    });
                }
            }
        })
        .detach();
    }

    pub(crate) fn run_transfer(
        &mut self,
        kind: Transfer,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(err) = fileops::refuse_into_own_folder(&sources, &dest_dir) {
            open_error_dialog(window, cx, "Cannot Complete Transfer", err.to_string());
            return;
        }

        let same_dir = sources.iter().all(|s| s.parent() == Some(dest_dir.as_path()));
        if kind == Transfer::Move && same_dir {
            return;
        }
        if same_dir {
            // Copying into the same folder auto-numbers each copy without prompting.
            let mut reserved = HashSet::new();
            let plan: Vec<(PathBuf, Option<String>)> = sources
                .into_iter()
                .map(|src| {
                    let numbered = unique_numbered_filename(&dest_dir, &src, &mut reserved);
                    (src, Some(numbered))
                })
                .collect();
            self.execute_transfer_plan(kind, plan, dest_dir, window, cx);
            return;
        }

        // Detect top-level file and folder collisions in `dest_dir` before starting.
        let mut conflicts = Vec::new();
        for src in &sources {
            if let Some(name) = src.file_name() {
                let dest = dest_dir.join(name);
                if dest.exists() {
                    let conflict_kind = if src.is_dir() && dest.is_dir() {
                        ConflictKind::Folder
                    } else {
                        ConflictKind::File
                    };
                    conflicts.push(ConflictItem {
                        source: src.clone(),
                        dest,
                        kind: conflict_kind,
                    });
                }
            }
        }

        if conflicts.is_empty() {
            let plan = sources.into_iter().map(|s| (s, None)).collect();
            self.execute_transfer_plan(kind, plan, dest_dir, window, cx);
            return;
        }

        let resolver = PendingTransferConflicts {
            kind,
            sources,
            dest_dir,
            conflicts,
            resolved: Vec::new(),
            apply_all_file: None,
            apply_all_folder: None,
        };
        self.step_conflict_resolution(resolver, window, cx);
    }

    fn step_conflict_resolution(
        &mut self,
        mut pending: PendingTransferConflicts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Auto-resolve any conflicts covered by a previous "Apply to all" choice.
        while pending.resolved.len() < pending.conflicts.len() {
            let idx = pending.resolved.len();
            let kind = pending.conflicts[idx].kind;
            let cached = match kind {
                ConflictKind::File => pending.apply_all_file,
                ConflictKind::Folder => pending.apply_all_folder,
            };
            if let Some(action) = cached {
                pending.resolved.push(action);
            } else {
                break;
            }
        }

        if pending.resolved.len() >= pending.conflicts.len() {
            let mut reserved = HashSet::new();
            let mut plan = Vec::with_capacity(pending.sources.len());
            for src in &pending.sources {
                if let Some(ci) = pending.conflicts.iter().position(|c| &c.source == src) {
                    match pending.resolved[ci] {
                        ConflictAction::Replace | ConflictAction::Merge => {
                            plan.push((src.clone(), None));
                        }
                        ConflictAction::KeepBoth => {
                            let numbered =
                                unique_numbered_filename(&pending.dest_dir, src, &mut reserved);
                            plan.push((src.clone(), Some(numbered)));
                        }
                        ConflictAction::Cancel => {
                            if self.dry_run {
                                self.note_dry_run("Cancelled transfer at conflict prompt", cx);
                            }
                            return;
                        }
                    }
                } else {
                    plan.push((src.clone(), None));
                }
            }
            self.execute_transfer_plan(pending.kind, plan, pending.dest_dir, window, cx);
            return;
        }

        let idx = pending.resolved.len();
        let total = pending.conflicts.len();
        let current = pending.conflicts[idx].clone();
        let remaining_same_kind = pending.conflicts[idx..]
            .iter()
            .filter(|c| c.kind == current.kind)
            .count();
        let show_apply_all = remaining_same_kind > 1;
        let shell_entity = cx.entity().clone();
        let pending_cell = std::rc::Rc::new(std::cell::RefCell::new(Some(pending)));

        open_conflict_dialog(
            window,
            cx,
            current.clone(),
            idx,
            total,
            show_apply_all,
            move |action, apply_all, window, cx| {
                let Some(mut pending) = pending_cell.borrow_mut().take() else {
                    return;
                };
                if action == ConflictAction::Cancel {
                    shell_entity.update(cx, |shell, cx| {
                        if shell.dry_run {
                            shell.note_dry_run("Cancelled transfer at conflict prompt", cx);
                        }
                    });
                    return;
                }
                if apply_all {
                    match current.kind {
                        ConflictKind::File => pending.apply_all_file = Some(action),
                        ConflictKind::Folder => pending.apply_all_folder = Some(action),
                    }
                }
                pending.resolved.push(action);
                shell_entity.update(cx, |shell, cx| {
                    shell.step_conflict_resolution(pending, window, cx);
                });
            },
        );
    }

    fn execute_transfer_plan(
        &mut self,
        kind: Transfer,
        plan: Vec<(PathBuf, Option<String>)>,
        dest_dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if plan.is_empty() {
            return;
        }
        let sources: Vec<PathBuf> = plan.iter().map(|(s, _)| s.clone()).collect();
        let verb = if kind == Transfer::Copy {
            "Copying"
        } else {
            "Moving"
        };
        let dest_name = dest_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dest_dir.to_string_lossy().into_owned());
        let count = sources.len();
        let title = if count == 1 {
            let item_name = sources[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| sources[0].to_string_lossy().into_owned());
            format!("{verb} \"{item_name}\" to \"{dest_name}\"")
        } else {
            format!("{verb} {count} items to \"{dest_name}\"")
        };
        let icon_kind = match kind {
            Transfer::Copy => ProgressIconKind::Copy,
            Transfer::Move => ProgressIconKind::Move,
        };
        let icon_path = (count == 1).then(|| sources[0].clone());
        let subtitle = "Calculating…".to_string();
        let progress = open_progress_window(icon_kind, icon_path, title, subtitle, cx);
        let tracker = progress.into_tracker();
        let tracker_for_results = tracker.clone();

        if self.dry_run {
            let dest_display = dest_dir.display().to_string();
            let renamed_count = plan.iter().filter(|(_, n)| n.is_some()).count();
            cx.spawn_in(window, async move |this, cx| {
                let completed = cx
                    .background_executor()
                    .spawn(async move { simulate_tracked_op(&sources, &tracker) })
                    .await;
                progress.finish();
                let _ = this.update_in(cx, |shell, _, cx| {
                    if kind == Transfer::Move {
                        shell.cut_paths.clear();
                    }
                    let summary = if completed {
                        if renamed_count > 0 {
                            format!(
                                "Would {} {count} item(s) to {dest_display} ({renamed_count} numbered)",
                                verb.to_lowercase()
                            )
                        } else {
                            format!(
                                "Would {} {count} item(s) to {dest_display}",
                                verb.to_lowercase()
                            )
                        }
                    } else {
                        format!("Cancelled simulated {}", verb.to_lowercase())
                    };
                    shell.note_dry_run(summary, cx);
                });
            })
            .detach();
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    fileops::transfer_tracked_plan(kind, &plan, &dest_dir, tracker)
                })
                .await;
            progress.finish();

            let pairs = tracker_for_results
                .results
                .lock()
                .map(|v| v.clone())
                .unwrap_or_default();

            let _ = this.update_in(cx, |shell, window, cx| {
                if kind == Transfer::Move {
                    shell.cut_paths.clear();
                }
                match result {
                    Ok(_) => {
                        if !pairs.is_empty() {
                            match kind {
                                Transfer::Copy => {
                                    let created = pairs.into_iter().map(|(_, dst)| dst).collect();
                                    shell.undo_stack.push(UndoOp::Copy { created });
                                }
                                Transfer::Move => {
                                    shell.undo_stack.push(UndoOp::Move { pairs });
                                }
                            }
                        }
                        shell.reload_all_panes(cx);
                    }
                    Err(err) => {
                        shell.reload_all_panes(cx);
                        open_error_dialog(window, cx, format!("{verb} Failed"), err.to_string());
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn request_delete(
        &mut self,
        permanent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = self.selected_paths_in_active_pane();
        if paths.is_empty() {
            return;
        }
        let shell_entity = cx.entity().clone();
        let paths_for_op = paths.clone();
        open_delete_confirm_dialog(window, cx, paths, permanent, move |window, cx| {
            let paths = paths_for_op.clone();
            shell_entity.update(cx, |shell, cx| {
                shell.execute_delete(paths, permanent, window, cx);
            });
        });
    }

    fn execute_delete(
        &mut self,
        paths: Vec<PathBuf>,
        permanent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = paths.len();
        let title = if permanent {
            if count == 1 {
                let item_name = paths[0]
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| paths[0].to_string_lossy().into_owned());
                format!("Deleting \"{item_name}\"")
            } else {
                format!("Deleting {count} items")
            }
        } else if count == 1 {
            let item_name = paths[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| paths[0].to_string_lossy().into_owned());
            format!("Recycling \"{item_name}\"")
        } else {
            format!("Recycling {count} items")
        };
        let icon_kind = if permanent {
            ProgressIconKind::PermanentDelete
        } else {
            ProgressIconKind::Recycle
        };
        let icon_path = (count == 1).then(|| paths[0].clone());
        let progress = open_progress_window(icon_kind, icon_path, title, "Preparing…", cx);
        let tracker = progress.into_tracker();
        let tracker_for_results = tracker.clone();

        if self.dry_run {
            cx.spawn_in(window, async move |this, cx| {
                let completed = cx
                    .background_executor()
                    .spawn(async move { simulate_tracked_op(&paths, &tracker) })
                    .await;
                progress.finish();
                let _ = this.update_in(cx, |shell, _, cx| {
                    let kind_str = if permanent {
                        "permanently delete"
                    } else {
                        "recycle"
                    };
                    let summary = if completed {
                        format!("Would {kind_str} {count} item(s)")
                    } else {
                        format!("Cancelled simulated {kind_str}")
                    };
                    shell.note_dry_run(summary, cx);
                });
            })
            .detach();
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { fileops::delete_tracked(&paths, permanent, tracker) })
                .await;
            progress.finish();

            let pairs = tracker_for_results
                .results
                .lock()
                .map(|v| v.clone())
                .unwrap_or_default();

            let _ = this.update_in(cx, |shell, window, cx| match result {
                Ok(_) => {
                    if !permanent && !pairs.is_empty() {
                        shell.undo_stack.push(UndoOp::Recycle { pairs });
                    }
                    shell.reload_all_panes(cx);
                }
                Err(err) => {
                    shell.reload_all_panes(cx);
                    open_error_dialog(window, cx, "Delete Failed", err.to_string());
                }
            });
        })
        .detach();
    }

    pub(crate) fn undo_last_op(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dry_run {
            self.note_dry_run("Would undo last file operation", cx);
            return;
        }
        let Some(op) = self.undo_stack.pop_undo() else {
            return;
        };
        let op_for_redo = op.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { apply_undo(&op) })
                .await;
            let _ = this.update_in(cx, |shell, window, cx| match res {
                Ok(()) => {
                    shell.undo_stack.push_redo(op_for_redo);
                    shell.reload_all_panes(cx);
                }
                Err(err) => {
                    shell.undo_stack.push_undo_only(op_for_redo);
                    open_error_dialog(window, cx, "Undo Failed", err.to_string());
                }
            });
        })
        .detach();
    }

    pub(crate) fn redo_last_op(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dry_run {
            self.note_dry_run("Would redo last file operation", cx);
            return;
        }
        let Some(op) = self.undo_stack.pop_redo() else {
            return;
        };
        let op_for_undo = op.clone();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { apply_redo(&op) })
                .await;
            let _ = this.update_in(cx, |shell, window, cx| match res {
                Ok(updated) => {
                    shell.undo_stack.push_undo_only(updated.unwrap_or(op_for_undo));
                    shell.reload_all_panes(cx);
                }
                Err(err) => {
                    shell.undo_stack.push_redo(op_for_undo);
                    open_error_dialog(window, cx, "Redo Failed", err.to_string());
                }
            });
        })
        .detach();
    }

    pub(crate) fn prompt_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.active_dir();
        let shell_entity = cx.entity().clone();
        open_name_input_dialog(
            window,
            cx,
            "New Folder",
            "Folder name",
            "New folder",
            "Create",
            move |name, window, cx| {
                let dir = dir.clone();
                let shell_entity = shell_entity.clone();
                if shell_entity.read(cx).dry_run {
                    shell_entity.update(cx, |shell, cx| {
                        shell.note_dry_run(
                            format!("Would create folder \"{}\" in {}", name, dir.display()),
                            cx,
                        );
                    });
                    return;
                }
                window
                    .spawn(cx, async move |cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move { fileops::new_folder(&dir, &name) })
                        .await;
                    let _ = cx.update(|window, cx| match res {
                        Ok(created) => {
                            shell_entity.update(cx, |shell, cx| {
                                shell.undo_stack.push(UndoOp::NewItem { path: created });
                                shell.reload_all_panes(cx);
                            });
                        }
                        Err(err) => {
                            open_error_dialog(window, cx, "New Folder Failed", err.to_string());
                        }
                    });
                })
                .detach();
            },
        );
    }

    pub(crate) fn prompt_new_empty_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.active_dir();
        let shell_entity = cx.entity().clone();
        open_name_input_dialog(
            window,
            cx,
            "New Empty File",
            "File name",
            "New Text Document",
            "Create",
            move |name, window, cx| {
                let dir = dir.clone();
                let shell_entity = shell_entity.clone();
                if shell_entity.read(cx).dry_run {
                    shell_entity.update(cx, |shell, cx| {
                        shell.note_dry_run(
                            format!("Would create file \"{}\" in {}", name, dir.display()),
                            cx,
                        );
                    });
                    return;
                }
                window
                    .spawn(cx, async move |cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            if name.contains('.') {
                                let target = dir.join(&name);
                                std::fs::OpenOptions::new()
                                    .write(true)
                                    .create_new(true)
                                    .open(&target)?;
                                Ok(target)
                            } else {
                                fileops::new_text_file(&dir, &name)
                            }
                        })
                        .await;
                    let _ = cx.update(|window, cx| match res {
                        Ok(created) => {
                            shell_entity.update(cx, |shell, cx| {
                                shell.undo_stack.push(UndoOp::NewItem { path: created });
                                shell.reload_all_panes(cx);
                            });
                        }
                        Err(err) => {
                            open_error_dialog(window, cx, "New File Failed", err.to_string());
                        }
                    });
                })
                .detach();
            },
        );
    }

    pub(crate) fn prompt_new_folder_from_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.selected_paths_in_active_pane();
        if selected.len() < 2 {
            return;
        }
        let dir = self.active_dir();
        let shell_entity = cx.entity().clone();
        open_name_input_dialog(
            window,
            cx,
            "New Folder from Selection",
            "Folder name",
            "New folder",
            "Create & Move",
            move |name, window, cx| {
                let dir = dir.clone();
                let selected = selected.clone();
                let shell_entity = shell_entity.clone();
                if shell_entity.read(cx).dry_run {
                    let target = dir.join(&name);
                    shell_entity.update(cx, |shell, cx| {
                        shell.run_transfer(Transfer::Move, selected, target, window, cx);
                    });
                    return;
                }
                window
                    .spawn(cx, async move |cx| {
                    let created = cx
                        .background_executor()
                        .spawn(async move { fileops::new_folder(&dir, &name) })
                        .await;
                    let _ = cx.update(|window, cx| match created {
                        Ok(folder) => {
                            shell_entity.update(cx, |shell, cx| {
                                shell.run_transfer(Transfer::Move, selected, folder, window, cx);
                            });
                        }
                        Err(err) => {
                            open_error_dialog(window, cx, "New Folder Failed", err.to_string());
                        }
                    });
                })
                .detach();
            },
        );
    }

    pub(crate) fn copy_selection_as_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths_in_active_pane();
        if paths.is_empty() {
            paths.push(self.active_dir());
        }
        let text = paths
            .iter()
            .map(|p| format!("\"{}\"", p.to_string_lossy()))
            .collect::<Vec<_>>()
            .join("\r\n");

        let (tx, rx) = std::sync::mpsc::sync_channel::<anyhow::Result<()>>(1);
        sta::run_clipboard(move |owner| {
            let _ = tx.send(clipboard::set_text(owner, &text));
        });
        cx.spawn_in(window, async move |_, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { rx.recv().unwrap_or_else(|e| Err(e.into())) })
                .await;
            if let Err(err) = res {
                let _ = cx.update(|window, cx| {
                    open_error_dialog(window, cx, "Copy Path Failed", err.to_string());
                });
            }
        })
        .detach();
    }

    pub(crate) fn show_properties(&mut self) {
        let selected = self.selected_paths_in_active_pane();
        if let Some(first) = selected.first() {
            fe_win::properties(first);
        } else {
            fe_win::properties(&self.active_dir());
        }
    }

    pub(crate) fn create_shortcut_for_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.selected_paths_in_active_pane();
        if selected.is_empty() {
            return;
        }
        if self.dry_run {
            self.note_dry_run(
                format!(
                    "Would create {} shortcut(s) in {}",
                    selected.len(),
                    self.active_dir().display()
                ),
                cx,
            );
            return;
        }
        let dir = self.active_dir();
        cx.spawn_in(window, async move |this, cx| {
            let res: anyhow::Result<Vec<PathBuf>> = cx
                .background_executor()
                .spawn(async move {
                    let mut created = Vec::new();
                    for item in &selected {
                        created.push(shortcut::create_shortcut_in(&dir, item)?);
                    }
                    Ok(created)
                })
                .await;
            let _ = this.update_in(cx, |shell, window, cx| match res {
                Ok(links) => {
                    for path in links {
                        shell.undo_stack.push(UndoOp::NewItem { path });
                    }
                    shell.reload_all_panes(cx);
                }
                Err(err) => {
                    open_error_dialog(window, cx, "Create Shortcut Failed", err.to_string());
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_active_in_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = {
            let selected = self.selected_paths_in_active_pane();
            if selected.len() == 1 && selected[0].is_dir() {
                selected[0].clone()
            } else {
                self.active_dir()
            }
        };
        if let Err(err) = fe_win::open_in_terminal(&target) {
            open_error_dialog(window, cx, "Open in Terminal Failed", err.to_string());
        }
    }
}

struct PendingTransferConflicts {
    kind: Transfer,
    sources: Vec<PathBuf>,
    dest_dir: PathBuf,
    conflicts: Vec<ConflictItem>,
    resolved: Vec<ConflictAction>,
    apply_all_file: Option<ConflictAction>,
    apply_all_folder: Option<ConflictAction>,
}

/// Compute a unique numbered filename (`name (2).ext`, `name (3).ext`, …) inside `dest_dir`,
/// also avoiding names already reserved by earlier items in the same transfer batch.
fn unique_numbered_filename(dest_dir: &Path, src: &Path, reserved: &mut HashSet<String>) -> String {
    let is_dir = src.is_dir();
    let (stem, ext) = if is_dir {
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Folder".to_string());
        (name, String::new())
    } else {
        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "File".to_string());
        let ext = src
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        (stem, ext)
    };

    for i in 2u32.. {
        let candidate = format!("{stem} ({i}){ext}");
        let key = candidate.to_lowercase();
        if !reserved.contains(&key) && !dest_dir.join(&candidate).exists() {
            reserved.insert(key);
            return candidate;
        }
    }
    unreachable!()
}

fn simulate_tracked_op(items: &[PathBuf], tracker: &std::sync::Arc<fe_win::Tracker>) -> bool {
    let steps_per_item = 15u32;
    let total_steps = (items.len().max(1) as u32) * steps_per_item;
    let fake_bytes_per_item = 16 * 1024 * 1024u64; // 16 MiB simulated per item
    let total_bytes = (items.len().max(1) as u64) * fake_bytes_per_item;
    let mut done_steps = 0u32;

    for item in items {
        let name = item
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| item.to_string_lossy().into_owned());
        (tracker.on_progress)(total_steps, done_steps, Some(name));

        for _ in 0..steps_per_item {
            while tracker.paused.load(Ordering::Relaxed) && !tracker.cancel.load(Ordering::Relaxed)
            {
                std::thread::sleep(Duration::from_millis(80));
            }
            if tracker.cancel.load(Ordering::Relaxed) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(75));
            done_steps += 1;
            let done_bytes = (total_bytes * done_steps as u64) / total_steps as u64;
            tracker.bytes.set(done_bytes, total_bytes);
            (tracker.on_progress)(total_steps, done_steps, None);
        }
    }
    true
}

fn write_clipboard_content(dest_dir: &PathBuf, content: clipboard::Content) -> anyhow::Result<PathBuf> {
    match content {
        clipboard::Content::Text(text) => {
            let path = fileops::unique_name(dest_dir, "Pasted Text", ".txt");
            std::fs::write(&path, text.as_bytes())?;
            Ok(path)
        }
        clipboard::Content::Png(bytes) => {
            let path = fileops::unique_name(dest_dir, "Pasted Image", ".png");
            std::fs::write(&path, &bytes)?;
            Ok(path)
        }
        clipboard::Content::Rgba { w, h, rgba } => {
            let path = fileops::unique_name(dest_dir, "Pasted Image", ".png");
            let img = image::RgbaImage::from_raw(w, h, rgba)
                .ok_or_else(|| anyhow::anyhow!("invalid clipboard image dimensions"))?;
            img.save(&path)?;
            Ok(path)
        }
    }
}

fn apply_undo(op: &UndoOp) -> anyhow::Result<()> {
    match op {
        UndoOp::Rename { from, to } => {
            let orig_name = from
                .file_name()
                .ok_or_else(|| anyhow::anyhow!("invalid original name"))?
                .to_string_lossy();
            fileops::rename(to, &orig_name)?;
            Ok(())
        }
        UndoOp::BatchRename { pairs } => {
            for (from, to) in pairs.iter().rev() {
                if let Some(orig) = from.file_name() {
                    fileops::rename(to, &orig.to_string_lossy())?;
                }
            }
            Ok(())
        }
        UndoOp::Copy { created } => {
            fileops::delete(created, false)?;
            Ok(())
        }
        UndoOp::Move { pairs } => {
            for (orig, moved) in pairs.iter().rev() {
                if let Some(parent) = orig.parent() {
                    fileops::transfer(Transfer::Move, std::slice::from_ref(moved), parent)?;
                }
            }
            Ok(())
        }
        UndoOp::NewItem { path } => {
            fileops::delete(std::slice::from_ref(path), false)?;
            Ok(())
        }
        UndoOp::Recycle { pairs } => {
            for (orig, recycled) in pairs.iter().rev() {
                if let Some(parent) = orig.parent() {
                    fileops::transfer(Transfer::Move, std::slice::from_ref(recycled), parent)?;
                }
            }
            Ok(())
        }
    }
}

fn apply_redo(op: &UndoOp) -> anyhow::Result<Option<UndoOp>> {
    match op {
        UndoOp::Rename { from, to } => {
            let new_name = to
                .file_name()
                .ok_or_else(|| anyhow::anyhow!("invalid target name"))?
                .to_string_lossy();
            fileops::rename(from, &new_name)?;
            Ok(None)
        }
        UndoOp::BatchRename { pairs } => {
            for (from, to) in pairs {
                if let Some(new_name) = to.file_name() {
                    fileops::rename(from, &new_name.to_string_lossy())?;
                }
            }
            Ok(None)
        }
        UndoOp::Move { pairs } => {
            for (orig, dest) in pairs {
                if let Some(parent) = dest.parent() {
                    fileops::transfer(Transfer::Move, std::slice::from_ref(orig), parent)?;
                }
            }
            Ok(None)
        }
        UndoOp::Recycle { pairs } => {
            let sources: Vec<PathBuf> = pairs.iter().map(|(orig, _)| orig.clone()).collect();
            fileops::delete(&sources, false)?;
            Ok(None)
        }
        UndoOp::Copy { .. } | UndoOp::NewItem { .. } => {
            anyhow::bail!("Redoing this operation is not supported")
        }
    }
}
