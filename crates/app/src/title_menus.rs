//! Title bar dropdown menus (`File`, `Edit`, `Go`, `Window`, `Help`) for Group 2E,
//! matching `docs/ui-plans.txt` and reusing `context_menu` categorization & icon helpers.

use std::path::PathBuf;
use std::sync::Arc;

use fe_core::{DriveInfo, SplitDirection, VirtualLocation};
use fe_win::{openwith, sta};
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::{
    Icon,
    menu::{PopupMenu, PopupMenuItem},
};
use gpui_kit::*;

use crate::actions::{
    BringAllToFront, ClearSelection, CopySelection, CutSelection, CycleWindows, DeleteSelection,
    GoBack, GoForward, GoUp, InvertSelection, MergeAllWindows, MoveTabToNewWindow, NewEmptyFile,
    NewFolder, NewFolderFromSelection, NewTab, NewWindow, NextTab, OpenInTerminal, OpenSelected,
    PasteItems, PermanentDeleteSelection, PrevTab, RedoAction, Refresh, RenameSelection,
    SelectAll, ShowProperties, UndoAction,
};
use crate::context_menu::{
    CachedOpenWithApp, MenuKind, classify_selection, item_with_icon, open_icon_cache_key,
    open_with_image_item,
};
use crate::open_explorer_window;
use crate::shell::ExplorerShell;
use crate::windows::{activate_window, list_windows};

