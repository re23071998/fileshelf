//! File operation workflows on `ExplorerShell`: Cut, Copy, Paste, Delete, Undo/Redo,
//! New Folder / Empty File / New Folder from Selection, Properties, Copy as Path,
//! Create Shortcut, Open in Terminal, and Invert Selection.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use fe_core::UndoOp;
use fe_win::{Transfer, TransferItem, clipboard, fileops, shortcut, sta};
use gpui_kit::*;

use crate::dialogs::{
    ConflictAction, ConflictItem, ConflictKind, open_confirm_dialog, open_conflict_dialog,
    open_delete_confirm_dialog, open_error_dialog, open_file_op_error_dialog, open_in_use_dialog,
    open_low_disk_dialog, open_name_input_dialog, open_new_folder_dialog,
    open_too_large_for_recycle_dialog,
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
            "Fileshelf [DRY RUN]"
        } else {
            "Fileshelf"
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
        if !self.allows_multi_select() {
            return;
        }
        let pane_id = self.workspace.active_pane_id();
        let before = self.snapshot_selection(pane_id);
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
        self.record_selection_undo(pane_id, before);
        self.schedule_preview_upgrade(cx);
        cx.notify();
    }

    pub(crate) fn cut_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths_in_active_pane();
        self.cut_paths_to_clipboard(paths, window, cx);
    }

    pub(crate) fn cut_paths_to_clipboard(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        self.copy_paths_to_clipboard(paths, window, cx);
    }

    pub(crate) fn copy_paths_to_clipboard(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        self.cut_paths.clear();
        self.cut_clipboard_seq = None;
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
        let (tx, rx) = std::sync::mpsc::sync_channel::<anyhow::Result<u32>>(1);
        sta::run_clipboard(move |owner| {
            let res = clipboard::set_files(owner, &paths, kind).map(|()| clipboard::sequence());
            let _ = tx.send(res);
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { rx.recv().unwrap_or_else(|e| Err(e.into())) })
                .await;
            match res {
                Ok(seq) if kind == Transfer::Move => {
                    let _ = this.update(cx, |shell, _| {
                        if !shell.cut_paths.is_empty() {
                            shell.cut_clipboard_seq = Some(seq);
                        }
                    });
                }
                Ok(_) => {}
                Err(err) => {
                    let _ = cx.update(|window, cx| {
                        open_error_dialog(window, cx, "Clipboard error", err.to_string());
                    });
                }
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
                            shell.undo_stack.push(UndoOp::NewItem { path: path.clone() });
                            shell.select_paths_in_dir(&dest_dir, vec![path], cx);
                            shell.reload_all_panes(cx);
                        }
                        Err(err) => {
                            open_error_dialog(window, cx, "Paste failed", err.to_string());
                        }
                    });
                }
                Ok(_) => {}
                Err(err) => {
                    let _ = cx.update(|window, cx| {
                        open_error_dialog(window, cx, "Clipboard error", err.to_string());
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
        // 1. Adding disk files into an open editable archive (paste or DnD).
        if let Some((archive, inner_dir)) = crate::archive_view::split(&dest_dir) {
            if !fe_archive::edit::is_editable(&archive) {
                open_error_dialog(
                    window,
                    cx,
                    "Read-only archive",
                    "This archive format cannot be modified in place (supported: .zip, .7z, .tar*).",
                );
                return;
            }
            let inner_str = inner_dir.to_string_lossy().replace('\\', "/");
            let count = sources.len();
            let title = format!("Adding {count} item(s) to archive");
            let progress = open_progress_window(
                ProgressIconKind::Copy,
                Some(archive.clone()),
                title,
                "Updating archive…",
                cx,
            );
            let cancel = progress.into_tracker().cancel.clone();
            let added_paths: Vec<PathBuf> = sources
                .iter()
                .filter_map(|s| s.file_name().map(|n| dest_dir.join(n)))
                .collect();
            let dest_for_sel = dest_dir.clone();
            cx.spawn_in(window, async move |this, cx| {
                let archive_bg = archive.clone();
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let opts = crate::archive_view::options(&archive_bg);
                        let out = fe_archive::edit::add(
                            &archive_bg,
                            &sources,
                            &inner_str,
                            &opts,
                            &mut |_| {},
                            &|| cancel.load(Ordering::Relaxed),
                        );
                        crate::archive_view::forget(&archive_bg);
                        out
                    })
                    .await;
                progress.finish();
                let _ = this.update_in(cx, |shell, window, cx| match res {
                    Ok(_) => {
                        shell.select_paths_in_dir(&dest_for_sel, added_paths, cx);
                        shell.reload_all_panes(cx);
                    }
                    Err(err) => {
                        shell.reload_all_panes(cx);
                        open_error_dialog(window, cx, "Archive edit failed", err.to_string());
                    }
                });
            })
            .detach();
            return;
        }

        // 2. Extracting archive members out to a disk folder (always Copy).
        let archive_members: Vec<(PathBuf, PathBuf)> = sources
            .iter()
            .filter_map(|p| crate::archive_view::split_inside(p))
            .collect();
        if !archive_members.is_empty() && archive_members.len() == sources.len() {
            let archive = archive_members[0].0.clone();
            if archive_members.iter().all(|(a, _)| a == &archive) {
                let inners: Vec<PathBuf> = archive_members.into_iter().map(|(_, i)| i).collect();
                let count = inners.len();
                let progress = open_progress_window(
                    ProgressIconKind::Copy,
                    Some(archive.clone()),
                    format!("Extracting {count} item(s)"),
                    "Extracting from archive…",
                    cx,
                );
                let dest_for_sel = dest_dir.clone();
                cx.spawn_in(window, async move |this, cx| {
                    let res = cx
                        .background_executor()
                        .spawn(async move {
                            crate::archive_view::extract_members_to_dir(
                                &archive, &inners, &dest_dir,
                            )
                        })
                        .await;
                    progress.finish();
                    let _ = this.update_in(cx, |shell, window, cx| match res {
                        Ok(created) => {
                            if !created.is_empty() {
                                shell.undo_stack.push(UndoOp::Copy {
                                    created: created.clone(),
                                });
                                shell.select_paths_in_dir(&dest_for_sel, created, cx);
                            }
                            shell.reload_all_panes(cx);
                        }
                        Err(err) => {
                            shell.reload_all_panes(cx);
                            open_error_dialog(window, cx, "Extract failed", err.to_string());
                        }
                    });
                })
                .detach();
                return;
            }
        }

        if let Err(err) = fileops::refuse_into_own_folder(&sources, &dest_dir) {
            open_error_dialog(window, cx, "Cannot complete transfer", err.to_string());
            return;
        }

        let same_dir = sources.iter().all(|s| s.parent() == Some(dest_dir.as_path()));
        if kind == Transfer::Move && same_dir {
            return;
        }
        if same_dir {
            // Copying into the same folder auto-numbers each copy without prompting.
            let mut reserved = HashSet::new();
            let count = sources.len();
            let items: Vec<TransferItem> = sources
                .into_iter()
                .map(|src| {
                    let numbered = unique_numbered_filename(&dest_dir, &src, &mut reserved);
                    TransferItem {
                        source: src,
                        dest_dir: dest_dir.clone(),
                        new_name: Some(numbered),
                    }
                })
                .collect();
            self.execute_transfer_items(kind, items, Vec::new(), dest_dir, count, window, cx);
            return;
        }

        // Partition top-level sources into non-conflicting items and collisions.
        let original_count = sources.len();
        let mut ready_items = Vec::new();
        let mut conflicts = VecDeque::new();
        for src in sources {
            if let Some(name) = src.file_name() {
                let dest = dest_dir.join(name);
                if dest.exists() {
                    let conflict_kind = if is_real_dir(&src) && is_real_dir(&dest) {
                        ConflictKind::Folder
                    } else {
                        ConflictKind::File
                    };
                    conflicts.push_back(ConflictItem {
                        source: src,
                        dest,
                        kind: conflict_kind,
                        rel_folder: None,
                    });
                    continue;
                }
            }
            ready_items.push(TransferItem {
                source: src,
                dest_dir: dest_dir.clone(),
                new_name: None,
            });
        }

        if conflicts.is_empty() {
            self.execute_transfer_items(
                kind,
                ready_items,
                Vec::new(),
                dest_dir,
                original_count,
                window,
                cx,
            );
            return;
        }

        let total_seen = conflicts.len();
        let resolver = PendingTransferConflicts {
            kind,
            dest_dir,
            original_count,
            ready_items,
            cleanup_empty_dirs: Vec::new(),
            reserved_per_dir: HashMap::new(),
            conflicts,
            resolved_count: 0,
            total_seen,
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
        while let Some(front) = pending.conflicts.front() {
            let cached = match front.kind {
                ConflictKind::File => pending.apply_all_file,
                ConflictKind::Folder => pending.apply_all_folder,
            };
            let Some(action) = cached else {
                break;
            };
            let conflict = pending.conflicts.pop_front().unwrap();
            if action == ConflictAction::Cancel {
                if self.dry_run {
                    self.note_dry_run("Cancelled transfer at conflict prompt", cx);
                }
                return;
            }
            pending.apply_decision(conflict, action);
        }

        let Some(current) = pending.conflicts.pop_front() else {
            self.execute_transfer_items(
                pending.kind,
                pending.ready_items,
                pending.cleanup_empty_dirs,
                pending.dest_dir,
                pending.original_count,
                window,
                cx,
            );
            return;
        };

        let idx = pending.resolved_count;
        let total = pending.total_seen;
        let remaining_same_kind = 1 + pending
            .conflicts
            .iter()
            .filter(|c| c.kind == current.kind)
            .count();
        let show_apply_all = remaining_same_kind > 1;
        let shell_entity = cx.entity().clone();
        let pending_cell = std::rc::Rc::new(std::cell::RefCell::new(Some(pending)));
        let current_for_cb = current.clone();

        open_conflict_dialog(
            window,
            cx,
            current,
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
                    match current_for_cb.kind {
                        ConflictKind::File => pending.apply_all_file = Some(action),
                        ConflictKind::Folder => pending.apply_all_folder = Some(action),
                    }
                }
                pending.apply_decision(current_for_cb.clone(), action);
                shell_entity.update(cx, |shell, cx| {
                    shell.step_conflict_resolution(pending, window, cx);
                });
            },
        );
    }

    fn execute_transfer_items(
        &mut self,
        kind: Transfer,
        items: Vec<TransferItem>,
        cleanup_empty_dirs: Vec<PathBuf>,
        dest_dir: PathBuf,
        original_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() && cleanup_empty_dirs.is_empty() {
            return;
        }
        let sources: Vec<PathBuf> = items.iter().map(|it| it.source.clone()).collect();
        let verb = if kind == Transfer::Copy {
            "Copying"
        } else {
            "Moving"
        };
        let dest_name = dest_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dest_dir.to_string_lossy().into_owned());
        let count = original_count.max(items.len());
        let title = if count == 1 && !sources.is_empty() {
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
        let icon_path = (count == 1).then(|| sources.first().cloned()).flatten();
        let subtitle = "Calculating…".to_string();
        let progress = open_progress_window(icon_kind, icon_path, title, subtitle, cx);
        let mut tracker = progress.into_tracker();
        if !self.dry_run {
            if let Some(t) = std::sync::Arc::get_mut(&mut tracker) {
                attach_resilience_callbacks(t, progress.waiting_for_prompt.clone(), window, cx);
            }
        }
        let tracker_for_results = tracker.clone();

        if self.dry_run {
            let dest_display = dest_dir.display().to_string();
            let renamed_count = items.iter().filter(|it| it.new_name.is_some()).count();
            cx.spawn_in(window, async move |this, cx| {
                let completed = cx
                    .background_executor()
                    .spawn(async move { simulate_tracked_op(&sources, &tracker) })
                    .await;
                progress.finish();
                let _ = this.update_in(cx, |shell, _, cx| {
                    if kind == Transfer::Move {
                        shell.cut_paths.clear();
                        shell.cut_clipboard_seq = None;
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

        let dest_for_sel = dest_dir.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    fileops::transfer_tracked_items(kind, &items, &cleanup_empty_dirs, tracker)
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
                    shell.cut_clipboard_seq = None;
                }
                match result {
                    Ok(_) => {
                        let created_paths: Vec<PathBuf> =
                            pairs.iter().map(|(_, dst)| dst.clone()).collect();
                        if !pairs.is_empty() {
                            match kind {
                                Transfer::Copy => {
                                    shell.undo_stack.push(UndoOp::Copy {
                                        created: created_paths.clone(),
                                    });
                                }
                                Transfer::Move => {
                                    shell.undo_stack.push(UndoOp::Move { pairs });
                                }
                            }
                        }
                        if !created_paths.is_empty() {
                            shell.select_paths_in_dir(&dest_for_sel, created_paths, cx);
                        }
                        shell.reload_all_panes(cx);
                    }
                    Err(err) => {
                        shell.reload_all_panes(cx);
                        if err.downcast_ref::<fe_win::UserCancelled>().is_none() {
                            open_error_dialog(window, cx, format!("{verb} failed"), err.to_string());
                        }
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
        self.request_delete_paths(paths, permanent, window, cx);
    }

    pub(crate) fn request_delete_paths(
        &mut self,
        paths: Vec<PathBuf>,
        permanent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        if fe_core::VirtualLocation::from_path(
            self.workspace.active_pane().active_tab().path(),
        ) == Some(fe_core::VirtualLocation::RecycleBin)
        {
            let keys: Vec<String> = paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            self.delete_recycle_items_permanently(keys, window, cx);
            return;
        }
        // Deleting items inside an editable archive.
        let archive_members: Vec<(PathBuf, PathBuf)> = paths
            .iter()
            .filter_map(|p| crate::archive_view::split_inside(p))
            .collect();
        if !archive_members.is_empty() && archive_members.len() == paths.len() {
            let archive = archive_members[0].0.clone();
            if archive_members.iter().all(|(a, _)| a == &archive) {
                if !fe_archive::edit::is_editable(&archive) {
                    open_error_dialog(
                        window,
                        cx,
                        "Read-only archive",
                        "This archive format cannot be modified in place (supported: .zip, .7z, .tar*).",
                    );
                    return;
                }
                let inners: Vec<String> = archive_members
                    .into_iter()
                    .map(|(_, i)| i.to_string_lossy().replace('\\', "/"))
                    .collect();
                let count = inners.len();
                let shell_entity = cx.entity().clone();
                open_confirm_dialog(
                    window,
                    cx,
                    "Delete from archive",
                    format!("Permanently remove {count} item(s) from this archive?"),
                    "Delete",
                    true,
                    move |window, cx| {
                        let archive = archive.clone();
                        let inners = inners.clone();
                        let shell = shell_entity.clone();
                        window
                            .spawn(cx, async move |cx| {
                                let res = cx
                                    .background_executor()
                                    .spawn(async move {
                                        let opts = crate::archive_view::options(&archive);
                                        let out = fe_archive::edit::delete(
                                            &archive,
                                            &inners,
                                            &opts,
                                            &mut |_| {},
                                            &|| false,
                                        );
                                        crate::archive_view::forget(&archive);
                                        out
                                    })
                                    .await;
                                let _ = shell.update_in(cx, |s, window, cx| match res {
                                    Ok(_) => s.reload_all_panes(cx),
                                    Err(err) => {
                                        s.reload_all_panes(cx);
                                        open_error_dialog(
                                            window,
                                            cx,
                                            "Archive delete failed",
                                            err.to_string(),
                                        );
                                    }
                                });
                            })
                            .detach();
                    },
                );
                return;
            }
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

    pub(crate) fn restore_recycle_items(
        &mut self,
        keys: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if keys.is_empty() {
            return;
        }
        if self.dry_run {
            let n = keys.len();
            self.note_dry_run(format!("Would restore {n} item(s) from Recycle Bin"), cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { fe_win::recycle::restore_by_keys(&keys) })
                .await;
            let _ = this.update_in(cx, |shell, window, cx| match res {
                Ok(()) => shell.reload_all_panes(cx),
                Err(err) => {
                    shell.reload_all_panes(cx);
                    open_error_dialog(window, cx, "Restore failed", err.to_string());
                }
            });
        })
        .detach();
    }

    pub(crate) fn restore_all_recycle_bin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dry_run {
            self.note_dry_run("Would restore all items from Recycle Bin", cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { fe_win::recycle::restore_all() })
                .await;
            let _ = this.update_in(cx, |shell, window, cx| match res {
                Ok(()) => shell.reload_all_panes(cx),
                Err(err) => {
                    shell.reload_all_panes(cx);
                    open_error_dialog(window, cx, "Restore all failed", err.to_string());
                }
            });
        })
        .detach();
    }

    pub(crate) fn empty_recycle_bin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dry_run {
            self.note_dry_run("Would empty the Recycle Bin", cx);
            return;
        }
        let shell_entity = cx.entity().clone();
        open_confirm_dialog(
            window,
            cx,
            "Empty Recycle Bin",
            "Are you sure you want to permanently delete all items in the Recycle Bin?",
            "Empty Recycle Bin",
            true,
            move |window, cx| {
                let shell = shell_entity.clone();
                window
                    .spawn(cx, async move |cx| {
                        let res = cx
                            .background_executor()
                            .spawn(async move { fe_win::recycle::empty(false) })
                            .await;
                        let _ = shell.update_in(cx, |s, window, cx| match res {
                            Ok(()) => s.reload_all_panes(cx),
                            Err(err) => {
                                s.reload_all_panes(cx);
                                open_error_dialog(
                                    window,
                                    cx,
                                    "Empty Recycle Bin failed",
                                    err.to_string(),
                                );
                            }
                        });
                    })
                    .detach();
            },
        );
    }

    pub(crate) fn delete_recycle_items_permanently(
        &mut self,
        keys: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if keys.is_empty() {
            return;
        }
        if self.dry_run {
            let n = keys.len();
            self.note_dry_run(
                format!("Would permanently delete {n} item(s) from Recycle Bin"),
                cx,
            );
            return;
        }
        let count = keys.len();
        let message = if count == 1 {
            "Are you sure you want to permanently delete this item from the Recycle Bin?"
                .to_string()
        } else {
            format!(
                "Are you sure you want to permanently delete these {count} items from the Recycle Bin?"
            )
        };
        let shell_entity = cx.entity().clone();
        open_confirm_dialog(
            window,
            cx,
            "Delete permanently",
            message,
            "Delete",
            true,
            move |window, cx| {
                let keys = keys.clone();
                let shell = shell_entity.clone();
                window
                    .spawn(cx, async move |cx| {
                        let res = cx
                            .background_executor()
                            .spawn(async move { fe_win::recycle::delete_by_keys(&keys) })
                            .await;
                        let _ = shell.update_in(cx, |s, window, cx| match res {
                            Ok(()) => s.reload_all_panes(cx),
                            Err(err) => {
                                s.reload_all_panes(cx);
                                open_error_dialog(window, cx, "Delete failed", err.to_string());
                            }
                        });
                    })
                    .detach();
            },
        );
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
        let mut tracker = progress.into_tracker();
        if !self.dry_run {
            if let Some(t) = std::sync::Arc::get_mut(&mut tracker) {
                attach_resilience_callbacks(t, progress.waiting_for_prompt.clone(), window, cx);
            }
        }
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
                    if err.downcast_ref::<fe_win::UserCancelled>().is_none() {
                        open_error_dialog(window, cx, "Delete failed", err.to_string());
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn undo_last_op(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(UndoOp::Selection { .. }) = self.undo_stack.peek_undo() {
            let Some(op) = self.undo_stack.pop_undo() else {
                return;
            };
            if let UndoOp::Selection {
                pane_id,
                ref dir,
                ref before,
                ref before_primary,
                ..
            } = op
            {
                self.restore_selection_from_undo(
                    fe_core::PaneId(pane_id),
                    dir,
                    before,
                    before_primary.clone(),
                    cx,
                );
            }
            self.undo_stack.push_redo(op);
            return;
        }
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
                    open_error_dialog(window, cx, "Undo failed", err.to_string());
                }
            });
        })
        .detach();
    }

    pub(crate) fn redo_last_op(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(UndoOp::Selection { .. }) = self.undo_stack.peek_redo() {
            let Some(op) = self.undo_stack.pop_redo() else {
                return;
            };
            if let UndoOp::Selection {
                pane_id,
                ref dir,
                ref after,
                ref after_primary,
                ..
            } = op
            {
                self.restore_selection_from_undo(
                    fe_core::PaneId(pane_id),
                    dir,
                    after,
                    after_primary.clone(),
                    cx,
                );
            }
            self.undo_stack.push_undo_only(op);
            return;
        }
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
                    open_error_dialog(window, cx, "Redo failed", err.to_string());
                }
            });
        })
        .detach();
    }

    pub(crate) fn prompt_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dir = self.active_dir();
        let allow_structure = crate::archive_view::split(&dir).is_none();
        let shell_entity = cx.entity().clone();
        open_new_folder_dialog(
            window,
            cx,
            dir.clone(),
            allow_structure,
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
                    if let Some((archive, inner_dir)) = crate::archive_view::split(&dir) {
                        if !fe_archive::edit::is_editable(&archive) {
                            let _ = cx.update(|window, cx| {
                                open_error_dialog(
                                    window,
                                    cx,
                                    "Read-only archive",
                                    "This archive format cannot be modified in place (supported: .zip, .7z, .tar*).",
                                );
                            });
                            return;
                        }
                        let inner_str = inner_dir.to_string_lossy().replace('\\', "/");
                        let res = cx
                            .background_executor()
                            .spawn(async move {
                                let opts = crate::archive_view::options(&archive);
                                let out = fe_archive::edit::create_dir(
                                    &archive,
                                    &inner_str,
                                    &name,
                                    &opts,
                                    &mut |_| {},
                                    &|| false,
                                );
                                crate::archive_view::forget(&archive);
                                out
                            })
                            .await;
                        let _ = cx.update(|window, cx| match res {
                            Ok(_) => {
                                shell_entity.update(cx, |shell, cx| {
                                    shell.reload_all_panes(cx);
                                    window.focus(&shell.focus_handle, cx);
                                });
                            }
                            Err(err) => {
                                open_error_dialog(
                                    window,
                                    cx,
                                    "Archive new folder failed",
                                    err.to_string(),
                                );
                            }
                        });
                        return;
                    }
                    if fe_core::is_folder_structure_spec(&name) {
                        let rel_paths = match fe_core::parse_folder_spec(&name) {
                            Ok(paths) => paths,
                            Err(err) => {
                                let _ = cx.update(|window, cx| {
                                    open_error_dialog(
                                        window,
                                        cx,
                                        "Invalid folder structure",
                                        err.to_string(),
                                    );
                                });
                                return;
                            }
                        };
                        let dir_bg = dir.clone();
                        let res = cx
                            .background_executor()
                            .spawn(async move { fileops::new_folders(&dir_bg, &rel_paths) })
                            .await;
                        let _ = cx.update(|window, cx| match res {
                            Ok((created_roots, top_level)) => {
                                shell_entity.update(cx, |shell, cx| {
                                    if !created_roots.is_empty() {
                                        shell
                                            .undo_stack
                                            .push(UndoOp::NewItems { paths: created_roots });
                                    }
                                    if !top_level.is_empty() {
                                        shell.select_paths_in_dir(&dir, top_level, cx);
                                    }
                                    shell.reload_all_panes(cx);
                                    window.focus(&shell.focus_handle, cx);
                                });
                            }
                            Err(err) => {
                                if err.downcast_ref::<fe_win::UserCancelled>().is_none() {
                                    open_error_dialog(
                                        window,
                                        cx,
                                        "New folder failed",
                                        err.to_string(),
                                    );
                                }
                            }
                        });
                        return;
                    }
                    let dir_bg = dir.clone();
                    let res = cx
                        .background_executor()
                        .spawn(async move { fileops::new_folder(&dir_bg, &name) })
                        .await;
                    let _ = cx.update(|window, cx| match res {
                        Ok(created) => {
                            shell_entity.update(cx, |shell, cx| {
                                shell.undo_stack.push(UndoOp::NewItem { path: created.clone() });
                                shell.select_paths_in_dir(&dir, vec![created], cx);
                                shell.reload_all_panes(cx);
                                window.focus(&shell.focus_handle, cx);
                            });
                        }
                        Err(err) => {
                            if err.downcast_ref::<fe_win::UserCancelled>().is_none() {
                                open_error_dialog(window, cx, "New folder failed", err.to_string());
                            }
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
            "New empty file",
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
                                fileops::new_file(&dir, &name)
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
                            if err.downcast_ref::<fe_win::UserCancelled>().is_none() {
                                open_error_dialog(window, cx, "New file failed", err.to_string());
                            }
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
            "New folder from selection",
            "Folder name",
            "New folder",
            "Create and move",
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
                            let folder_for_undo = folder.clone();
                            let selected_for_move = selected.clone();
                            let moved_pairs: Vec<(PathBuf, PathBuf)> = selected_for_move
                                .iter()
                                .filter_map(|src| {
                                    src.file_name()
                                        .map(|n| (src.clone(), folder_for_undo.join(n)))
                                })
                                .collect();
                            shell_entity.update(cx, |shell, cx| {
                                shell.run_transfer(
                                    Transfer::Move,
                                    selected_for_move,
                                    folder,
                                    window,
                                    cx,
                                );
                                // Record the folder creation + move as a single GroupIntoFolder undo
                                // step once the move settles.
                                if !moved_pairs.is_empty() {
                                    shell.undo_stack.push(UndoOp::GroupIntoFolder {
                                        folder: folder_for_undo,
                                        pairs: moved_pairs,
                                    });
                                }
                            });
                        }
                        Err(err) => {
                            open_error_dialog(window, cx, "New folder failed", err.to_string());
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
        self.copy_paths_as_text(paths, window, cx);
    }

    pub(crate) fn copy_paths_as_text(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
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
                    open_error_dialog(window, cx, "Copy path failed", err.to_string());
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
                    open_error_dialog(window, cx, "Create shortcut failed", err.to_string());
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
            open_error_dialog(window, cx, "Open in Terminal failed", err.to_string());
        }
    }
}

struct PendingTransferConflicts {
    kind: Transfer,
    dest_dir: PathBuf,
    original_count: usize,
    ready_items: Vec<TransferItem>,
    cleanup_empty_dirs: Vec<PathBuf>,
    reserved_per_dir: HashMap<PathBuf, HashSet<String>>,
    conflicts: VecDeque<ConflictItem>,
    resolved_count: usize,
    total_seen: usize,
    apply_all_file: Option<ConflictAction>,
    apply_all_folder: Option<ConflictAction>,
}

impl PendingTransferConflicts {
    fn apply_decision(&mut self, conflict: ConflictItem, action: ConflictAction) {
        self.resolved_count += 1;
        match action {
            ConflictAction::Replace => {
                let parent = conflict
                    .dest
                    .parent()
                    .unwrap_or(&self.dest_dir)
                    .to_path_buf();
                self.ready_items.push(TransferItem {
                    source: conflict.source,
                    dest_dir: parent,
                    new_name: None,
                });
            }
            ConflictAction::KeepBoth => {
                let parent = conflict
                    .dest
                    .parent()
                    .unwrap_or(&self.dest_dir)
                    .to_path_buf();
                let reserved = self.reserved_per_dir.entry(parent.clone()).or_default();
                let numbered = unique_numbered_filename(&parent, &conflict.source, reserved);
                self.ready_items.push(TransferItem {
                    source: conflict.source,
                    dest_dir: parent,
                    new_name: Some(numbered),
                });
            }
            ConflictAction::Merge => {
                let mut nested_conflicts = Vec::new();
                expand_folder_merge(
                    &conflict.source,
                    &conflict.dest,
                    &self.dest_dir,
                    0,
                    &mut self.ready_items,
                    &mut nested_conflicts,
                    &mut self.cleanup_empty_dirs,
                );
                self.total_seen += nested_conflicts.len();
                for nested in nested_conflicts.into_iter().rev() {
                    self.conflicts.push_front(nested);
                }
            }
            ConflictAction::Cancel => {}
        }
    }
}

fn is_real_dir(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    meta.is_dir()
}

const MAX_MERGE_DEPTH: usize = 32;

/// Recursively expand a merged `(src_dir, dst_dir)` pair into non-conflicting `TransferItem`s
/// and file-level `ConflictItem`s so nested conflicts inside merged folders are surfaced
/// through `open_conflict_dialog`.
fn expand_folder_merge(
    src_dir: &Path,
    dst_dir: &Path,
    root_dest: &Path,
    depth: usize,
    ready_items: &mut Vec<TransferItem>,
    nested_conflicts: &mut Vec<ConflictItem>,
    cleanup_empty_dirs: &mut Vec<PathBuf>,
) {
    cleanup_empty_dirs.push(src_dir.to_path_buf());
    let Ok(entries) = std::fs::read_dir(src_dir) else {
        return;
    };
    let rel_folder = dst_dir
        .strip_prefix(root_dest)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty());

    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();

    for child_src in children {
        let Some(name) = child_src.file_name() else {
            continue;
        };
        let child_dst = dst_dir.join(name);
        // Use symlink_metadata so broken symlinks at child_dst are treated as existing conflicts.
        if std::fs::symlink_metadata(&child_dst).is_err() {
            ready_items.push(TransferItem {
                source: child_src,
                dest_dir: dst_dir.to_path_buf(),
                new_name: None,
            });
        } else if depth < MAX_MERGE_DEPTH && is_real_dir(&child_src) && is_real_dir(&child_dst) {
            expand_folder_merge(
                &child_src,
                &child_dst,
                root_dest,
                depth + 1,
                ready_items,
                nested_conflicts,
                cleanup_empty_dirs,
            );
        } else {
            let kind = if is_real_dir(&child_src) && is_real_dir(&child_dst) {
                ConflictKind::Folder
            } else {
                ConflictKind::File
            };
            nested_conflicts.push(ConflictItem {
                source: child_src,
                dest: child_dst,
                kind,
                rel_folder: rel_folder.clone(),
            });
        }
    }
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
    let stamp = chrono::Local::now().format("%Y-%m-%d %H%M%S");
    match content {
        clipboard::Content::Text(text) => {
            let stem = format!("Clipboard Text {stamp}");
            let path = fileops::unique_name(dest_dir, &stem, ".txt");
            std::fs::write(&path, text.as_bytes())?;
            Ok(path)
        }
        clipboard::Content::Png(bytes) => {
            let stem = format!("Clipboard Image {stamp}");
            let path = fileops::unique_name(dest_dir, &stem, ".png");
            std::fs::write(&path, &bytes)?;
            Ok(path)
        }
        clipboard::Content::Rgba { w, h, rgba } => {
            let stem = format!("Clipboard Image {stamp}");
            let path = fileops::unique_name(dest_dir, &stem, ".png");
            let img = image::RgbaImage::from_raw(w, h, rgba)
                .ok_or_else(|| anyhow::anyhow!("invalid clipboard image dimensions"))?;
            img.save(&path)?;
            Ok(path)
        }
    }
}

