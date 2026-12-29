//! Archive UI operations & dialogs (Group 2G):
//! - Seamless archive entry & temp extraction on open
//! - Extract (Here, Smart, Named folder, Extract to…)
//! - Compress (ZIP, 7Z, RAR via WinRAR, More options… dialog)
//! - Session password prompt dialog
//! All mutating operations integrate with the stacked progress window and Dry-Run mode.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;

use fe_archive::{CompressOptions, Format, Place, Taken};
use gpui_kit::component::{
    ActiveTheme, Sizable as _, WindowExt,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::*;

use crate::archive_view;
use crate::dialogs::open_error_dialog;
use crate::progress_window::{ProgressIconKind, open_progress_window};
use crate::shell::ExplorerShell;
use fe_core::PaneId;

#[derive(Clone, Debug)]
pub enum ArchiveExtractMode {
    Here,
    Smart,
    Named,
    ToFolder(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressTargetFormat {
    Zip,
    SevenZ,
    Rar,
    TarZst,
    TarGz,
    Tar,
}

impl CompressTargetFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZ => "7z",
            Self::Rar => "rar",
            Self::TarZst => "tar.zst",
            Self::TarGz => "tar.gz",
            Self::Tar => "tar",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::SevenZ => "7Z",
            Self::Rar => "RAR",
            Self::TarZst => "TAR.ZST",
            Self::TarGz => "TAR.GZ",
            Self::Tar => "TAR",
        }
    }

    pub fn supports_password(self) -> bool {
        matches!(self, Self::Zip | Self::SevenZ | Self::Rar)
    }

    fn to_fe_format(self) -> Option<Format> {
        match self {
            Self::Zip => Some(Format::Zip),
            Self::SevenZ => Some(Format::SevenZ),
            Self::TarZst => Some(Format::TarZst),
            Self::TarGz => Some(Format::TarGz),
            Self::Tar => Some(Format::Tar),
            Self::Rar => None,
        }
    }
}