pub(crate) fn populate_file_menu(
    mut menu: PopupMenu,
    focus: FocusHandle,
    shell: WeakEntity<ExplorerShell>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    menu = menu.action_context(focus).min_w(px(220.0));

    let Some(shell_ent) = shell.upgrade() else {
        return menu;
    };

    // Snapshot selection & warm icon/Open-With caches before building submenus.
    let (pane_id, is_home, items, dry_run, open_icon, open_with_ext, open_with_apps) = {
        let s = shell_ent.read(cx);
        let pane_id = s.workspace.active_pane_id();
        let is_home = VirtualLocation::from_path(s.workspace.active_pane().active_tab().path())
            == Some(VirtualLocation::Home);
        let items = s.selected_paths_in_active_pane();
        let dry_run = s.dry_run;
        let open_icon = items.first().filter(|p| !p.is_dir()).and_then(|first| {
            open_icon_cache_key(first)
                .and_then(|k| s.open_icon_cache.get(&k).cloned().flatten())
        });
        let open_with_ext = openwith::ext_for_items(&items);
        let open_with_apps: Vec<CachedOpenWithApp> = open_with_ext
            .as_ref()
            .and_then(|ext| s.open_with_cache.get(ext).cloned())
            .unwrap_or_default();
        (
            pane_id,
            is_home,
            items,
            dry_run,
            open_icon,
            open_with_ext,
            open_with_apps,
        )
    };

    if !items.is_empty() {
        let items_warm = items.clone();
        shell_ent.update(cx, |s, cx| s.warm_open_metadata(&items_warm, cx));
    }

    let kind = classify_selection(&items);
    let single = items.len() == 1;

    menu = menu
        .item(item_with_icon(
            "New window",
            AssetIcon::AppWindow,
            Some(Box::new(NewWindow)),
            false,
        ))
        .item(item_with_icon(
            "New tab",
            AssetIcon::Plus,
            Some(Box::new(NewTab)),
            false,
        ))
        .separator()
        .item(item_with_icon(
            "New folder",
            AssetIcon::FolderPlus,
            Some(Box::new(NewFolder)),
            is_home,
        ));

    if items.len() > 1 {
        menu = menu.item(item_with_icon(
            "New folder from selection",
            AssetIcon::FolderInput,
            Some(Box::new(NewFolderFromSelection)),
            is_home,
        ));
    }

    menu = menu.item(item_with_icon(
        "New empty file",
        AssetIcon::FilePlus,
        Some(Box::new(NewEmptyFile)),
        is_home,
    ));

    // Dynamic Open / Open with / Open in... section matching context menu categorization.
    match kind {
        MenuKind::Folders if single => {
            let dir = items[0].clone();
            let s_tab = shell.clone();
            let s_right = shell.clone();
            let s_below = shell.clone();
            let dir_tab = dir.clone();
            let dir_win = dir.clone();
            let dir_right = dir.clone();
            let dir_below = dir;

            menu = menu
                .separator()
                .item(item_with_icon(
                    "Open",
                    AssetIcon::FolderOpen,
                    Some(Box::new(OpenSelected)),
                    false,
                ))
                .item(
                    PopupMenuItem::new("Open in new tab")
                        .icon(Icon::new(AssetIcon::Plus).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let d = dir_tab.clone();
                            let _ = s_tab.update(cx, |s, cx| {
                                s.open_new_tab_in_background(pane_id, d, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open in new window")
                        .icon(Icon::new(AssetIcon::ExternalLink).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            open_explorer_window(Some(dir_win.clone()), dry_run, cx);
                        }),
                )
                .item(
                    PopupMenuItem::new("Open to the right")
                        .icon(Icon::new(AssetIcon::Columns2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let d = dir_right.clone();
                            let _ = s_right.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Horizontal,
                                    false,
                                    d,
                                    cx,
                                );
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open below")
                        .icon(Icon::new(AssetIcon::Rows2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let d = dir_below.clone();
                            let _ = s_below.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Vertical,
                                    false,
                                    d,
                                    cx,
                                );
                            });
                        }),
                )
                .item(item_with_icon(
                    "Open in Terminal",
                    AssetIcon::SquareTerminal,
                    Some(Box::new(OpenInTerminal)),
                    false,
                ));
        }
        MenuKind::Files | MenuKind::Archives => {
            let s_open = shell.clone();
            let ow_items = items.clone();
            let ow_ext = open_with_ext;
            let ow_apps = open_with_apps;

            menu = menu
                .separator()
                .item(open_with_image_item(
                    "Open",
                    open_icon,
                    AssetIcon::File,
                    Some(Box::new(OpenSelected)),
                    move |_, window, cx| {
                        let _ = s_open.update(cx, |s, cx| s.open_selected(window, cx));
                    },
                ))
                .submenu_with_icon(
                    Some(Icon::new(AssetIcon::Layers).size(px(14.0))),
                    "Open with",
                    window,
                    cx,
                    move |mut sub, _, _| {
                        if let Some(ext) = ow_ext.clone()
                            && !ow_apps.is_empty()
                        {
                            for app in ow_apps.iter().take(12) {
                                let app_name = app.name.clone();
                                let ext_i = ext.clone();
                                let items_i = ow_items.clone();
                                sub = sub.item(open_with_image_item(
                                    app.name.clone(),
                                    app.icon.clone(),
                                    AssetIcon::AppWindow,
                                    None,
                                    move |_, _, _| {
                                        let ext_i = ext_i.clone();
                                        let app_name = app_name.clone();
                                        let items_i = items_i.clone();
                                        sta::run_menu(move |_| {
                                            let _ = openwith::invoke(&ext_i, &app_name, &items_i);
                                        });
                                    },
                                ));
                            }
                            sub = sub.separator();
                        }
                        let choose_path = ow_items[0].clone();
                        sub.item(
                            PopupMenuItem::new("Choose another app…")
                                .icon(Icon::new(AssetIcon::AppWindow).size(px(14.0)))
                                .on_click(move |_, _, _| {
                                    let p = choose_path.clone();
                                    sta::run_menu(move |owner| {
                                        let _ = fe_win::open_with_dialog(owner, &p);
                                    });
                                }),
                        )
                    },
                );
        }
        MenuKind::Exe => {
            let s_open = shell.clone();
            menu = menu.separator().item(open_with_image_item(
                "Open",
                open_icon,
                AssetIcon::AppWindow,
                Some(Box::new(OpenSelected)),
                move |_, window, cx| {
                    let _ = s_open.update(cx, |s, cx| s.open_selected(window, cx));
                },
            ));
            if single {
                let exe_path = items[0].clone();
                menu = menu.item(
                    PopupMenuItem::new("Run as administrator")
                        .icon(Icon::new(AssetIcon::Shield).size(px(14.0)))
                        .on_click(move |_, _, _| {
                            fe_win::run_as_admin(&exe_path);
                        }),
                );
            }
        }
        MenuKind::Folders | MenuKind::Empty | MenuKind::Mixed => {}
    }

    let current_dir = shell_ent
        .read(cx)
        .workspace
        .active_pane()
        .active_tab()
        .path()
        .to_path_buf();

    menu.separator()
        .item(item_with_icon(
            "Properties",
            AssetIcon::Wrench,
            Some(Box::new(ShowProperties)),
            is_home,
        ))
        .separator()
        .submenu("Windows integration", window, cx, move |sub, _, cx| {
            let fm_on = fe_win::default_fm::is_enabled(fe_win::default_fm::CLASSES);
            let catch_on = crate::settings::app_settings(cx).explorer_catch_enabled;
            let dlg_on = fe_win::dialog_reg::is_enabled(fe_win::dialog_reg::CLASSES);
            let open_dir = current_dir.clone();

            sub.item(
                PopupMenuItem::new("Windows default apps…").on_click(move |_, _, _| {
                    if let Ok(exe) = std::env::current_exe() {
                        let exe_str = exe.to_string_lossy().into_owned();
                        let _ = fe_win::default_fm::register_app(
                            &exe_str,
                            fe_win::default_fm::CLASSES,
                        );
                    }
                    fe_win::default_fm::open_default_apps_settings();
                }),
            )
            .item(
                PopupMenuItem::new("Set as default file explorer")
                    .checked(fm_on)
                    .on_click(move |_, window, cx| {
                        use gpui_kit::component::{
                            WindowExt,
                            button::{Button, ButtonVariants as _},
                            dialog::DialogFooter,
                        };
                        if fm_on {
                            if let Err(e) =
                                fe_win::default_fm::disable(fe_win::default_fm::CLASSES)
                            {
                                log::warn!("default_fm::disable failed: {e}");
                            }
                            return;
                        }
                        let Ok(exe) = std::env::current_exe() else {
                            return;
                        };
                        let exe_str = exe.to_string_lossy().into_owned();
                        if let Err(e) =
                            fe_win::default_fm::enable(&exe_str, fe_win::default_fm::CLASSES)
                        {
                            log::warn!("default_fm::enable failed: {e}");
                            return;
                        }
                        if let Some(other) =
                            fe_win::default_fm::other_folder_handler(fe_win::default_fm::CLASSES)
                        {
                            let cmd = other.command.clone();
                            let exe_take = exe_str.clone();
                            window.open_dialog(cx, move |dialog, _, _| {
                                let exe_c = exe_take.clone();
                                dialog
                                    .title("Another folder handler detected")
                                    .w(px(460.0))
                                    .child(div().text_sm().child(format!(
                                        "Another file manager is registered under Directory\\shell:\n{cmd}\n\nTake over folder opens? Its registration will be backed up and restored when you disable Default File Explorer."
                                    )))
                                    .footer(
                                        DialogFooter::new()
                                            .child(
                                                Button::new("fe-fm-take")
                                                    .primary()
                                                    .label("Take over folders")
                                                    .on_click(move |_, window, cx| {
                                                        let _ = fe_win::default_fm::take_over_folders(
                                                            &exe_c,
                                                            fe_win::default_fm::CLASSES,
                                                        );
                                                        window.close_dialog(cx);
                                                        window.refresh();
                                                    }),
                                            )
                                            .child(
                                                Button::new("fe-fm-keep")
                                                    .outline()
                                                    .label("Keep existing")
                                                    .on_click(|_, window, cx| {
                                                        window.close_dialog(cx);
                                                        window.refresh();
                                                    }),
                                            ),
                                    )
                            });
                        }
                    }),
            )
            .item(
                PopupMenuItem::new("Catch hardcoded Explorer windows")
                    .checked(catch_on)
                    .on_click(move |_, _, cx| {
                        crate::set_explorer_catch_enabled(!catch_on, cx);
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("Use as Open/Save file dialog")
                    .checked(dlg_on)
                    .on_click(move |_, window, cx| {
                        use gpui_kit::component::{
                            WindowExt,
                            button::{Button, ButtonVariants as _},
                            dialog::DialogFooter,
                        };
                        if dlg_on {
                            if let Err(e) =
                                fe_win::dialog_reg::disable(fe_win::dialog_reg::CLASSES)
                            {
                                log::warn!("dialog_reg::disable failed: {e}");
                            } else {
                                crate::set_dialog_catch_enabled(false, cx);
                            }
                            return;
                        }
                        let Ok(exe) = std::env::current_exe() else {
                            return;
                        };
                        let Some(dll) =
                            exe.parent().map(|d| d.join(fe_win::dialog_reg::DLL_NAME))
                        else {
                            return;
                        };
                        if !dll.exists() {
                            let expected = dll.display().to_string();
                            window.open_dialog(cx, move |dialog, _, _| {
                                dialog
                                    .title("Dialog DLL not found")
                                    .w(px(460.0))
                                    .child(div().text_sm().child(format!(
                                        "Could not find {} next to fileshelf.exe.\nExpected path:\n{expected}\n\nBuild the workspace with `cargo build` so the DLL is placed beside the executable.",
                                        fe_win::dialog_reg::DLL_NAME
                                    )))
                                    .footer(
                                        DialogFooter::new().child(
                                            Button::new("fe-dlg-ok")
                                                .primary()
                                                .label("OK")
                                                .on_click(|_, window, cx| {
                                                    window.close_dialog(cx);
                                                    window.refresh();
                                                }),
                                        ),
                                    )
                            });
                            return;
                        }
                        let dll_str = dll.to_string_lossy().into_owned();
                        if let Err(e) =
                            fe_win::dialog_reg::enable(&dll_str, fe_win::dialog_reg::CLASSES)
                        {
                            log::warn!("dialog_reg::enable failed: {e}");
                        } else {
                            crate::set_dialog_catch_enabled(true, cx);
                        }
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("Open in Windows File Explorer")
                    .icon(Icon::new(AssetIcon::ExternalLink).size(px(14.0)))
                    .on_click(move |_, _, _| {
                        let arg = if VirtualLocation::from_path(&open_dir).is_some() {
                            "shell:MyComputerFolder".to_string()
                        } else {
                            open_dir.to_string_lossy().into_owned()
                        };
                        fe_win::explorer_catch::quiet_for(std::time::Duration::from_secs(5));
                        fe_win::default_fm::open_place_in_explorer(&arg);
                    }),
            )
        })
}

pub(crate) fn populate_edit_menu(
    menu: PopupMenu,
    focus: FocusHandle,
    shell: WeakEntity<ExplorerShell>,
    cx: &App,
) -> PopupMenu {
    let (undo_label, redo_label, sel_count, can_paste, is_home, allows_multi) = shell
        .upgrade()
        .map(|ent| {
            let s = ent.read(cx);
            let is_home = VirtualLocation::from_path(s.workspace.active_pane().active_tab().path())
                == Some(VirtualLocation::Home);
            let undo = s.undo_stack.peek_undo().map(|op| op.label());
            let redo = s.undo_stack.peek_redo().map(|op| op.label());
            let sel_count = if is_home {
                0
            } else {
                s.selected_paths_in_active_pane().len()
            };
            let can_paste = if is_home {
                false
            } else if s.dry_run {
                s.dry_run_clipboard
                    .as_ref()
                    .is_some_and(|(p, _)| !p.is_empty())
            } else {
                fe_win::clipboard::can_paste()
            };
            let allows_multi = s.allows_multi_select();
            (undo, redo, sel_count, can_paste, is_home, allows_multi)
        })
        .unwrap_or((None, None, 0, false, false, true));

    let has_sel = sel_count > 0;
    let undo_text = match undo_label {
        Some(lbl) => format!("Undo {lbl}"),
        None => "Undo".to_string(),
    };
    let redo_text = match redo_label {
        Some(lbl) => format!("Redo {lbl}"),
        None => "Redo".to_string(),
    };

    menu.action_context(focus)
        .min_w(px(220.0))
        .item(item_with_icon(
            undo_text,
            AssetIcon::Undo2,
            Some(Box::new(UndoAction)),
            undo_label.is_none(),
        ))
        .item(item_with_icon(
            redo_text,
            AssetIcon::Redo2,
            Some(Box::new(RedoAction)),
            redo_label.is_none(),
        ))
        .separator()
        .item(item_with_icon(
            "Cut",
            AssetIcon::Scissors,
            Some(Box::new(CutSelection)),
            !has_sel,
        ))
        .item(item_with_icon(
            "Copy",
            AssetIcon::Copy,
            Some(Box::new(CopySelection)),
            !has_sel,
        ))
        .item(item_with_icon(
            "Paste",
            AssetIcon::ClipboardPaste,
            Some(Box::new(PasteItems)),
            !can_paste,
        ))
        .item(item_with_icon(
            "Rename",
            AssetIcon::TextCursorInput,
            Some(Box::new(RenameSelection)),
            !has_sel,
        ))
        .separator()
        .item(item_with_icon(
            "Select all",
            AssetIcon::SquareCheck,
            Some(Box::new(SelectAll)),
            is_home || !allows_multi,
        ))
        .item(item_with_icon(
            "Select none",
            AssetIcon::Square,
            Some(Box::new(ClearSelection)),
            !has_sel,
        ))
        .item(item_with_icon(
            "Invert selection",
            AssetIcon::ArrowLeftRight,
            Some(Box::new(InvertSelection)),
            is_home || !allows_multi,
        ))
        .separator()
        .item(item_with_icon(
            "Delete",
            AssetIcon::Trash,
            Some(Box::new(DeleteSelection)),
            !has_sel,
        ))
        .item(
            item_with_icon(
                "Delete permanently",
                AssetIcon::Trash,
                Some(Box::new(PermanentDeleteSelection)),
                !has_sel,
            )
            .danger(),
        )
}

pub(crate) fn populate_go_menu(
    mut menu: PopupMenu,
    focus: FocusHandle,
    shell: WeakEntity<ExplorerShell>,
    cx: &App,
) -> PopupMenu {
    let (
        can_back,
        can_forward,
        can_up,
        current_path,
        top_items,
        show_qa,
        show_pc,
        quick_access,
        drives,
        active_pane,
    ) = shell
        .upgrade()
        .map(|ent| {
            let s = ent.read(cx);
            let tab = s.workspace.active_pane().active_tab();
            let mut top: Vec<(&'static str, AssetIcon, PathBuf)> = Vec::with_capacity(4);
            if s.workspace.explorer_show_home() {
                top.push(("Home", AssetIcon::House, s.effective_home_path()));
            }
            if s.workspace.explorer_show_favorites() {
                top.push((
                    "Favorites",
                    AssetIcon::Star,
                    VirtualLocation::Favorites.path(),
                ));
            }
            if s.workspace.explorer_show_recent() {
                top.push(("Recent", AssetIcon::Clock, VirtualLocation::Recent.path()));
            }
            if s.workspace.explorer_show_frequent() {
                top.push((
                    "Frequent",
                    AssetIcon::CalendarClock,
                    VirtualLocation::Frequent.path(),
                ));
            }
            if s.workspace.explorer_show_recycle_bin() {
                top.push((
                    "Recycle Bin",
                    AssetIcon::Trash,
                    VirtualLocation::RecycleBin.path(),
                ));
            }
            (
                tab.can_go_back(),
                tab.can_go_forward(),
                tab.can_go_up(),
                tab.path().to_path_buf(),
                top,
                s.workspace.explorer_show_quick_access(),
                s.workspace.explorer_show_this_pc(),
                s.quick_access
                    .iter()
                    .map(|item| {
                        (
                            item.path().to_path_buf(),
                            s.quick_access_display_name(item),
                            s.quick_access_display_icon(item),
                        )
                    })
                    .collect::<Vec<(PathBuf, String, AssetIcon)>>(),
                s.drives.clone(),
                s.workspace.active_pane_id(),
            )
        })
        .unwrap_or((
            false,
            false,
            false,
            PathBuf::new(),
            Vec::new(),
            false,
            false,
            Vec::new(),
            Vec::new(),
            fe_core::PaneId(0),
        ));

    let can_set_home = !current_path.as_os_str().is_empty()
        && VirtualLocation::from_path(&current_path) != Some(VirtualLocation::Home);
    let s_set_home = shell.clone();
    let set_home_path = current_path.clone();

    menu = menu
        .action_context(focus)
        .min_w(px(220.0))
        .max_h(px(1600.0))
        .item(item_with_icon(
            "Back",
            AssetIcon::ArrowLeft,
            Some(Box::new(GoBack)),
            !can_back,
        ))
        .item(item_with_icon(
            "Forward",
            AssetIcon::ArrowRight,
            Some(Box::new(GoForward)),
            !can_forward,
        ))
        .item(item_with_icon(
            "Up one level",
            AssetIcon::ArrowUp,
            Some(Box::new(GoUp)),
            !can_up,
        ))
        .item(item_with_icon(
            "Refresh",
            AssetIcon::RotateCw,
            Some(Box::new(Refresh)),
            false,
        ))
        .item(
            PopupMenuItem::new("Set as Home")
                .icon(Icon::new(AssetIcon::House).size(px(14.0)))
                .disabled(!can_set_home)
                .on_click(move |_, _, cx| {
                    let p = set_home_path.clone();
                    let _ = s_set_home.update(cx, |s, cx| {
                        s.set_custom_home_dir(p, cx);
                    });
                }),
        );

    // Mirror the Explorer sidebar panel: replace category headers with separators only when
    // another category appeared above.
    let qa_items: Vec<(PathBuf, String, AssetIcon)> = if show_qa { quick_access } else { Vec::new() };
    let pc_items: Vec<DriveInfo> = if show_pc { drives } else { Vec::new() };

    if !top_items.is_empty() || !qa_items.is_empty() || !pc_items.is_empty() {
        menu = menu.separator();
    }

    let mut had_category_above = false;
    if !top_items.is_empty() {
        for (label, icon, path) in top_items {
            let s_nav = shell.clone();
            menu = menu.item(
                PopupMenuItem::new(label)
                    .icon(Icon::new(icon).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let p = path.clone();
                        let _ = s_nav.update(cx, |s, cx| {
                            s.navigate_pane(active_pane, p, window, cx);
                        });
                    }),
            );
        }
        had_category_above = true;
    }

    if !qa_items.is_empty() {
        if had_category_above {
            menu = menu.separator();
        }
        for (path, label, icon) in qa_items {
            let s_nav = shell.clone();
            menu = menu.item(
                PopupMenuItem::new(label)
                    .icon(Icon::new(icon).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let p = path.clone();
                        let _ = s_nav.update(cx, |s, cx| {
                            s.navigate_pane(active_pane, p, window, cx);
                        });
                    }),
            );
        }
        had_category_above = true;
    }

    if !pc_items.is_empty() {
        if had_category_above {
            menu = menu.separator();
        }
        for drive in pc_items {
            let s_nav = shell.clone();
            let path = drive.root().to_path_buf();
            let label = drive.display_name();
            menu = menu.item(
                PopupMenuItem::new(label)
                    .icon(Icon::new(AssetIcon::HardDrive).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let p = path.clone();
                        let _ = s_nav.update(cx, |s, cx| {
                            s.navigate_pane(active_pane, p, window, cx);
                        });
                    }),
            );
        }
    }

    menu
}

pub(crate) fn populate_window_menu(
    mut menu: PopupMenu,
    focus: FocusHandle,
    shell: WeakEntity<ExplorerShell>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let current_id = window.window_handle().window_id();
    let tab_count = shell
        .upgrade()
        .map(|ent| ent.read(cx).workspace.active_pane().tabs().len())
        .unwrap_or(1);
    let open_windows = list_windows(current_id, cx);
    let multi_win = open_windows.len() > 1;

    menu = menu
        .action_context(focus)
        .min_w(px(230.0))
        .item(item_with_icon(
            "Show previous tab",
            AssetIcon::ChevronLeft,
            Some(Box::new(PrevTab)),
            tab_count < 2,
        ))
        .item(item_with_icon(
            "Show next tab",
            AssetIcon::ChevronRight,
            Some(Box::new(NextTab)),
            tab_count < 2,
        ))
        .item(item_with_icon(
            "Move tab to new window",
            AssetIcon::ExternalLink,
            Some(Box::new(MoveTabToNewWindow)),
            false,
        ))
        .item(item_with_icon(
            "Merge all windows",
            AssetIcon::Layers,
            Some(Box::new(MergeAllWindows)),
            !multi_win,
        ))
        .separator()
        .item(item_with_icon(
            "Bring all to front",
            AssetIcon::AppWindow,
            Some(Box::new(BringAllToFront)),
            !multi_win,
        ))
        .item(item_with_icon(
            "Cycle through windows",
            AssetIcon::RefreshCw,
            Some(Box::new(CycleWindows)),
            !multi_win,
        ));

    if !open_windows.is_empty() {
        menu = menu.separator();
        if open_windows.len() <= 8 {
            for win in open_windows {
                let handle = win.handle;
                menu = menu.item(
                    PopupMenuItem::new(win.title)
                        .checked(win.is_current)
                        .on_click(move |_, _, cx| {
                            activate_window(handle, cx);
                        }),
                );
            }
        } else {
            for win in open_windows.iter().take(7) {
                let handle = win.handle;
                menu = menu.item(
                    PopupMenuItem::new(win.title.clone())
                        .checked(win.is_current)
                        .on_click(move |_, _, cx| {
                            activate_window(handle, cx);
                        }),
                );
            }
            let overflow = Arc::new(open_windows[7..].to_vec());
            menu = menu.submenu("More…", window, cx, move |mut sub, _, _| {
                for win in overflow.iter() {
                    let handle = win.handle;
                    sub = sub.item(
                        PopupMenuItem::new(win.title.clone())
                            .checked(win.is_current)
                            .on_click(move |_, _, cx| {
                                activate_window(handle, cx);
                            }),
                    );
                }
                sub
            });
        }
    }

    menu
}

pub(crate) fn populate_help_menu(menu: PopupMenu, focus: FocusHandle) -> PopupMenu {
    menu.action_context(focus)
        .min_w(px(180.0))
        .item(
            PopupMenuItem::new("Shortcuts")
                .icon(Icon::new(AssetIcon::Keyboard).size(px(14.0)))
                .on_click(|_, window, cx| {
                    crate::dialogs::open_shortcuts_dialog(window, cx);
                }),
        )
        .item(
            PopupMenuItem::new("About")
                .icon(Icon::new(AssetIcon::Info).size(px(14.0)))
                .on_click(|_, window, cx| {
                    crate::dialogs::open_about_dialog(window, cx);
                }),
        )
}