enum ResiliencePrompt {
    InUse {
        items: Vec<PathBuf>,
        held: fe_win::Held,
        reply: std::sync::mpsc::SyncSender<bool>,
    },
    NoRoom {
        dest: PathBuf,
        needed: u64,
        free: u64,
        reply: std::sync::mpsc::SyncSender<fe_win::NoRoom>,
    },
    FileError {
        error: fe_win::FileOpError,
        reply: std::sync::mpsc::SyncSender<fe_win::FileOpErrorAction>,
    },
    TooLargeForRecycle {
        paths: Vec<PathBuf>,
        reply: std::sync::mpsc::SyncSender<bool>,
    },
}

struct PromptWaitGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl PromptWaitGuard {
    fn enter(flag: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        flag.store(true, Ordering::Relaxed);
        Self(flag.clone())
    }
}

impl Drop for PromptWaitGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

fn attach_resilience_callbacks(
    tracker: &mut fe_win::Tracker,
    waiting_for_prompt: std::sync::Arc<std::sync::atomic::AtomicBool>,
    window: &mut Window,
    cx: &mut App,
) {
    let (tx, rx) = crossbeam_channel::unbounded::<ResiliencePrompt>();
    let tx_in_use = tx.clone();
    let wait_in_use = waiting_for_prompt.clone();
    tracker.in_use = Some(Box::new(move |items, held| {
        let _guard = PromptWaitGuard::enter(&wait_in_use);
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel::<bool>(1);
        if tx_in_use
            .send(ResiliencePrompt::InUse {
                items: items.to_vec(),
                held,
                reply: reply_tx,
            })
            .is_err()
        {
            return false;
        }
        reply_rx.recv().unwrap_or(false)
    }));

    let tx_no_room = tx.clone();
    let wait_no_room = waiting_for_prompt.clone();
    tracker.no_room = Some(Box::new(move |dest, needed, free| {
        let _guard = PromptWaitGuard::enter(&wait_no_room);
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel::<fe_win::NoRoom>(1);
        if tx_no_room
            .send(ResiliencePrompt::NoRoom {
                dest: dest.to_path_buf(),
                needed,
                free,
                reply: reply_tx,
            })
            .is_err()
        {
            return fe_win::NoRoom::Cancel;
        }
        reply_rx.recv().unwrap_or(fe_win::NoRoom::Cancel)
    }));

    let tx_error = tx.clone();
    let wait_error = waiting_for_prompt.clone();
    tracker.on_error = Some(Box::new(move |error| {
        let _guard = PromptWaitGuard::enter(&wait_error);
        let (reply_tx, reply_rx) =
            std::sync::mpsc::sync_channel::<fe_win::FileOpErrorAction>(1);
        if tx_error
            .send(ResiliencePrompt::FileError {
                error: error.clone(),
                reply: reply_tx,
            })
            .is_err()
        {
            return fe_win::FileOpErrorAction::Cancel;
        }
        reply_rx.recv().unwrap_or(fe_win::FileOpErrorAction::Cancel)
    }));

    let wait_recycle = waiting_for_prompt;
    tracker.too_large_for_recycle = Some(Box::new(move |paths| {
        let _guard = PromptWaitGuard::enter(&wait_recycle);
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel::<bool>(1);
        if tx
            .send(ResiliencePrompt::TooLargeForRecycle {
                paths: paths.to_vec(),
                reply: reply_tx,
            })
            .is_err()
        {
            return false;
        }
        reply_rx.recv().unwrap_or(false)
    }));

    window
        .spawn(cx, async move |cx| {
            loop {
                let rx_bg = rx.clone();
                let prompt = cx
                    .background_executor()
                    .spawn(async move { rx_bg.recv().ok() })
                    .await;
                let Some(prompt) = prompt else {
                    break;
                };
                let ok = cx.update(|window, cx| match prompt {
                    ResiliencePrompt::InUse { items, held, reply } => {
                        open_in_use_dialog(window, cx, items, held, move |retry, _, _| {
                            let _ = reply.send(retry);
                        });
                    }
                    ResiliencePrompt::NoRoom {
                        dest,
                        needed,
                        free,
                        reply,
                    } => {
                        open_low_disk_dialog(window, cx, dest, needed, free, move |choice, _, _| {
                            let _ = reply.send(choice);
                        });
                    }
                    ResiliencePrompt::FileError { error, reply } => {
                        open_file_op_error_dialog(window, cx, error, move |choice, _, _| {
                            let _ = reply.send(choice);
                        });
                    }
                    ResiliencePrompt::TooLargeForRecycle { paths, reply } => {
                        open_too_large_for_recycle_dialog(window, cx, paths, move |perm, _, _| {
                            let _ = reply.send(perm);
                        });
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();
}

fn batch_rename_pairs(pairs: &[(PathBuf, PathBuf)]) -> anyhow::Result<()> {
    // Two-phase rename through unique temp names when any source collides with another target
    // (e.g., cyclic swaps a <-> b).
    let targets: HashSet<&Path> = pairs.iter().map(|(_, to)| to.as_path()).collect();
    let has_cycle = pairs.iter().any(|(from, _)| targets.contains(from.as_path()));
    if !has_cycle {
        for (from, to) in pairs {
            if let Some(name) = to.file_name() {
                fileops::rename(from, &name.to_string_lossy())?;
            }
        }
        return Ok(());
    }
    let mut staged: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(pairs.len());
    for (idx, (from, to)) in pairs.iter().enumerate() {
        if let Some(parent) = from.parent() {
            let tmp = fileops::unique_name(parent, &format!(".fe-undo-swap-{idx}"), ".tmp");
            if let Some(tmp_name) = tmp.file_name() {
                fileops::rename(from, &tmp_name.to_string_lossy())?;
                staged.push((tmp, to.clone()));
            }
        }
    }
    for (tmp, to) in staged {
        if let Some(name) = to.file_name() {
            fileops::rename(&tmp, &name.to_string_lossy())?;
        }
    }
    Ok(())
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
            let reversed: Vec<(PathBuf, PathBuf)> = pairs
                .iter()
                .rev()
                .map(|(from, to)| (to.clone(), from.clone()))
                .collect();
            batch_rename_pairs(&reversed)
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
        UndoOp::NewItems { paths } => {
            fileops::delete(paths, false)?;
            Ok(())
        }
        UndoOp::GroupIntoFolder { folder, pairs } => {
            for (orig, moved) in pairs.iter().rev() {
                if moved.exists() {
                    if let Some(parent) = orig.parent() {
                        fileops::transfer(Transfer::Move, std::slice::from_ref(moved), parent)?;
                    }
                }
            }
            if folder.exists() {
                let _ = std::fs::remove_dir(folder);
            }
            Ok(())
        }
        UndoOp::Recycle { pairs } => {
            let keys: Vec<String> = pairs
                .iter()
                .map(|(_, recycled)| recycled.to_string_lossy().into_owned())
                .collect();
            if fe_win::recycle::restore_by_keys(&keys).is_err() {
                for (orig, recycled) in pairs.iter().rev() {
                    if let Some(parent) = orig.parent() {
                        fileops::transfer(Transfer::Move, std::slice::from_ref(recycled), parent)?;
                    }
                }
            }
            Ok(())
        }
        UndoOp::Selection { .. } => Ok(()),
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
            batch_rename_pairs(pairs)?;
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
        UndoOp::GroupIntoFolder { folder, pairs } => {
            let _ = std::fs::create_dir_all(folder);
            for (orig, _) in pairs {
                if orig.exists() {
                    fileops::transfer(Transfer::Move, std::slice::from_ref(orig), folder)?;
                }
            }
            Ok(None)
        }
        UndoOp::Recycle { pairs } => {
            let sources: Vec<PathBuf> = pairs.iter().map(|(orig, _)| orig.clone()).collect();
            fileops::delete(&sources, false)?;
            Ok(None)
        }
        UndoOp::Copy { .. } | UndoOp::NewItem { .. } | UndoOp::NewItems { .. } => {
            anyhow::bail!("Redoing this operation is not supported")
        }
        UndoOp::Selection { .. } => Ok(None),
    }
}