fn default_archive_stem(items: &[PathBuf]) -> String {
    if items.len() == 1 {
        let p = &items[0];
        if p.is_dir() {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Archive".to_string())
        } else {
            p.file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Archive".to_string())
        }
    } else {
        items
            .first()
            .and_then(|p| p.parent())
            .and_then(|d| d.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Archive".to_string())
    }
}

fn common_parent(items: &[PathBuf]) -> Option<PathBuf> {
    items.first()?.parent().map(Path::to_path_buf)
}

impl ExplorerShell {
    /// Unified opener for double-click and Enter across all views:
    /// - Directories navigate in-pane.
    /// - Browsable archives (except `.jar`/`.vsix`) open seamlessly in-pane like folders.
    /// - Files inside an archive extract to a temp folder and open with their default app.
    /// - Regular files open with `fe_win::open_path`.
    pub(crate) fn open_item(
        &mut self,
        pane_id: PaneId,
        path: PathBuf,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_slow_rename = None;
        if is_dir {
            self.navigate_pane(pane_id, path, window, cx);
            return;
        }
        if self.picker.is_some() {
            crate::picker::pick_file(self, path, window, cx);
            return;
        }
        if archive_view::is_browsable_by_name(&path) && !archive_view::runs_as_program(&path) {
            self.enter_archive(pane_id, path, window, cx);
            return;
        }
        if let Some((archive, inner)) = archive_view::split_inside(&path) {
            self.open_archive_member(archive, inner, window, cx);
            return;
        }
        if fe_win::is_disc_image(&path) {
            self.mount_and_open_disc_image(pane_id, path, window, cx);
            return;
        }
        let (sort_field, ascending) = self
            .workspace
            .pane(pane_id)
            .map(|p| {
                let t = p.active_tab();
                (t.sort_field(), t.sort_order() == fe_core::SortOrder::Asc)
            })
            .unwrap_or((fe_core::SortField::Name, true));
        fe_win::open_path_with_sort(&path, sort_field, ascending);
    }

    pub(crate) fn mount_and_open_disc_image(
        &mut self,
        pane_id: PaneId,
        image_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = cx.entity().clone();
        window
            .spawn(cx, async move |cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let drive_root = fe_win::mount_disc_image(&image_path)?;
                        let drives = fe_win::list_drives();
                        Ok::<_, anyhow::Error>((drive_root, drives))
                    })
                    .await;
                let _ = cx.update(|window, cx| match res {
                    Ok((drive_root, drives)) => {
                        shell.update(cx, |this, cx| {
                            this.drives = drives;
                            this.navigate_pane(pane_id, drive_root, window, cx);
                        });
                    }
                    Err(err) => {
                        open_error_dialog(
                            window,
                            cx,
                            "Could not mount disc image",
                            err.to_string(),
                        );
                    }
                });
            })
            .detach();
    }

    pub(crate) fn eject_drive(
        &mut self,
        drive_root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Navigate any pane currently inside the drive away to This PC so our directory
        // watcher releases its handle before Windows locks/ejects the volume.
        let panes_on_drive: Vec<PaneId> = self
            .workspace
            .pane_ids()
            .into_iter()
            .filter(|&pid| {
                self.workspace
                    .pane(pid)
                    .is_some_and(|p| p.active_tab().path().starts_with(&drive_root))
            })
            .collect();
        let home = self.effective_home_path();
        let fallback_dir = if home.starts_with(&drive_root) {
            fe_core::VirtualLocation::QuickAccess.path()
        } else {
            home
        };
        for pid in panes_on_drive {
            self.navigate_pane(pid, fallback_dir.clone(), window, cx);
        }

        let shell = cx.entity().clone();
        window
            .spawn(cx, async move |cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        fe_win::eject_drive(&drive_root)?;
                        let drives = fe_win::list_drives();
                        Ok::<_, anyhow::Error>(drives)
                    })
                    .await;
                let _ = cx.update(|window, cx| match res {
                    Ok(drives) => {
                        shell.update(cx, |this, cx| {
                            this.drives = drives;
                            cx.notify();
                        });
                    }
                    Err(err) => {
                        open_error_dialog(window, cx, "Could not eject drive", err.to_string());
                    }
                });
            })
            .detach();
    }

    pub(crate) fn enter_archive(
        &mut self,
        pane_id: PaneId,
        archive: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = cx.entity().clone();
        let archive_bg = archive.clone();
        window
            .spawn(cx, async move |cx| {
                let needs_pw = cx
                    .background_executor()
                    .spawn(async move {
                        if archive_view::needs_password_now(&archive_bg) {
                            Some(false)
                        } else {
                            let opts = archive_view::options(&archive_bg);
                            match fe_archive::check_password(&archive_bg, &opts) {
                                Err(e) if archive_view::password_problem(&e).is_some() => {
                                    archive_view::set_password(&archive_bg, None);
                                    Some(true)
                                }
                                _ => None,
                            }
                        }
                    })
                    .await;
                let _ = cx.update(|window, cx| match needs_pw {
                    Some(wrong) => {
                        let archive_retry = archive.clone();
                        shell.update(cx, |this, cx| {
                            this.open_archive_password_dialog(
                                archive,
                                wrong,
                                move |shell, window, cx| {
                                    shell.navigate_pane(pane_id, archive_retry.clone(), window, cx);
                                },
                                window,
                                cx,
                            );
                        });
                    }
                    None => {
                        shell.update(cx, |this, cx| {
                            this.navigate_pane(pane_id, archive, window, cx);
                        });
                    }
                });
            })
            .detach();
    }

    fn open_archive_member(
        &mut self,
        archive: PathBuf,
        inner: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = cx.entity().clone();
        let archive_bg = archive.clone();
        let inner_bg = inner.clone();
        window
            .spawn(cx, async move |cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move { archive_view::extract_member_to_temp(&archive_bg, &inner_bg) })
                    .await;
                let _ = cx.update(|window, cx| match res {
                    Ok(extracted) => {
                        fe_win::open_path(&extracted);
                    }
                    Err(err) => {
                        if let Some(wrong) = archive_view::password_problem(&err) {
                            archive_view::set_password(&archive, None);
                            let a_retry = archive.clone();
                            let i_retry = inner.clone();
                            shell.update(cx, |this, cx| {
                                this.open_archive_password_dialog(
                                    archive,
                                    wrong,
                                    move |shell, window, cx| {
                                        shell.open_archive_member(
                                            a_retry.clone(),
                                            i_retry.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                    window,
                                    cx,
                                );
                            });
                        } else {
                            open_error_dialog(
                                window,
                                cx,
                                "Could not open archive item",
                                err.to_string(),
                            );
                        }
                    }
                });
            })
            .detach();
    }

    pub(crate) fn open_archive_password_dialog<F>(
        &mut self,
        archive: PathBuf,
        wrong_attempt: bool,
        on_ok: F,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: Fn(&mut ExplorerShell, &mut Window, &mut Context<ExplorerShell>) + 'static,
    {
        let pw_input = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Password"));
        let shell_entity = cx.entity().clone();
        let archive_name = archive
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Archive".to_string());
        let on_ok = Rc::new(on_ok);

        window.open_dialog(cx, move |dialog, _, cx| {
            let input_view = pw_input.clone();
            let input_ok = pw_input.clone();
            let archive_ok = archive.clone();
            let shell_ok = shell_entity.clone();
            let cb_ok = on_ok.clone();

            let prompt = if wrong_attempt {
                format!("Incorrect password for \"{archive_name}\". Please try again.")
            } else {
                format!("\"{archive_name}\" is password-protected. Enter the password to continue.")
            };

            dialog
                .title("Archive password")
                .w(px(400.0))
                .child(
                    v_flex()
                        .gap_2()
                        .w_full()
                        .child(
                            div()
                                .text_sm()
                                .text_color(if wrong_attempt {
                                    cx.theme().danger
                                } else {
                                    cx.theme().muted_foreground
                                })
                                .child(prompt),
                        )
                        .child(Input::new(&input_view).small()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("archive-pw-ok")
                                .primary()
                                .label("Unlock")
                                .on_click(move |_, window, cx| {
                                    let pw = input_ok.read(cx).value().to_string();
                                    window.close_dialog(cx);
                                    window.refresh();
                                    if pw.is_empty() {
                                        return;
                                    }
                                    archive_view::set_password(&archive_ok, Some(pw));
                                    shell_ok.update(cx, |shell, cx| {
                                        cb_ok(shell, window, cx);
                                    });
                                }),
                        )
                        .child(
                            Button::new("archive-pw-cancel")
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

    pub(crate) fn open_extract_to_dialog(
        &mut self,
        archives: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if archives.is_empty() {
            return;
        }
        let default_dest = if archives.len() == 1 {
            fe_archive::smart_extract_dir(&archives[0])
        } else {
            common_parent(&archives).unwrap_or_else(fe_win::default_start_dir)
        };
        let dest_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Destination folder");
            s.set_value(default_dest.to_string_lossy().into_owned(), window, cx);
            s
        });
        let shell_entity = cx.entity().clone();

        window.open_dialog(cx, move |dialog, _, cx| {
            let input_view = dest_input.clone();
            let input_ok = dest_input.clone();
            let archives_ok = archives.clone();
            let shell_ok = shell_entity.clone();

            dialog
                .title("Extract to")
                .w(px(460.0))
                .child(
                    v_flex()
                        .gap_2()
                        .w_full()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Destination folder"),
                        )
                        .child(Input::new(&input_view).small()),
                )
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("extract-to-ok")
                                .primary()
                                .label("Extract")
                                .on_click(move |_, window, cx| {
                                    let raw = input_ok.read(cx).value().trim().to_string();
                                    window.close_dialog(cx);
                                    window.refresh();
                                    if raw.is_empty() {
                                        return;
                                    }
                                    let dest = PathBuf::from(raw);
                                    shell_ok.update(cx, |shell, cx| {
                                        shell.extract_archives(
                                            archives_ok.clone(),
                                            ArchiveExtractMode::ToFolder(dest),
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .child(
                            Button::new("extract-to-cancel")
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

    pub(crate) fn extract_archives(
        &mut self,
        archives: Vec<PathBuf>,
        mode: ArchiveExtractMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if archives.is_empty() {
            return;
        }
        if self.dry_run {
            let mode_label = match &mode {
                ArchiveExtractMode::Here => "here".to_string(),
                ArchiveExtractMode::Smart => "smart".to_string(),
                ArchiveExtractMode::Named => "named folder".to_string(),
                ArchiveExtractMode::ToFolder(p) => format!("to {}", p.display()),
            };
            self.note_dry_run(
                format!("Would extract {} archive(s) ({mode_label})", archives.len()),
                cx,
            );
            return;
        }

        let shell = cx.entity().clone();
        let first_archive = archives[0].clone();
        let title = if archives.len() == 1 {
            let name = first_archive
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "archive".to_string());
            format!("Extracting \"{name}\"")
        } else {
            format!("Extracting {} archives", archives.len())
        };
        let subtitle = match &mode {
            ArchiveExtractMode::ToFolder(p) => p.to_string_lossy().into_owned(),
            _ => common_parent(&archives)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        let icon_path = (archives.len() == 1).then(|| first_archive.clone());

        let handle = open_progress_window(ProgressIconKind::Extract, icon_path, title, subtitle, cx);
        let handle_bg = handle.clone();
        let archives_bg = archives.clone();
        let mode_bg = mode.clone();

        window
            .spawn(cx, async move |cx| {
                let result: Result<(), (PathBuf, anyhow::Error)> = cx
                    .background_executor()
                    .spawn(async move {
                        let mut keep_both = |found: &[fe_archive::Clash]| {
                            Some(vec![Taken::KeepBoth; found.len()])
                        };
                        for archive in &archives_bg {
                            if handle_bg.wait_if_paused() {
                                return Err((archive.clone(), fe_archive::Cancelled.into()));
                            }
                            let (into, place) = match &mode_bg {
                                ArchiveExtractMode::Here => (
                                    archive
                                        .parent()
                                        .map(Path::to_path_buf)
                                        .unwrap_or_else(|| PathBuf::from(".")),
                                    Place::Folder,
                                ),
                                ArchiveExtractMode::Named => (
                                    archive
                                        .parent()
                                        .map(Path::to_path_buf)
                                        .unwrap_or_else(|| PathBuf::from(".")),
                                    Place::Named,
                                ),
                                ArchiveExtractMode::Smart => (
                                    archive
                                        .parent()
                                        .map(Path::to_path_buf)
                                        .unwrap_or_else(|| PathBuf::from(".")),
                                    Place::Smart,
                                ),
                                ArchiveExtractMode::ToFolder(dest) => (dest.clone(), Place::Folder),
                            };
                            let opts = archive_view::options(archive);
                            let h_prog = handle_bg.clone();
                            let h_cancel = handle_bg.clone();
                            let res = fe_archive::extract_asking(
                                archive,
                                &into,
                                place,
                                &opts,
                                &mut keep_both,
                                &mut |p| {
                                    let _ = h_prog.wait_if_paused();
                                    h_prog.set_progress(p.done_bytes, p.total_bytes, p.current);
                                },
                                &|| h_cancel.cancel.load(Ordering::Relaxed),
                            );
                            if let Err(e) = res {
                                return Err((archive.clone(), e));
                            }
                        }
                        Ok(())
                    })
                    .await;

                handle.finish();
                let _ = cx.update(|window, cx| {
                    shell.update(cx, |this, cx| this.reload_all_panes(cx));
                    if let Err((failed_archive, err)) = result {
                        if err.downcast_ref::<fe_archive::Cancelled>().is_some() {
                            return;
                        }
                        if let Some(wrong) = archive_view::password_problem(&err) {
                            archive_view::set_password(&failed_archive, None);
                            let archives_retry = archives.clone();
                            let mode_retry = mode.clone();
                            shell.update(cx, |this, cx| {
                                this.open_archive_password_dialog(
                                    failed_archive,
                                    wrong,
                                    move |shell, window, cx| {
                                        shell.extract_archives(
                                            archives_retry.clone(),
                                            mode_retry.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                    window,
                                    cx,
                                );
                            });
                        } else {
                            open_error_dialog(window, cx, "Extraction failed", err.to_string());
                        }
                    }
                });
            })
            .detach();
    }

    pub(crate) fn compress_items(
        &mut self,
        items: Vec<PathBuf>,
        format: CompressTargetFormat,
        level: u32,
        archive_name_override: Option<String>,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let Some(parent) = common_parent(&items) else {
            return;
        };
        let stem = archive_name_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| default_archive_stem(&items));
        let ext = format.ext();
        let file_name = if stem.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
            stem
        } else {
            format!("{stem}.{ext}")
        };
        let dest = parent.join(&file_name);

        if self.dry_run {
            self.note_dry_run(
                format!(
                    "Would compress {} item(s) to {}",
                    items.len(),
                    dest.display()
                ),
                cx,
            );
            return;
        }

        let title = format!("Compressing to \"{file_name}\"");
        let subtitle = parent.to_string_lossy().into_owned();
        let icon_path = (items.len() == 1).then(|| items[0].clone());
        let handle = open_progress_window(ProgressIconKind::Compress, icon_path, title, subtitle, cx);
        let handle_bg = handle.clone();
        let shell = cx.entity().clone();

        window
            .spawn(cx, async move |cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let h_prog = handle_bg.clone();
                        let h_cancel = handle_bg.clone();
                        let mut on_prog = move |p: fe_archive::Progress| {
                            let _ = h_prog.wait_if_paused();
                            h_prog.set_progress(p.done_bytes, p.total_bytes, p.current);
                        };
                        let is_cancelled = move || h_cancel.cancel.load(Ordering::Relaxed);
                        let pw = password.filter(|p| !p.is_empty());

                        match format.to_fe_format() {
                            Some(fe_fmt) => {
                                let opts = CompressOptions {
                                    password: pw,
                                    ..Default::default()
                                };
                                fe_archive::compress_with(
                                    &items,
                                    &dest,
                                    fe_fmt,
                                    level,
                                    &opts,
                                    &mut on_prog,
                                    &is_cancelled,
                                )
                            }
                            None => fe_archive::compress_rar(
                                &items,
                                &dest,
                                level,
                                pw.as_deref(),
                                &mut on_prog,
                                &is_cancelled,
                            ),
                        }
                    })
                    .await;

                handle.finish();
                let _ = cx.update(|window, cx| {
                    shell.update(cx, |this, cx| this.reload_all_panes(cx));
                    if let Err(err) = result {
                        if err.downcast_ref::<fe_archive::Cancelled>().is_some() {
                            return;
                        }
                        open_error_dialog(window, cx, "Compression failed", err.to_string());
                    }
                });
            })
            .detach();
    }

    pub(crate) fn open_compress_options_dialog(
        &mut self,
        items: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        let stem = default_archive_stem(&items);
        let has_winrar = archive_view::winrar().is_some();

        let name_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Archive name");
            s.set_value(stem, window, cx);
            s
        });
        let pw_input =
            cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Optional password"));
        let fmt_state = cx.new(|_| CompressTargetFormat::Zip);
        let level_state = cx.new(|_| 5u32);
        let shell_entity = cx.entity().clone();

        window.open_dialog(cx, move |dialog, _, cx| {
            let n_view = name_input.clone();
            let p_view = pw_input.clone();
            let cur_fmt = *fmt_state.read(cx);
            let cur_level = *level_state.read(cx);

            let formats: Vec<CompressTargetFormat> = if has_winrar {
                vec![
                    CompressTargetFormat::Zip,
                    CompressTargetFormat::SevenZ,
                    CompressTargetFormat::Rar,
                    CompressTargetFormat::TarZst,
                    CompressTargetFormat::TarGz,
                    CompressTargetFormat::Tar,
                ]
            } else {
                vec![
                    CompressTargetFormat::Zip,
                    CompressTargetFormat::SevenZ,
                    CompressTargetFormat::TarZst,
                    CompressTargetFormat::TarGz,
                    CompressTargetFormat::Tar,
                ]
            };

            let levels: [(&'static str, u32); 4] = [
                ("Store", 0),
                ("Fast", 1),
                ("Normal", 5),
                ("Maximum", 9),
            ];

            let mut fmt_row = h_flex().gap_1().flex_wrap();
            for f in formats {
                let fmt_ent = fmt_state.clone();
                let active = cur_fmt == f;
                let mut btn = Button::new(("cmp-fmt", f as usize)).small().label(f.label());
                btn = if active { btn.primary() } else { btn.outline() };
                fmt_row = fmt_row.child(btn.on_click(move |_, _, cx| {
                    fmt_ent.update(cx, |v, cx| {
                        *v = f;
                        cx.notify();
                    });
                }));
            }

            let mut level_row = h_flex().gap_1().flex_wrap();
            for (lbl, val) in levels {
                let lvl_ent = level_state.clone();
                let active = cur_level == val;
                let mut btn = Button::new(("cmp-lvl", val as usize)).small().label(lbl);
                btn = if active { btn.primary() } else { btn.outline() };
                level_row = level_row.child(btn.on_click(move |_, _, cx| {
                    lvl_ent.update(cx, |v, cx| {
                        *v = val;
                        cx.notify();
                    });
                }));
            }

            let n_ok = name_input.clone();
            let p_ok = pw_input.clone();
            let fmt_ok = fmt_state.clone();
            let lvl_ok = level_state.clone();
            let items_ok = items.clone();
            let shell_ok = shell_entity.clone();

            let mut body = v_flex()
                .gap_3()
                .w_full()
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Archive name"),
                        )
                        .child(Input::new(&n_view).small()),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Format"),
                        )
                        .child(fmt_row),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Compression level"),
                        )
                        .child(level_row),
                );

            if cur_fmt.supports_password() {
                body = body.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Password (optional)"),
                        )
                        .child(Input::new(&p_view).small()),
                );
            }

            dialog
                .title("Compress options")
                .w(px(440.0))
                .child(body)
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cmp-opt-ok")
                                .primary()
                                .label("Compress")
                                .on_click(move |_, window, cx| {
                                    let name = n_ok.read(cx).value().to_string();
                                    let pw = p_ok.read(cx).value().to_string();
                                    let fmt = *fmt_ok.read(cx);
                                    let lvl = *lvl_ok.read(cx);
                                    window.close_dialog(cx);
                                    window.refresh();
                                    shell_ok.update(cx, |shell, cx| {
                                        shell.compress_items(
                                            items_ok.clone(),
                                            fmt,
                                            lvl,
                                            Some(name),
                                            if fmt.supports_password() && !pw.is_empty() {
                                                Some(pw)
                                            } else {
                                                None
                                            },
                                            window,
                                            cx,
                                        );
                                    });
                                }),
                        )
                        .child(
                            Button::new("cmp-opt-cancel")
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
}
