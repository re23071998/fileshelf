//! Custom Windows 11-inspired context menus (Group 2D) styled with `gpui-kit`.
//!
//! Includes a shared `View`, `Sort by`, and `Group by` builder reused by both the title bar
//! dropdowns and the empty-space context menu so they never drift apart.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fe_core::{
    GroupBy, HomeMode, PaneId, SortField, SortOrder, SplitDirection, ViewMode, VirtualLocation,
};
use fe_win::{openwith, sta};
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, h_flex,
    menu::{PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::*;

use crate::actions::{
    CopyAsPath, CreateShortcut, CustomizeView, GroupAscending, GroupByCreated, GroupByModified,
    GroupByName, GroupByNone, GroupBySize, GroupByType, GroupDescending, NewEmptyFile, NewFolder,
    NewFolderFromSelection,
    OpenInTerminal, OpenSelected, SetAsGlobalViewDefault, ShowProperties, SortAscending,
    SortByCreated, SortByModified,
    SortByName, SortBySize, SortByType, SortDescending, ToggleDotfiles, ToggleFileExtensions,
    ToggleHiddenFiles, TogglePathBar, ToggleRightPanel, ToggleSidebar, ToggleStatusBar,
    ToggleTabBar, ToggleUseGlobalViewSettings, UndoAction, ViewAsColumns, ViewAsDetails,
    ViewAsIcons, ViewAsLargeIcons, ViewAsPictures, ViewAsSmallIcons, ViewAsTreeDetails,
};
use crate::open_explorer_window;
use crate::shell::{ExplorerShell, bgra_to_render_image};

const ARCHIVE_EXTS: &[&str] = &[
    "zip", "rar", "7z", "tar", "gz", "tgz", "xz", "txz", "zst", "tzst", "bz2", "tbz2", "tbz",
    "iso", "cab", "cbz", "cbr", "cb7", "cbt", "jar", "apk", "nupkg", "vsix",
];

const EXE_EXTS: &[&str] = &["exe", "bat", "cmd", "com", "msi", "scr"];

#[derive(Clone)]
pub(crate) struct CachedOpenWithApp {
    pub name: String,
    pub icon: Option<Arc<RenderImage>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuKind {
    Empty,
    Folders,
    Exe,
    Archives,
    Files,
    Mixed,
}

fn path_ext_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
}

fn is_archive_path(path: &Path) -> bool {
    !path.is_dir()
        && (path_ext_lower(path).is_some_and(|e| ARCHIVE_EXTS.contains(&e.as_str()))
            || crate::archive_view::is_browsable_by_name(path))
}

fn is_exe_path(path: &Path) -> bool {
    !path.is_dir() && path_ext_lower(path).is_some_and(|e| EXE_EXTS.contains(&e.as_str()))
}

pub(crate) fn classify_selection(items: &[PathBuf]) -> MenuKind {
    if items.is_empty() {
        return MenuKind::Empty;
    }
    let all_dirs = items.iter().all(|p| p.is_dir());
    if all_dirs {
        return MenuKind::Folders;
    }
    let any_dir = items.iter().any(|p| p.is_dir());
    if any_dir {
        return MenuKind::Mixed;
    }
    if items.iter().all(|p| is_exe_path(p)) {
        return MenuKind::Exe;
    }
    if items.iter().all(|p| is_archive_path(p)) {
        return MenuKind::Archives;
    }
    MenuKind::Files
}

fn archive_stem(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let lower = name.to_ascii_lowercase();
    for compound in [".tar.gz", ".tar.xz", ".tar.zst", ".tar.bz2"] {
        if lower.ends_with(compound) {
            return name[..name.len() - compound.len()].to_string();
        }
    }
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or(name)
}

pub(crate) fn open_icon_cache_key(path: &Path) -> Option<String> {
    let ext = path_ext_lower(path)?;
    if ext == "exe" {
        Some(path.to_string_lossy().into_owned())
    } else {
        Some(format!(".{ext}"))
    }
}

/// Snapshot of view/sort toggles used by both title bar dropdowns and context menus.
#[derive(Clone, Copy)]
pub(crate) struct MenuViewState {
    pub sort_field: SortField,
    pub sort_order: SortOrder,
    pub group_by: GroupBy,
    pub group_order: SortOrder,
    pub view_mode: ViewMode,
    pub sidebar_open: bool,
    pub right_panel_open: bool,
    pub tab_bar_open: bool,
    pub path_bar_open: bool,
    pub status_bar_open: bool,
    pub show_hidden: bool,
    pub show_dotfiles: bool,
    pub show_extensions: bool,
    pub use_global_view: bool,
    pub is_home: bool,
    pub sort_locked: bool,
}

pub(crate) fn populate_group_by_menu(
    menu: PopupMenu,
    focus: FocusHandle,
    active_group_by: GroupBy,
    active_group_order: SortOrder,
) -> PopupMenu {
    let menu = menu
        .action_context(focus)
        .menu_with_check("(None)", active_group_by == GroupBy::None, Box::new(GroupByNone))
        .separator()
        .menu_with_check("Name", active_group_by == GroupBy::Name, Box::new(GroupByName))
        .menu_with_check(
            "Date",
            active_group_by == GroupBy::Modified,
            Box::new(GroupByModified),
        )
        .menu_with_check("Type", active_group_by == GroupBy::Type, Box::new(GroupByType))
        .menu_with_check("Size", active_group_by == GroupBy::Size, Box::new(GroupBySize))
        .menu_with_check(
            "Date created",
            active_group_by == GroupBy::Created,
            Box::new(GroupByCreated),
        )
        .menu_with_check(
            "Date modified",
            active_group_by == GroupBy::Modified,
            Box::new(GroupByModified),
        )
        .separator();

    if active_group_by == GroupBy::None {
        menu.item(PopupMenuItem::new("Ascending").disabled(true))
            .item(PopupMenuItem::new("Descending").disabled(true))
    } else {
        menu.menu_with_check(
            "Ascending",
            active_group_order == SortOrder::Asc,
            Box::new(GroupAscending),
        )
        .menu_with_check(
            "Descending",
            active_group_order == SortOrder::Desc,
            Box::new(GroupDescending),
        )
    }
}

pub(crate) fn populate_sort_menu(
    menu: PopupMenu,
    focus: FocusHandle,
    state: MenuViewState,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    if state.is_home {
        return menu
            .action_context(focus)
            .item(PopupMenuItem::new("Name").disabled(true))
            .item(PopupMenuItem::new("Date").disabled(true))
            .item(PopupMenuItem::new("Type").disabled(true))
            .item(PopupMenuItem::new("More").disabled(true))
            .separator()
            .item(PopupMenuItem::new("Ascending").disabled(true))
            .item(PopupMenuItem::new("Descending").disabled(true))
            .separator()
            .item(PopupMenuItem::new("Group by").disabled(true));
    }
    if state.sort_locked {
        let f_group = focus.clone();
        return menu
            .action_context(focus)
            .item(PopupMenuItem::new("Date accessed").checked(true).disabled(true))
            .separator()
            .item(PopupMenuItem::new("Name").disabled(true))
            .item(PopupMenuItem::new("Date").disabled(true))
            .item(PopupMenuItem::new("Type").disabled(true))
            .item(PopupMenuItem::new("More").disabled(true))
            .separator()
            .item(PopupMenuItem::new("Ascending").disabled(true))
            .item(PopupMenuItem::new("Descending").disabled(true))
            .separator()
            .submenu("Group by", window, cx, move |sub, _, _| {
                populate_group_by_menu(sub, f_group.clone(), state.group_by, state.group_order)
            });
    }
    let f_more = focus.clone();
    let f_group = focus.clone();
    menu.action_context(focus)
        .menu_with_check("Name", state.sort_field == SortField::Name, Box::new(SortByName))
        .menu_with_check(
            "Date",
            state.sort_field == SortField::Modified,
            Box::new(SortByModified),
        )
        .menu_with_check("Type", state.sort_field == SortField::Type, Box::new(SortByType))
        .submenu("More", window, cx, move |sub, _, _| {
            sub.action_context(f_more.clone())
                .menu_with_check("Size", state.sort_field == SortField::Size, Box::new(SortBySize))
                .menu_with_check(
                    "Date created",
                    state.sort_field == SortField::Created,
                    Box::new(SortByCreated),
                )
                .menu_with_check(
                    "Date modified",
                    state.sort_field == SortField::Modified,
                    Box::new(SortByModified),
                )
        })
        .separator()
        .menu_with_check(
            "Ascending",
            state.sort_order == SortOrder::Asc,
            Box::new(SortAscending),
        )
        .menu_with_check(
            "Descending",
            state.sort_order == SortOrder::Desc,
            Box::new(SortDescending),
        )
        .separator()
        .submenu("Group by", window, cx, move |sub, _, _| {
            populate_group_by_menu(sub, f_group.clone(), state.group_by, state.group_order)
        })
}

pub(crate) fn populate_view_menu(
    menu: PopupMenu,
    focus: FocusHandle,
    state: MenuViewState,
    include_ui_toggles: bool,
) -> PopupMenu {
    let view_item = |icon: Icon, text: &'static str| {
        move |_: &mut Window, _cx: &mut App| {
            h_flex()
                .gap(px(8.0))
                .items_center()
                .child(icon.clone().size(px(14.0)))
                .child(text)
        }
    };
    let large_icons_icon = || {
        Icon::new(AssetIcon::GalleryVerticalEnd)
            .size(px(14.0))
            .rotate(radians(std::f32::consts::PI))
    };
    let mut menu = menu.action_context(focus).max_h(px(1200.0));
    if state.is_home {
        menu = menu
            .item(
                PopupMenuItem::new("as Pictures")
                    .icon(Icon::new(IconName::LayoutDashboard).size(px(14.0)))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("as Large Icons")
                    .icon(large_icons_icon())
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("as Icons")
                    .icon(Icon::new(AssetIcon::LayoutGrid).size(px(14.0)))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("as Small Icons")
                    .icon(Icon::new(AssetIcon::Grid3x3).size(px(14.0)))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("as Details")
                    .icon(Icon::new(IconName::Menu).size(px(14.0)))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("as Tree Details")
                    .icon(Icon::new(AssetIcon::ListTree).size(px(14.0)))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("as Columns")
                    .icon(Icon::new(AssetIcon::Columns3).size(px(14.0)))
                    .disabled(true),
            );
    } else {
        menu = menu
            .menu_element_with_check(
                state.view_mode == ViewMode::Pictures,
                Box::new(ViewAsPictures),
                view_item(Icon::new(IconName::LayoutDashboard), "as Pictures"),
            )
            .menu_element_with_check(
                state.view_mode == ViewMode::LargeIcons,
                Box::new(ViewAsLargeIcons),
                view_item(large_icons_icon(), "as Large Icons"),
            )
            .menu_element_with_check(
                state.view_mode == ViewMode::Icons,
                Box::new(ViewAsIcons),
                view_item(Icon::new(AssetIcon::LayoutGrid), "as Icons"),
            )
            .menu_element_with_check(
                state.view_mode == ViewMode::SmallIcons,
                Box::new(ViewAsSmallIcons),
                view_item(Icon::new(AssetIcon::Grid3x3), "as Small Icons"),
            )
            .menu_element_with_check(
                state.view_mode == ViewMode::Details,
                Box::new(ViewAsDetails),
                view_item(Icon::new(IconName::Menu), "as Details"),
            )
            .menu_element_with_check(
                state.view_mode == ViewMode::TreeDetails,
                Box::new(ViewAsTreeDetails),
                view_item(Icon::new(AssetIcon::ListTree), "as Tree Details"),
            )
            .menu_element_with_check(
                state.view_mode == ViewMode::Columns,
                Box::new(ViewAsColumns),
                view_item(Icon::new(AssetIcon::Columns3), "as Columns"),
            );
    }

    if include_ui_toggles {
        menu = menu
            .separator()
            .menu_element_with_check(
                state.sidebar_open,
                Box::new(ToggleSidebar),
                view_item(Icon::new(IconName::PanelLeft), "Show Left Sidebar"),
            )
            .menu_element_with_check(
                state.right_panel_open,
                Box::new(ToggleRightPanel),
                view_item(Icon::new(IconName::PanelRight), "Show Right Panel"),
            )
            .separator()
            .menu_element_with_check(
                state.tab_bar_open,
                Box::new(ToggleTabBar),
                view_item(Icon::new(AssetIcon::AppWindow), "Show Tab Bar"),
            );
        if state.is_home {
            menu = menu.item(
                PopupMenuItem::new("Show Path Bar")
                    .icon(Icon::new(AssetIcon::SquareSlash).size(px(14.0)))
                    .disabled(true),
            );
        } else {
            menu = menu.menu_element_with_check(
                state.path_bar_open,
                Box::new(TogglePathBar),
                view_item(Icon::new(AssetIcon::SquareSlash), "Show Path Bar"),
            );
        }
        menu = menu.menu_element_with_check(
            state.status_bar_open,
            Box::new(ToggleStatusBar),
            view_item(Icon::new(IconName::PanelBottom), "Show Status Bar"),
        );
    }

    if state.is_home {
        return menu
            .separator()
            .item(
                PopupMenuItem::new("Show Hidden Files")
                    .icon(Icon::new(IconName::Eye).size(px(14.0)))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("Show Dotfiles")
                    .icon(Icon::new(IconName::Asterisk).size(px(14.0)))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("Show File Extensions")
                    .icon(Icon::new(IconName::FileText).size(px(14.0)))
                    .disabled(true),
            )
            .separator()
            .item(
                PopupMenuItem::new("Set as Global Default")
                    .icon(Icon::new(AssetIcon::Grid2x2Check).size(px(14.0)))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("Use Global View Settings")
                    .icon(Icon::new(IconName::Globe).size(px(14.0)))
                    .disabled(true),
            )
            .item(
                PopupMenuItem::new("Customize View…")
                    .icon(Icon::new(IconName::Settings2).size(px(14.0)))
                    .disabled(true),
            );
    }

    menu.separator()
        .menu_element_with_check(
            state.show_hidden,
            Box::new(ToggleHiddenFiles),
            view_item(Icon::new(IconName::Eye), "Show Hidden Files"),
        )
        .menu_element_with_check(
            state.show_dotfiles,
            Box::new(ToggleDotfiles),
            view_item(Icon::new(IconName::Asterisk), "Show Dotfiles"),
        )
        .menu_element_with_check(
            state.show_extensions,
            Box::new(ToggleFileExtensions),
            view_item(Icon::new(IconName::FileText), "Show File Extensions"),
        )
        .separator()
        .menu_element(
            Box::new(SetAsGlobalViewDefault),
            view_item(Icon::new(AssetIcon::Grid2x2Check), "Set as Global Default"),
        )
        .menu_element_with_check(
            state.use_global_view,
            Box::new(ToggleUseGlobalViewSettings),
            view_item(Icon::new(IconName::Globe), "Use Global View Settings"),
        )
        .menu_element(
            Box::new(CustomizeView),
            view_item(Icon::new(IconName::Settings2), "Customize View…"),
        )
}

fn build_quick_action_button(
    id: &'static str,
    icon: AssetIcon,
    label: &'static str,
    danger: bool,
    cx: &App,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let fg = if danger {
        cx.theme().danger
    } else {
        cx.theme().foreground
    };
    let hover_bg = if danger {
        cx.theme().danger.opacity(0.14)
    } else {
        cx.theme().accent
    };
    v_flex()
        .id(id)
        .flex_1()
        .min_w(px(54.0))
        .h(px(46.0))
        .rounded(px(5.0))
        .items_center()
        .justify_center()
        .gap(px(3.0))
        .cursor_default()
        .text_color(fg)
        .hover(move |s| s.bg(hover_bg))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_click(window, cx);
        })
        .child(Icon::new(icon).size(px(16.0)))
        .child(div().text_size(px(11.0)).child(label))
}

pub(crate) fn item_with_icon(
    label: impl Into<SharedString>,
    icon: AssetIcon,
    action: Option<Box<dyn Action>>,
    disabled: bool,
) -> PopupMenuItem {
    let mut item = PopupMenuItem::new(label)
        .icon(Icon::new(icon).size(px(14.0)))
        .disabled(disabled);
    if let Some(action) = action {
        item = item.action(action);
    }
    item
}

fn compress_submenu(
    menu: PopupMenu,
    shell: WeakEntity<ExplorerShell>,
    items: &[PathBuf],
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let has_winrar = crate::archive_view::winrar().is_some();
    let items_zip = items.to_vec();
    let items_rar = items.to_vec();
    let items_7z = items.to_vec();
    let items_more = items.to_vec();
    let s_zip = shell.clone();
    let s_rar = shell.clone();
    let s_7z = shell.clone();
    let s_more = shell;

    menu.submenu_with_icon(
        Some(Icon::new(AssetIcon::FolderArchive).size(px(14.0))),
        "Compress to…",
        window,
        cx,
        move |sub, _, _| {
            let items_zip = items_zip.clone();
            let items_rar = items_rar.clone();
            let items_7z = items_7z.clone();
            let items_more = items_more.clone();
            let s_zip = s_zip.clone();
            let s_rar = s_rar.clone();
            let s_7z = s_7z.clone();
            let s_more = s_more.clone();

            let mut rar_item = PopupMenuItem::new("RAR File")
                .icon(Icon::new(AssetIcon::Archive).size(px(14.0)))
                .disabled(!has_winrar);
            if has_winrar {
                rar_item = rar_item.on_click(move |_, window, cx| {
                    let _ = s_rar.update(cx, |s, cx| {
                        s.compress_items(
                            items_rar.clone(),
                            crate::archive_ops::CompressTargetFormat::Rar,
                            5,
                            None,
                            None,
                            window,
                            cx,
                        );
                    });
                });
            }

            sub.item(
                PopupMenuItem::new("ZIP File")
                    .icon(Icon::new(AssetIcon::Archive).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let _ = s_zip.update(cx, |s, cx| {
                            s.compress_items(
                                items_zip.clone(),
                                crate::archive_ops::CompressTargetFormat::Zip,
                                5,
                                None,
                                None,
                                window,
                                cx,
                            );
                        });
                    }),
            )
            .item(rar_item)
            .item(
                PopupMenuItem::new("7Z File")
                    .icon(Icon::new(AssetIcon::Archive).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let _ = s_7z.update(cx, |s, cx| {
                            s.compress_items(
                                items_7z.clone(),
                                crate::archive_ops::CompressTargetFormat::SevenZ,
                                5,
                                None,
                                None,
                                window,
                                cx,
                            );
                        });
                    }),
            )
            .separator()
            .item(
                PopupMenuItem::new("More options…")
                    .icon(Icon::new(AssetIcon::SlidersHorizontal).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let _ = s_more.update(cx, |s, cx| {
                            s.open_compress_options_dialog(items_more.clone(), window, cx);
                        });
                    }),
            )
        },
    )
}

fn extract_submenu(
    menu: PopupMenu,
    shell: WeakEntity<ExplorerShell>,
    items: &[PathBuf],
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let named_label = if items.len() > 1 {
        "Extract each to its own folder".to_string()
    } else {
        let stem = items.first().map(|p| archive_stem(p)).unwrap_or_default();
        format!("Extract to \"{stem}\\\"")
    };
    let items_here = items.to_vec();
    let items_smart = items.to_vec();
    let items_named = items.to_vec();
    let items_to = items.to_vec();
    let s_here = shell.clone();
    let s_smart = shell.clone();
    let s_named = shell.clone();
    let s_to = shell;

    menu.submenu_with_icon(
        Some(Icon::new(AssetIcon::FolderOutput).size(px(14.0))),
        "Extract…",
        window,
        cx,
        move |sub, _, _| {
            let items_here = items_here.clone();
            let items_smart = items_smart.clone();
            let items_named = items_named.clone();
            let items_to = items_to.clone();
            let s_here = s_here.clone();
            let s_smart = s_smart.clone();
            let s_named = s_named.clone();
            let s_to = s_to.clone();

            sub.item(
                PopupMenuItem::new("Extract here")
                    .icon(Icon::new(AssetIcon::FolderDown).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let _ = s_here.update(cx, |s, cx| {
                            s.extract_archives(
                                items_here.clone(),
                                crate::archive_ops::ArchiveExtractMode::Here,
                                window,
                                cx,
                            );
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Smart extract")
                    .icon(Icon::new(AssetIcon::Zap).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let _ = s_smart.update(cx, |s, cx| {
                            s.extract_archives(
                                items_smart.clone(),
                                crate::archive_ops::ArchiveExtractMode::Smart,
                                window,
                                cx,
                            );
                        });
                    }),
            )
            .item(
                PopupMenuItem::new(named_label.clone())
                    .icon(Icon::new(AssetIcon::FolderInput).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let _ = s_named.update(cx, |s, cx| {
                            s.extract_archives(
                                items_named.clone(),
                                crate::archive_ops::ArchiveExtractMode::Named,
                                window,
                                cx,
                            );
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Extract to…")
                    .icon(Icon::new(AssetIcon::FolderSearch).size(px(14.0)))
                    .on_click(move |_, window, cx| {
                        let _ = s_to.update(cx, |s, cx| {
                            s.open_extract_to_dialog(items_to.clone(), window, cx);
                        });
                    }),
            )
        },
    )
}

pub(crate) fn open_file_location_item(
    shell: WeakEntity<ExplorerShell>,
    pane_id: PaneId,
    target: PathBuf,
) -> Option<PopupMenuItem> {
    let parent = target.parent()?.to_path_buf();
    Some(
        PopupMenuItem::new("Open file location")
            .icon(Icon::new(AssetIcon::FolderSearch).size(px(14.0)))
            .on_click(move |_, window, cx| {
                let parent = parent.clone();
                let target = target.clone();
                let _ = shell.update(cx, |s, cx| {
                    s.navigate_pane(pane_id, parent, window, cx);
                    if let Some(pane) = s.workspace.pane_mut(pane_id) {
                        pane.active_tab_mut().set_selected_path(Some(target));
                    }
                    cx.notify();
                });
            }),
    )
}

fn favorites_menu_item(
    all_favorited: bool,
    shell: WeakEntity<ExplorerShell>,
    paths: Vec<PathBuf>,
) -> PopupMenuItem {
    if all_favorited {
        PopupMenuItem::new("Remove from Favorites")
            .icon(Icon::new(AssetIcon::StarOff).size(px(14.0)))
            .on_click(move |_, _, cx| {
                let paths = paths.clone();
                let _ = shell.update(cx, |s, cx| {
                    s.remove_from_favorites(paths, cx);
                });
            })
    } else {
        PopupMenuItem::new("Add to Favorites")
            .icon(Icon::new(AssetIcon::Star).size(px(14.0)))
            .on_click(move |_, _, cx| {
                let paths = paths.clone();
                let _ = shell.update(cx, |s, cx| {
                    s.add_to_favorites(paths, cx);
                });
            })
    }
}

pub(crate) fn open_with_image_item(
    label: impl Into<SharedString>,
    image: Option<Arc<RenderImage>>,
    fallback: AssetIcon,
    action: Option<Box<dyn Action>>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> PopupMenuItem {
    let label: SharedString = label.into();
    let mut item = PopupMenuItem::element(move |_, _cx| {
        let icon_el: AnyElement = if let Some(img_arc) = image.clone() {
            img(img_arc)
                .w(px(16.0))
                .h(px(16.0))
                .object_fit(ObjectFit::Contain)
                .flex_shrink_0()
                .into_any_element()
        } else {
            Icon::new(fallback)
                .size(px(14.0))
                .flex_shrink_0()
                .into_any_element()
        };
        // Pull left across PopupMenu's reserved empty icon column so the image sits on the same
        // vertical spine as every other row's icon.
        h_flex()
            .ml(px(-16.0))
            .gap(px(6.0))
            .items_center()
            .child(
                div()
                    .w(px(16.0))
                    .h(px(16.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon_el),
            )
            .child(div().flex_1().min_w_0().truncate().child(label.clone()))
    })
    .on_click(on_click);
    if let Some(action) = action {
        item = item.action(action);
    }
    item
}

impl ExplorerShell {
    pub(crate) fn menu_view_state(&self, cx: &App) -> MenuViewState {
        let active_tab = self.workspace.active_pane().active_tab();
        MenuViewState {
            sort_field: active_tab.sort_field(),
            sort_order: active_tab.sort_order(),
            group_by: active_tab.group_by(),
            group_order: active_tab.group_order(),
            view_mode: active_tab.view_mode(),
            sidebar_open: self.workspace.sidebar_expanded(),
            right_panel_open: self.workspace.right_panel_visible(),
            tab_bar_open: self.workspace.tab_bar_visible(),
            path_bar_open: self.workspace.path_bar_visible(),
            status_bar_open: self.workspace.status_bar_visible(),
            show_hidden: active_tab.show_hidden(),
            show_dotfiles: active_tab.show_dotfiles(),
            show_extensions: active_tab.show_extensions(),
            use_global_view: crate::settings::is_using_global_view(active_tab.path(), cx),
            is_home: VirtualLocation::from_path(active_tab.path()) == Some(VirtualLocation::Home),
            sort_locked: VirtualLocation::from_path(active_tab.path())
                .is_some_and(VirtualLocation::is_sort_locked),
        }
    }

    pub(crate) fn dismiss_context_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_dropdown = self.open_crumb_dropdown.take().is_some();
        if self.context_menu.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        } else if had_dropdown {
            cx.notify();
        }
    }

    /// Dropdown menu opened when clicking a path-bar chevron arrow (`>`),
    /// listing the immediate subfolders of `dir` for quick sibling/child navigation.
    pub(crate) fn open_breadcrumb_children_menu(
        &mut self,
        pane_id: PaneId,
        dir: PathBuf,
        active_child: Option<PathBuf>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_crumb_dropdown.as_ref() == Some(&(pane_id, dir.clone()))
            && self.context_menu.is_some()
        {
            self.dismiss_context_menu(window, cx);
            return;
        }

        let (show_hidden, show_dotfiles) = self
            .workspace
            .pane(pane_id)
            .map(|p| {
                let t = p.active_tab();
                (t.show_hidden(), t.show_dotfiles())
            })
            .unwrap_or((false, false));

        let is_archive = crate::archive_view::split(&dir).is_some();
        let mut subdirs: Vec<(String, PathBuf, String)> =
            if let Some((archive, inner)) = crate::archive_view::split(&dir) {
                crate::archive_view::list_inside(&archive, &inner)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| e.is_dir() && (show_dotfiles || !e.is_dotfile()))
                    .map(|e| {
                        let key = crate::shell::icon_cache_key(&e);
                        (e.name().to_string(), e.path().to_path_buf(), key)
                    })
                    .collect()
            } else {
                fe_win::list_directory(
                    &dir,
                    SortField::Name,
                    SortOrder::Asc,
                    show_hidden,
                    show_dotfiles,
                )
                .unwrap_or_default()
                .into_iter()
                .filter(|e| e.is_dir())
                .map(|e| {
                    let key = crate::shell::icon_cache_key(&e);
                    (e.name().to_string(), e.path().to_path_buf(), key)
                })
                .collect()
            };
        subdirs.sort_by(|a, b| fe_core::natural_cmp(&a.0, &b.0));

        // Pre-request any uncached Windows shell folder icons so custom desktop.ini icons
        // (Desktop, Documents, Downloads, Pictures, etc.) appear immediately or pop in on load.
        if !is_archive {
            for (_, child_path, cache_key) in &subdirs {
                if !self.icon_cache.contains_key(cache_key) {
                    self.icon_pool.request(
                        cache_key.clone(),
                        child_path.clone(),
                        24,
                        fe_win::ImageKind::Icon,
                    );
                }
            }
        }

        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();
        let anchor_pos = point(position.x, position.y + px(8.0));
        // Compute remaining height below the path bar (leaving room for PopupMenu padding and the
        // 6px snap_to_window margin) so the menu never overflows and gets pushed up over the bar.
        let max_h = (window.viewport_size().height - anchor_pos.y - px(24.0)).max(px(160.0));
        let active_key = active_child.as_deref().map(fe_core::normalize_folder_key);

        self.show_context_menu(anchor_pos, window, cx, move |mut menu, _, _| {
            menu = menu
                .action_context(focus.clone())
                .min_w(px(200.0))
                .max_h(max_h)
                .scrollable(true);
            if subdirs.is_empty() {
                return menu.item(PopupMenuItem::new("(No subfolders)").disabled(true));
            }
            for (name, child_path, cache_key) in subdirs {
                let is_active = active_key
                    .as_deref()
                    .is_some_and(|k| k == fe_core::normalize_folder_key(&child_path));
                let s = shell.clone();
                let s_icon = shell.clone();
                let target = child_path.clone();
                let label: SharedString = name.into();
                menu = menu.item(
                    PopupMenuItem::element(move |_, cx| {
                        let shell_icon = s_icon.upgrade().and_then(|sh| {
                            let guard = sh.read(cx);
                            guard
                                .icon_cache
                                .get(&cache_key)
                                .and_then(|o| o.clone())
                                .or_else(|| {
                                    guard
                                        .icon_cache
                                        .get("__folder__@24")
                                        .and_then(|o| o.clone())
                                })
                        });
                        let icon_el: AnyElement = if let Some(img_arc) = shell_icon {
                            img(img_arc)
                                .w(px(16.0))
                                .h(px(16.0))
                                .object_fit(ObjectFit::Contain)
                                .flex_shrink_0()
                                .into_any_element()
                        } else {
                            Icon::new(IconName::Folder)
                                .size(px(14.0))
                                .flex_shrink_0()
                                .into_any_element()
                        };
                        h_flex()
                            .gap(px(6.0))
                            .items_center()
                            .child(
                                div()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon_el),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(if is_active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(label.clone()),
                            )
                    })
                    .checked(is_active)
                    .on_click(move |_, window, cx| {
                        let target = target.clone();
                        let _ = s.update(cx, |shell, cx| {
                            shell.navigate_pane(pane_id, target, window, cx);
                        });
                    }),
                );
            }
            menu
        });
        self.open_crumb_dropdown = Some((pane_id, dir));
        cx.notify();
    }

    /// Ensure the default program icon and `Open with` handler list for `items` are cached,
    /// fetching in the background on `sta::run_menu` when missing.
    pub(crate) fn warm_open_metadata(&mut self, items: &[PathBuf], cx: &mut Context<Self>) {
        let Some(first) = items.first() else {
            return;
        };
        if !first.is_dir()
            && let Some(key) = open_icon_cache_key(first)
            && !self.open_icon_cache.contains_key(&key)
        {
            self.open_icon_cache.insert(key.clone(), None);
            let path = first.clone();
            let this = cx.entity().downgrade();
            let (tx, rx) = std::sync::mpsc::sync_channel::<Option<Arc<RenderImage>>>(1);
            sta::run_menu(move |_| {
                let img = fe_win::default_open_icon(&path, 32).and_then(bgra_to_render_image);
                let _ = tx.send(img);
            });
            cx.spawn(async move |_, cx| {
                let img = cx
                    .background_spawn(async move { rx.recv().ok().flatten() })
                    .await;
                let _ = this.update(cx, |shell, _| {
                    shell.open_icon_cache.insert(key, img);
                });
            })
            .detach();
        }

        if let Some(ext) = openwith::ext_for_items(items)
            && !self.open_with_cache.contains_key(&ext)
        {
            self.open_with_cache.insert(ext.clone(), Vec::new());
            let ext_query = ext.clone();
            let this = cx.entity().downgrade();
            let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<CachedOpenWithApp>>(1);
            sta::run_menu(move |_| {
                let apps = openwith::handlers(&ext_query)
                    .into_iter()
                    .map(|app| CachedOpenWithApp {
                        name: app.name,
                        icon: app.icon.and_then(bgra_to_render_image),
                    })
                    .collect();
                let _ = tx.send(apps);
            });
            cx.spawn(async move |_, cx| {
                if let Some(apps) = cx.background_spawn(async move { rx.recv().ok() }).await {
                    let _ = this.update(cx, |shell, _| {
                        shell.open_with_cache.insert(ext, apps);
                    });
                }
            })
            .detach();
        }
    }

    pub(crate) fn open_sidebar_path_context_menu(
        &mut self,
        path: PathBuf,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        let dry_run = self.dry_run;
        let is_pinned = self.is_pinned_to_quick_access(&path);
        let can_eject = self.drives.iter().any(|d| {
            d.root() == path.as_path()
                && matches!(
                    d.kind(),
                    fe_core::DriveKind::Removable | fe_core::DriveKind::Optical
                )
        });
        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();

        self.show_context_menu(position, window, cx, move |mut menu, _, _| {
            let s_tab = shell.clone();
            let s_right = shell.clone();
            let s_below = shell.clone();
            let s_qa = shell.clone();
            let s_custom = shell.clone();
            let p_tab = path.clone();
            let p_win = path.clone();
            let p_right = path.clone();
            let p_below = path.clone();
            let p_qa = path.clone();
            let p_custom = path.clone();

            menu = menu
                .action_context(focus.clone())
                .min_w(px(200.0))
                .item(
                    PopupMenuItem::new("Open in new tab")
                        .icon(Icon::new(AssetIcon::Plus).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_tab.clone();
                            let _ = s_tab.update(cx, |s, cx| {
                                s.open_new_tab_in_background(pane_id, p, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open in new window")
                        .icon(Icon::new(AssetIcon::ExternalLink).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            open_explorer_window(Some(p_win.clone()), dry_run, cx);
                        }),
                )
                .item(
                    PopupMenuItem::new("Open to the Right")
                        .icon(Icon::new(AssetIcon::Columns2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_right.clone();
                            let _ = s_right.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Horizontal,
                                    false,
                                    p,
                                    cx,
                                );
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open Below")
                        .icon(Icon::new(AssetIcon::Rows2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_below.clone();
                            let _ = s_below.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Vertical,
                                    false,
                                    p,
                                    cx,
                                );
                            });
                        }),
                )
                .separator();

            if can_eject {
                let s_eject = shell.clone();
                let p_eject = path.clone();
                menu = menu.item(
                    PopupMenuItem::new("Eject")
                        .icon(Icon::new(AssetIcon::Eject).size(px(14.0)))
                        .on_click(move |_, window, cx| {
                            let p = p_eject.clone();
                            let _ = s_eject.update(cx, |s, cx| {
                                s.eject_drive(p, window, cx);
                            });
                        }),
                );
            }

            if is_pinned {
                menu = menu
                    .item(
                        PopupMenuItem::new("Remove from Quick Access")
                            .icon(Icon::new(AssetIcon::PinOff).size(px(14.0)))
                            .on_click(move |_, _, cx| {
                                let p = p_qa.clone();
                                let _ = s_qa.update(cx, |s, cx| {
                                    s.remove_from_quick_access(&p, cx);
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Customize…")
                            .icon(Icon::new(AssetIcon::Pencil).size(px(14.0)))
                            .on_click(move |_, window, cx| {
                                let p = p_custom.clone();
                                let _ = s_custom.update(cx, |s, cx| {
                                    s.open_quick_access_customize(p, position, window, cx);
                                });
                            }),
                    )
            } else {
                menu = menu.item(
                    PopupMenuItem::new("Pin to Quick Access")
                        .icon(Icon::new(AssetIcon::Pin).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_qa.clone();
                            let _ = s_qa.update(cx, |s, cx| {
                                s.pin_to_quick_access(vec![p], cx);
                            });
                        }),
                );
            }
            menu
        });
    }

    /// Context menu for the Recycle Bin item in the sidebar: `Empty Recycle Bin` at the top with
    /// a separator, followed by the standard open in tab/window/split actions.
    pub(crate) fn open_recycle_bin_sidebar_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        let dry_run = self.dry_run;
        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();
        let bin_path = VirtualLocation::RecycleBin.path();

        self.show_context_menu(position, window, cx, move |menu, _, _| {
            let s_empty = shell.clone();
            let s_tab = shell.clone();
            let s_right = shell.clone();
            let s_below = shell.clone();
            let p_tab = bin_path.clone();
            let p_win = bin_path.clone();
            let p_right = bin_path.clone();
            let p_below = bin_path.clone();

            menu.action_context(focus.clone())
                .min_w(px(210.0))
                .item(
                    PopupMenuItem::new("Empty Recycle Bin")
                        .icon(Icon::new(AssetIcon::Trash).size(px(14.0)))
                        .on_click(move |_, window, cx| {
                            let _ = s_empty.update(cx, |s, cx| {
                                s.empty_recycle_bin(window, cx);
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Open in new tab")
                        .icon(Icon::new(AssetIcon::Plus).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_tab.clone();
                            let _ = s_tab.update(cx, |s, cx| {
                                s.open_new_tab_in_background(pane_id, p, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open in new window")
                        .icon(Icon::new(AssetIcon::ExternalLink).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            open_explorer_window(Some(p_win.clone()), dry_run, cx);
                        }),
                )
                .item(
                    PopupMenuItem::new("Open to the Right")
                        .icon(Icon::new(AssetIcon::Columns2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_right.clone();
                            let _ = s_right.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Horizontal,
                                    false,
                                    p,
                                    cx,
                                );
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open Below")
                        .icon(Icon::new(AssetIcon::Rows2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_below.clone();
                            let _ = s_below.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Vertical,
                                    false,
                                    p,
                                    cx,
                                );
                            });
                        }),
                )
        });
    }

    /// Context menu for an individual tab on a pane's tab bar.
    pub(crate) fn open_tab_context_menu(
        &mut self,
        pane_id: PaneId,
        tab_index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane) = self.workspace.pane(pane_id) else {
            return;
        };
        let tab_count = pane.tabs().len();
        if tab_index >= tab_count {
            return;
        }
        let is_split = self.workspace.pane_count() > 1;
        let can_close = tab_count > 1 || is_split;
        let can_close_others = tab_count > 1;
        let can_close_right = tab_index + 1 < tab_count;
        let can_close_left = tab_index > 0;

        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();

        self.show_context_menu(position, window, cx, move |menu, _, _| {
            let s_close = shell.clone();
            let s_others = shell.clone();
            let s_right = shell.clone();
            let s_left = shell.clone();

            menu.action_context(focus.clone())
                .min_w(px(190.0))
                .item(
                    PopupMenuItem::new("Close tab")
                        .disabled(!can_close)
                        .on_click(move |_, window, cx| {
                            let _ = s_close.update(cx, |s, cx| {
                                s.close_tab_in(pane_id, tab_index, window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Close other tabs")
                        .disabled(!can_close_others)
                        .on_click(move |_, _, cx| {
                            let _ = s_others.update(cx, |s, cx| {
                                s.close_other_tabs_in(pane_id, tab_index, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Close tab to the right")
                        .disabled(!can_close_right)
                        .on_click(move |_, _, cx| {
                            let _ = s_right.update(cx, |s, cx| {
                                s.close_tabs_to_right_in(pane_id, tab_index, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Close tab to the left")
                        .disabled(!can_close_left)
                        .on_click(move |_, _, cx| {
                            let _ = s_left.update(cx, |s, cx| {
                                s.close_tabs_to_left_in(pane_id, tab_index, cx);
                            });
                        }),
                )
        });
    }

    /// Context menu for a folder/location segment in the path breadcrumb bar.
    pub(crate) fn open_breadcrumb_context_menu(
        &mut self,
        pane_id: PaneId,
        path: PathBuf,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let dry_run = self.dry_run;
        let is_in_archive = crate::archive_view::split(&path).is_some();
        let is_pinned = !is_in_archive && self.is_pinned_to_quick_access(&path);
        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();

        self.show_context_menu(position, window, cx, move |mut menu, _, _| {
            let s_tab = shell.clone();
            let s_right = shell.clone();
            let s_below = shell.clone();
            let s_qa = shell.clone();
            let s_term = shell.clone();
            let p_tab = path.clone();
            let p_win = path.clone();
            let p_right = path.clone();
            let p_below = path.clone();
            let p_copy = path.clone();
            let p_term = path.clone();
            let p_qa = path.clone();
            let p_props = path.clone();

            menu = menu
                .action_context(focus.clone())
                .min_w(px(200.0))
                .item(
                    PopupMenuItem::new("Open in new tab")
                        .icon(Icon::new(AssetIcon::Plus).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_tab.clone();
                            let _ = s_tab.update(cx, |s, cx| {
                                s.open_new_tab_in_background(pane_id, p, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open in new window")
                        .icon(Icon::new(AssetIcon::ExternalLink).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            open_explorer_window(Some(p_win.clone()), dry_run, cx);
                        }),
                )
                .item(
                    PopupMenuItem::new("Open to the Right")
                        .icon(Icon::new(AssetIcon::Columns2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_right.clone();
                            let _ = s_right.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Horizontal,
                                    false,
                                    p,
                                    cx,
                                );
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open Below")
                        .icon(Icon::new(AssetIcon::Rows2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_below.clone();
                            let _ = s_below.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Vertical,
                                    false,
                                    p,
                                    cx,
                                );
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Copy as path")
                        .icon(Icon::new(AssetIcon::Copy).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let quoted = format!("\"{}\"", p_copy.to_string_lossy());
                            cx.write_to_clipboard(ClipboardItem::new_string(quoted));
                        }),
                );

            if !is_in_archive {
                menu = menu.item(
                    PopupMenuItem::new("Open in Terminal")
                        .icon(Icon::new(AssetIcon::SquareTerminal).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_term.clone();
                            if let Err(err) = fe_win::open_in_terminal(&p) {
                                let _ = s_term.update(cx, |s, cx| {
                                    s.note_dry_run(format!("Open in Terminal failed: {err}"), cx);
                                });
                            }
                        }),
                );

                menu = if is_pinned {
                    menu.item(
                        PopupMenuItem::new("Remove from Quick Access")
                            .icon(Icon::new(AssetIcon::PinOff).size(px(14.0)))
                            .on_click(move |_, _, cx| {
                                let p = p_qa.clone();
                                let _ = s_qa.update(cx, |s, cx| {
                                    s.remove_from_quick_access(&p, cx);
                                });
                            }),
                    )
                } else {
                    menu.item(
                        PopupMenuItem::new("Pin to Quick Access")
                            .icon(Icon::new(AssetIcon::Pin).size(px(14.0)))
                            .on_click(move |_, _, cx| {
                                let p = p_qa.clone();
                                let _ = s_qa.update(cx, |s, cx| {
                                    s.pin_to_quick_access(vec![p], cx);
                                });
                            }),
                    )
                };

                menu = menu.separator().item(
                    PopupMenuItem::new("Properties")
                        .icon(Icon::new(AssetIcon::Wrench).size(px(14.0)))
                        .on_click(move |_, _, _| {
                            fe_win::properties(&p_props);
                        }),
                );
            }

            menu
        });
    }

    pub(crate) fn open_sidebar_home_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        let dry_run = self.dry_run;
        let path = self.effective_home_path();
        let home_mode = self.home_mode;
        let restore_session = crate::settings::app_settings(cx).restore_last_session;
        let custom_label = self.custom_home_dir.as_ref().map(|p| {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| p.to_string_lossy().to_string());
            format!("User Location ({name})")
        });
        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();

        self.show_context_menu(position, window, cx, move |menu, _, _| {
            let s_tab = shell.clone();
            let s_right = shell.clone();
            let s_below = shell.clone();
            let s_dash = shell.clone();
            let s_qa = shell.clone();
            let s_custom = shell.clone();
            let p_tab = path.clone();
            let p_win = path.clone();
            let p_right = path.clone();
            let p_below = path.clone();

            let custom_item = if let Some(lbl) = custom_label.clone() {
                PopupMenuItem::new(lbl)
                    .checked(home_mode == HomeMode::UserLocation)
                    .on_click(move |_, window, cx| {
                        let _ = s_custom.update(cx, |s, cx| {
                            s.set_home_mode(HomeMode::UserLocation, window, cx);
                        });
                    })
            } else {
                PopupMenuItem::new("User Location (Not Set)").disabled(true)
            };

            menu.action_context(focus.clone())
                .min_w(px(210.0))
                .item(
                    PopupMenuItem::new("Open in new tab")
                        .icon(Icon::new(AssetIcon::Plus).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_tab.clone();
                            let _ = s_tab.update(cx, |s, cx| {
                                s.open_new_tab_in_background(pane_id, p, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open in new window")
                        .icon(Icon::new(AssetIcon::ExternalLink).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            open_explorer_window(Some(p_win.clone()), dry_run, cx);
                        }),
                )
                .item(
                    PopupMenuItem::new("Open to the Right")
                        .icon(Icon::new(AssetIcon::Columns2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_right.clone();
                            let _ = s_right.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Horizontal,
                                    false,
                                    p,
                                    cx,
                                );
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Open Below")
                        .icon(Icon::new(AssetIcon::Rows2).size(px(14.0)))
                        .on_click(move |_, _, cx| {
                            let p = p_below.clone();
                            let _ = s_below.update(cx, |s, cx| {
                                s.split_pane_with_dir(
                                    pane_id,
                                    SplitDirection::Vertical,
                                    false,
                                    p,
                                    cx,
                                );
                            });
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Dashboard Home")
                        .checked(home_mode == HomeMode::Dashboard)
                        .on_click(move |_, window, cx| {
                            let _ = s_dash.update(cx, |s, cx| {
                                s.set_home_mode(HomeMode::Dashboard, window, cx);
                            });
                        }),
                )
                .item(
                    PopupMenuItem::new("Quick Access")
                        .checked(home_mode == HomeMode::QuickAccess)
                        .on_click(move |_, window, cx| {
                            let _ = s_qa.update(cx, |s, cx| {
                                s.set_home_mode(HomeMode::QuickAccess, window, cx);
                            });
                        }),
                )
                .item(custom_item)
                .separator()
                .item(
                    PopupMenuItem::new("Restore Last Session")
                        .checked(restore_session)
                        .on_click(move |_, _, cx| {
                            crate::settings::update_app_settings(cx, |s| {
                                s.restore_last_session = !s.restore_last_session;
                            });
                            if crate::settings::app_settings(cx).restore_last_session {
                                crate::settings::schedule_session_save(cx);
                            }
                        }),
                )
        });
    }

    pub(crate) fn open_sidebar_top_item_context_menu(
        &mut self,
        target: Option<PathBuf>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.workspace.active_pane_id();
        let dry_run = self.dry_run;
        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();

        self.show_context_menu(position, window, cx, move |menu, _, _| {
            let menu = menu.action_context(focus.clone()).min_w(px(200.0));
            let Some(path) = target.clone() else {
                return menu
                    .item(item_with_icon("Open in new tab", AssetIcon::Plus, None, true))
                    .item(item_with_icon(
                        "Open in new window",
                        AssetIcon::ExternalLink,
                        None,
                        true,
                    ))
                    .item(item_with_icon(
                        "Open to the Right",
                        AssetIcon::Columns2,
                        None,
                        true,
                    ))
                    .item(item_with_icon(
                        "Open Below",
                        AssetIcon::Rows2,
                        None,
                        true,
                    ));
            };

            let s_tab = shell.clone();
            let s_right = shell.clone();
            let s_below = shell.clone();
            let p_tab = path.clone();
            let p_win = path.clone();
            let p_right = path.clone();
            let p_below = path;

            menu.item(
                PopupMenuItem::new("Open in new tab")
                    .icon(Icon::new(AssetIcon::Plus).size(px(14.0)))
                    .on_click(move |_, _, cx| {
                        let p = p_tab.clone();
                        let _ = s_tab.update(cx, |s, cx| {
                            s.open_new_tab_in_background(pane_id, p, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Open in new window")
                    .icon(Icon::new(AssetIcon::ExternalLink).size(px(14.0)))
                    .on_click(move |_, _, cx| {
                        open_explorer_window(Some(p_win.clone()), dry_run, cx);
                    }),
            )
            .item(
                PopupMenuItem::new("Open to the Right")
                    .icon(Icon::new(AssetIcon::Columns2).size(px(14.0)))
                    .on_click(move |_, _, cx| {
                        let p = p_right.clone();
                        let _ = s_right.update(cx, |s, cx| {
                            s.split_pane_with_dir(
                                pane_id,
                                SplitDirection::Horizontal,
                                false,
                                p,
                                cx,
                            );
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Open Below")
                    .icon(Icon::new(AssetIcon::Rows2).size(px(14.0)))
                    .on_click(move |_, _, cx| {
                        let p = p_below.clone();
                        let _ = s_below.update(cx, |s, cx| {
                            s.split_pane_with_dir(
                                pane_id,
                                SplitDirection::Vertical,
                                false,
                                p,
                                cx,
                            );
                        });
                    }),
            )
        });
    }

    pub(crate) fn open_background_context_menu(
        &mut self,
        pane_id: PaneId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let can_paste = if self.dry_run {
            self.dry_run_clipboard
                .as_ref()
                .is_some_and(|(p, _)| !p.is_empty())
        } else {
            fe_win::clipboard::can_paste()
        };
        let undo_label = self.undo_stack.peek_undo().map(|op| op.label());
        let view_state = self.menu_view_state(cx);
        let pane_dir = self.pane_active_dir(pane_id);
        if VirtualLocation::from_path(&pane_dir) == Some(VirtualLocation::RecycleBin) {
            let focus = self.focus_handle.clone();
            let shell = cx.entity().downgrade();
            self.show_context_menu(position, window, cx, move |menu, _, _| {
                let s_restore = shell.clone();
                let s_empty = shell.clone();
                menu.action_context(focus.clone())
                    .min_w(px(200.0))
                    .item(
                        PopupMenuItem::new("Restore All")
                            .icon(Icon::new(AssetIcon::Undo2).size(px(14.0)))
                            .on_click(move |_, window, cx| {
                                let _ = s_restore.update(cx, |s, cx| {
                                    s.restore_all_recycle_bin(window, cx);
                                });
                            }),
                    )
                    .item(
                        PopupMenuItem::new("Empty Recycle Bin")
                            .icon(Icon::new(AssetIcon::Trash).size(px(14.0)))
                            .on_click(move |_, window, cx| {
                                let _ = s_empty.update(cx, |s, cx| {
                                    s.empty_recycle_bin(window, cx);
                                });
                            }),
                    )
            });
            return;
        }
        let dir_props = pane_dir.clone();
        let dir_term = pane_dir;
        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();

        self.show_context_menu(position, window, cx, move |mut menu, window, cx| {
            let menu_weak = cx.entity().downgrade();
            menu = menu.action_context(focus.clone()).min_w(px(236.0));

            if can_paste {
                let shell_paste = shell.clone();
                let menu_paste = menu_weak.clone();
                menu = menu
                    .item(
                        PopupMenuItem::element(move |_, cx| {
                            let shell_paste = shell_paste.clone();
                            let menu_paste = menu_paste.clone();
                            h_flex()
                                .ml(px(-16.0))
                                .w_full()
                                .gap(px(2.0))
                                .child(build_quick_action_button(
                                    "ctx-paste",
                                    AssetIcon::ClipboardPaste,
                                    "Paste",
                                    false,
                                    cx,
                                    move |window, cx| {
                                        let _ = menu_paste.update(cx, |_, cx| {
                                            cx.emit(DismissEvent);
                                        });
                                        let _ = shell_paste.update(cx, |s, cx| {
                                            s.paste_items(window, cx);
                                        });
                                    },
                                ))
                        })
                        .disabled(true),
                    )
                    .separator();
            }

            let f_view = focus.clone();
            let f_sort = focus.clone();
            let f_group = focus.clone();

            menu = menu
                .submenu_with_icon(
                    Some(Icon::new(AssetIcon::LayoutGrid).size(px(14.0))),
                    "View",
                    window,
                    cx,
                    move |sub, _, _| populate_view_menu(sub, f_view.clone(), view_state, false),
                )
                .submenu_with_icon(
                    Some(Icon::new(AssetIcon::ArrowUpDown).size(px(14.0))),
                    "Sort by",
                    window,
                    cx,
                    move |sub, window, cx| {
                        populate_sort_menu(sub, f_sort.clone(), view_state, window, cx)
                    },
                )
                .submenu_with_icon(
                    Some(Icon::new(AssetIcon::ListCollapse).size(px(14.0))),
                    "Group by",
                    window,
                    cx,
                    move |sub, _, _| {
                        populate_group_by_menu(
                            sub,
                            f_group.clone(),
                            view_state.group_by,
                            view_state.group_order,
                        )
                    },
                )
                .separator();

            if let Some(op_label) = undo_label {
                menu = menu.item(item_with_icon(
                    format!("Undo {op_label}"),
                    AssetIcon::Undo2,
                    Some(Box::new(UndoAction)),
                    false,
                ));
            }

            let f_new = focus.clone();
            menu = menu
                .submenu_with_icon(
                    Some(Icon::new(AssetIcon::CirclePlus).size(px(14.0))),
                    "New",
                    window,
                    cx,
                    move |sub, _, _| {
                        sub.action_context(f_new.clone())
                            .item(item_with_icon(
                                "Folder",
                                AssetIcon::FolderPlus,
                                Some(Box::new(NewFolder)),
                                false,
                            ))
                            .item(item_with_icon(
                                "Empty File",
                                AssetIcon::FilePlus,
                                Some(Box::new(NewEmptyFile)),
                                false,
                            ))
                    },
                )
                .item(
                    item_with_icon(
                        "Properties",
                        AssetIcon::Wrench,
                        Some(Box::new(ShowProperties)),
                        false,
                    )
                    .on_click(move |_, _, _| {
                        fe_win::properties(&dir_props);
                    }),
                )
                .separator()
                .item(
                    item_with_icon(
                        "Open in Terminal",
                        AssetIcon::SquareTerminal,
                        Some(Box::new(OpenInTerminal)),
                        false,
                    )
                    .on_click(move |_, _, _| {
                        let _ = fe_win::open_in_terminal(&dir_term);
                    }),
                );

            menu
        });
    }

    pub(crate) fn open_item_context_menu(
        &mut self,
        pane_id: PaneId,
        clicked_path: PathBuf,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.workspace.set_active_pane(pane_id);
        let already_selected = self
            .workspace
            .pane(pane_id)
            .is_some_and(|p| p.active_tab().selected_paths().contains(&clicked_path));
        if !already_selected {
            if let Some(pane) = self.workspace.pane_mut(pane_id) {
                pane.active_tab_mut()
                    .select_all(std::slice::from_ref(&clicked_path));
            }
            self.schedule_preview_upgrade(cx);
        }

        let items = self.selected_paths_in_active_pane();
        let kind = classify_selection(&items);
        if kind == MenuKind::Empty {
            self.open_background_context_menu(pane_id, position, window, cx);
            return;
        }

        self.warm_open_metadata(&items, cx);

        let single = items.len() == 1;
        let first = items[0].clone();
        let in_archive = items
            .iter()
            .any(|p| crate::archive_view::split_inside(p).is_some());
        let tab_virtual = self
            .workspace
            .pane(pane_id)
            .and_then(|p| VirtualLocation::from_path(p.active_tab().path()));
        let in_virtual = tab_virtual.is_some();
        let in_recycle_bin = tab_virtual == Some(VirtualLocation::RecycleBin);
        let in_recent = tab_virtual == Some(VirtualLocation::Recent);
        let in_frequent = tab_virtual == Some(VirtualLocation::Frequent);
        if in_recycle_bin {
            let keys: Vec<String> = items
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let focus = self.focus_handle.clone();
            let shell = cx.entity().downgrade();
            self.show_context_menu(position, window, cx, move |menu, _, cx| {
                let menu_weak = cx.entity().downgrade();
                let s_restore = shell.clone();
                let s_del = shell.clone();
                let k_restore = keys.clone();
                let k_del = keys.clone();
                let m_restore = menu_weak.clone();
                let m_del = menu_weak.clone();

                menu.action_context(focus.clone())
                    .min_w(px(220.0))
                    .item(
                        PopupMenuItem::element(move |_, cx| {
                            let sep = |cx: &App| {
                                div()
                                    .w(px(1.0))
                                    .h(px(18.0))
                                    .bg(cx.theme().border)
                                    .flex_shrink_0()
                            };
                            let k1 = k_restore.clone();
                            let k2 = k_del.clone();
                            let s1 = s_restore.clone();
                            let s2 = s_del.clone();
                            let m1 = m_restore.clone();
                            let m2 = m_del.clone();
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_around()
                                .gap(px(4.0))
                                .py(px(2.0))
                                .child(build_quick_action_button(
                                    "rb-ctx-restore",
                                    AssetIcon::Undo2,
                                    "Restore",
                                    false,
                                    cx,
                                    move |window, cx| {
                                        let _ = m1.update(cx, |_, cx| cx.emit(DismissEvent));
                                        let k = k1.clone();
                                        let _ = s1.update(cx, |s, cx| {
                                            s.restore_recycle_items(k, window, cx);
                                        });
                                    },
                                ))
                                .child(sep(cx))
                                .child(build_quick_action_button(
                                    "rb-ctx-delete",
                                    AssetIcon::Trash,
                                    "Delete",
                                    true,
                                    cx,
                                    move |window, cx| {
                                        let _ = m2.update(cx, |_, cx| cx.emit(DismissEvent));
                                        let k = k2.clone();
                                        let _ = s2.update(cx, |s, cx| {
                                            s.delete_recycle_items_permanently(k, window, cx);
                                        });
                                    },
                                ))
                        })
                        .disabled(true),
                    )
                    .separator()
                    .item(item_with_icon(
                        "Properties",
                        AssetIcon::Wrench,
                        Some(Box::new(ShowProperties)),
                        false,
                    ))
            });
            return;
        }
        let all_pinned_to_qa = kind == MenuKind::Folders
            && !in_archive
            && items.iter().all(|p| self.is_pinned_to_quick_access(p));
        let fav_files: Vec<PathBuf> = if !in_archive {
            items.iter().filter(|p| !p.is_dir()).cloned().collect()
        } else {
            Vec::new()
        };
        let all_favorited = !fav_files.is_empty() && fav_files.iter().all(|p| self.is_favorite(p));
        let is_lnk = single && fe_win::is_shortcut(&first);
        let open_icon = if kind == MenuKind::Folders {
            None
        } else {
            open_icon_cache_key(&first)
                .and_then(|k| self.open_icon_cache.get(&k).cloned().flatten())
        };
        let open_with_ext = openwith::ext_for_items(&items);
        let open_with_apps: Vec<CachedOpenWithApp> = open_with_ext
            .as_ref()
            .and_then(|ext| self.open_with_cache.get(ext).cloned())
            .unwrap_or_default();
        let focus = self.focus_handle.clone();
        let shell = cx.entity().downgrade();
        let dry_run = self.dry_run;
        let items_for_menu = items.clone();

        self.show_context_menu(position, window, cx, move |mut menu, window, cx| {
            let menu_weak = cx.entity().downgrade();
            menu = menu.action_context(focus.clone()).min_w(px(236.0));

            // Win11 quick-action strip: [Cut | Copy | Rename | Delete] (no Share).
            let s_cut = shell.clone();
            let s_copy = shell.clone();
            let s_ren = shell.clone();
            let s_del = shell.clone();
            let m_cut = menu_weak.clone();
            let m_copy = menu_weak.clone();
            let m_ren = menu_weak.clone();
            let m_del = menu_weak.clone();

            menu = menu
                .item(
                    PopupMenuItem::element(move |_, cx| {
                        let sep = |cx: &App| {
                            div()
                                .w(px(1.0))
                                .h(px(22.0))
                                .bg(cx.theme().border)
                                .flex_shrink_0()
                        };
                        let s_cut = s_cut.clone();
                        let s_copy = s_copy.clone();
                        let s_ren = s_ren.clone();
                        let s_del = s_del.clone();
                        let m_cut = m_cut.clone();
                        let m_copy = m_copy.clone();
                        let m_ren = m_ren.clone();
                        let m_del = m_del.clone();
                        h_flex()
                            .ml(px(-16.0))
                            .w_full()
                            .items_center()
                            .gap(px(2.0))
                            .child(build_quick_action_button(
                                "ctx-cut",
                                AssetIcon::Scissors,
                                "Cut",
                                false,
                                cx,
                                move |window, cx| {
                                    let _ = m_cut.update(cx, |_, cx| cx.emit(DismissEvent));
                                    let _ = s_cut.update(cx, |s, cx| s.cut_selection(window, cx));
                                },
                            ))
                            .child(sep(cx))
                            .child(build_quick_action_button(
                                "ctx-copy",
                                AssetIcon::Copy,
                                "Copy",
                                false,
                                cx,
                                move |window, cx| {
                                    let _ = m_copy.update(cx, |_, cx| cx.emit(DismissEvent));
                                    let _ = s_copy.update(cx, |s, cx| s.copy_selection(window, cx));
                                },
                            ))
                            .child(sep(cx))
                            .child(build_quick_action_button(
                                "ctx-rename",
                                AssetIcon::TextCursorInput,
                                "Rename",
                                false,
                                cx,
                                move |window, cx| {
                                    let _ = m_ren.update(cx, |_, cx| cx.emit(DismissEvent));
                                    let s_ren = s_ren.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = s_ren.update(cx, |s, cx| s.start_rename(window, cx));
                                    });
                                },
                            ))
                            .child(sep(cx))
                            .child(build_quick_action_button(
                                "ctx-delete",
                                AssetIcon::Trash,
                                "Delete",
                                true,
                                cx,
                                move |window, cx| {
                                    let _ = m_del.update(cx, |_, cx| cx.emit(DismissEvent));
                                    let _ = s_del.update(cx, |s, cx| {
                                        s.request_delete(false, window, cx);
                                    });
                                },
                            ))
                    })
                    .disabled(true),
                )
                .separator();

            match kind {
                MenuKind::Folders => {
                    if single {
                        let s_tab = shell.clone();
                        let s_left = shell.clone();
                        let s_bottom = shell.clone();
                        let dir_tab = first.clone();
                        let dir_win = first.clone();
                        let dir_left = first.clone();
                        let dir_bottom = first.clone();

                        menu = menu
                            .item(item_with_icon(
                                "Open",
                                AssetIcon::FolderOpen,
                                Some(Box::new(OpenSelected)),
                                false,
                            ))
                            .item(
                                PopupMenuItem::new("Open in new tab")
                                    .icon(Icon::new(AssetIcon::Plus).size(px(14.0)))
                                    .on_click(move |_, window, cx| {
                                        let dir = dir_tab.clone();
                                        let _ = s_tab.update(cx, |s, cx| {
                                            s.open_new_tab_in_background(pane_id, dir, cx);
                                            let _ = window;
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
                                PopupMenuItem::new("Open to the Right")
                                    .icon(Icon::new(AssetIcon::Columns2).size(px(14.0)))
                                    .on_click(move |_, _, cx| {
                                        let dir = dir_left.clone();
                                        let _ = s_left.update(cx, |s, cx| {
                                            s.split_pane_with_dir(
                                                pane_id,
                                                SplitDirection::Horizontal,
                                                false,
                                                dir,
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Open Below")
                                    .icon(Icon::new(AssetIcon::Rows2).size(px(14.0)))
                                    .on_click(move |_, _, cx| {
                                        let dir = dir_bottom.clone();
                                        let _ = s_bottom.update(cx, |s, cx| {
                                            s.split_pane_with_dir(
                                                pane_id,
                                                SplitDirection::Vertical,
                                                false,
                                                dir,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        menu = menu.separator();
                    }

                    if !in_archive {
                        let s_qa = shell.clone();
                        let qa_paths = items_for_menu.clone();
                        if in_frequent {
                            let s_freq = shell.clone();
                            let freq_paths = items_for_menu.clone();
                            menu = menu.item(
                                PopupMenuItem::new("Remove from Frequent")
                                    .icon(Icon::new(AssetIcon::X).size(px(14.0)))
                                    .on_click(move |_, _, cx| {
                                        let paths = freq_paths.clone();
                                        let _ = s_freq.update(cx, |s, cx| {
                                            s.remove_from_frequent(paths, cx);
                                        });
                                    }),
                            );
                        }
                        if all_pinned_to_qa {
                            menu = menu.item(
                                PopupMenuItem::new("Remove from Quick Access")
                                    .icon(Icon::new(AssetIcon::PinOff).size(px(14.0)))
                                    .on_click(move |_, _, cx| {
                                        let paths = qa_paths.clone();
                                        let _ = s_qa.update(cx, |s, cx| {
                                            for p in &paths {
                                                s.remove_from_quick_access(p, cx);
                                            }
                                        });
                                    }),
                            );
                        } else {
                            menu = menu.item(
                                PopupMenuItem::new("Pin to Quick Access")
                                    .icon(Icon::new(AssetIcon::Pin).size(px(14.0)))
                                    .on_click(move |_, _, cx| {
                                        let paths = qa_paths.clone();
                                        let _ = s_qa.update(cx, |s, cx| {
                                            s.pin_to_quick_access(paths, cx);
                                        });
                                    }),
                            );
                        }
                        menu = menu.item(item_with_icon("Pin to Start", AssetIcon::Pin, None, true));
                    }
                    menu = menu.separator();

                    if !single {
                        menu = menu.item(item_with_icon(
                            "New Folder from Selection",
                            AssetIcon::FolderPlus,
                            Some(Box::new(NewFolderFromSelection)),
                            false,
                        ));
                    }

                    if !in_archive {
                        menu = compress_submenu(menu, shell.clone(), &items_for_menu, window, cx)
                            .item(item_with_icon(
                                "Create shortcut",
                                AssetIcon::Link2,
                                Some(Box::new(CreateShortcut)),
                                false,
                            ));
                    }
                    menu = menu.item(item_with_icon(
                        "Copy as path",
                        AssetIcon::Copy,
                        Some(Box::new(CopyAsPath)),
                        false,
                    ));

                    if in_virtual
                        && single
                        && let Some(item) =
                            open_file_location_item(shell.clone(), pane_id, first.clone())
                    {
                        menu = menu.item(item);
                    }

                    if is_lnk {
                        let s_loc = shell.clone();
                        let target_lnk = first.clone();
                        menu = menu.item(
                            PopupMenuItem::new("Open folder location")
                                .icon(Icon::new(AssetIcon::FolderSymlink).size(px(14.0)))
                                .on_click(move |_, window, cx| {
                                    reveal_shortcut_target(
                                        s_loc.clone(),
                                        pane_id,
                                        target_lnk.clone(),
                                        window,
                                        cx,
                                    );
                                }),
                        );
                    }

                    menu = menu
                        .item(item_with_icon(
                            "Properties",
                            AssetIcon::Wrench,
                            Some(Box::new(ShowProperties)),
                            false,
                        ))
                        .separator()
                        .item(item_with_icon(
                            "Open in Terminal",
                            AssetIcon::SquareTerminal,
                            Some(Box::new(OpenInTerminal)),
                            false,
                        ));
                }

                MenuKind::Files | MenuKind::Archives => {
                    let s_open = shell.clone();
                    let open_paths = items_for_menu.clone();
                    menu = menu.item(open_with_image_item(
                        "Open",
                        open_icon,
                        AssetIcon::File,
                        Some(Box::new(OpenSelected)),
                        move |_, window, cx| {
                            let _ = window;
                            let _ = s_open.update(cx, |s, cx| s.open_selected(window, cx));
                            let _ = &open_paths;
                        },
                    ));

                    let ow_items = items_for_menu.clone();
                    let ow_ext = open_with_ext.clone();
                    let ow_apps = open_with_apps.clone();
                    menu = menu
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
                                                    let _ =
                                                        openwith::invoke(&ext_i, &app_name, &items_i);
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
                        )
                        .separator();

                    if kind == MenuKind::Archives {
                        menu = extract_submenu(menu, shell.clone(), &items_for_menu, window, cx)
                            .separator();
                    }

                    if !in_archive && !fav_files.is_empty() {
                        if in_recent {
                            let s_rec = shell.clone();
                            let rec_paths = items_for_menu.clone();
                            menu = menu.item(
                                PopupMenuItem::new("Remove from Recent")
                                    .icon(Icon::new(AssetIcon::X).size(px(14.0)))
                                    .on_click(move |_, _, cx| {
                                        let paths = rec_paths.clone();
                                        let _ = s_rec.update(cx, |s, cx| {
                                            s.remove_from_recent(paths, cx);
                                        });
                                    }),
                            );
                        }
                        menu = menu
                            .item(favorites_menu_item(
                                all_favorited,
                                shell.clone(),
                                fav_files.clone(),
                            ))
                            .separator();
                    }

                    if !single {
                        menu = menu.item(item_with_icon(
                            "New Folder from Selection",
                            AssetIcon::FolderPlus,
                            Some(Box::new(NewFolderFromSelection)),
                            false,
                        ));
                    }

                    if !in_archive {
                        menu = compress_submenu(menu, shell.clone(), &items_for_menu, window, cx)
                            .item(item_with_icon(
                                "Create shortcut",
                                AssetIcon::Link2,
                                Some(Box::new(CreateShortcut)),
                                false,
                            ));
                    }
                    menu = menu.item(item_with_icon(
                        "Copy as path",
                        AssetIcon::Copy,
                        Some(Box::new(CopyAsPath)),
                        false,
                    ));

                    if in_virtual
                        && single
                        && let Some(item) =
                            open_file_location_item(shell.clone(), pane_id, first.clone())
                    {
                        menu = menu.item(item);
                    }

                    if is_lnk {
                        let s_loc = shell.clone();
                        let target_lnk = first.clone();
                        menu = menu.item(
                            PopupMenuItem::new("Open file location")
                                .icon(Icon::new(AssetIcon::FileSymlink).size(px(14.0)))
                                .on_click(move |_, window, cx| {
                                    reveal_shortcut_target(
                                        s_loc.clone(),
                                        pane_id,
                                        target_lnk.clone(),
                                        window,
                                        cx,
                                    );
                                }),
                        );
                    }

                    menu = menu.item(item_with_icon(
                        "Properties",
                        AssetIcon::Wrench,
                        Some(Box::new(ShowProperties)),
                        false,
                    ));
                }

                MenuKind::Exe => {
                    if !in_archive {
                        let s_open = shell.clone();
                        menu = menu.item(open_with_image_item(
                            "Open",
                            open_icon,
                            AssetIcon::AppWindow,
                            Some(Box::new(OpenSelected)),
                            move |_, window, cx| {
                                let _ = s_open.update(cx, |s, cx| s.open_selected(window, cx));
                            },
                        ));

                        if single {
                            let exe_path = first.clone();
                            menu = menu.item(
                                PopupMenuItem::new("Run as administrator")
                                    .icon(Icon::new(AssetIcon::Shield).size(px(14.0)))
                                    .on_click(move |_, _, _| {
                                        fe_win::run_as_admin(&exe_path);
                                    }),
                            );
                        }

                        menu = menu
                            .separator()
                            .item(item_with_icon("Pin to Start", AssetIcon::Pin, None, true));
                        if in_recent {
                            let s_rec = shell.clone();
                            let rec_paths = items_for_menu.clone();
                            menu = menu.item(
                                PopupMenuItem::new("Remove from Recent")
                                    .icon(Icon::new(AssetIcon::X).size(px(14.0)))
                                    .on_click(move |_, _, cx| {
                                        let paths = rec_paths.clone();
                                        let _ = s_rec.update(cx, |s, cx| {
                                            s.remove_from_recent(paths, cx);
                                        });
                                    }),
                            );
                        }
                        menu = menu
                            .item(favorites_menu_item(
                                all_favorited,
                                shell.clone(),
                                fav_files.clone(),
                            ))
                            .separator();
                    }

                    if !single {
                        menu = menu.item(item_with_icon(
                            "New Folder from Selection",
                            AssetIcon::FolderPlus,
                            Some(Box::new(NewFolderFromSelection)),
                            false,
                        ));
                    }

                    if !in_archive {
                        menu = compress_submenu(menu, shell.clone(), &items_for_menu, window, cx)
                            .item(item_with_icon(
                                "Create shortcut",
                                AssetIcon::Link2,
                                Some(Box::new(CreateShortcut)),
                                false,
                            ));
                    }
                    if in_virtual
                        && single
                        && let Some(item) =
                            open_file_location_item(shell.clone(), pane_id, first.clone())
                    {
                        menu = menu.item(item);
                    }

                    menu = menu
                        .item(item_with_icon(
                            "Copy as path",
                            AssetIcon::Copy,
                            Some(Box::new(CopyAsPath)),
                            false,
                        ))
                        .item(item_with_icon(
                            "Properties",
                            AssetIcon::Wrench,
                            Some(Box::new(ShowProperties)),
                            false,
                        ));
                }

                MenuKind::Mixed => {
                    if !in_archive && !fav_files.is_empty() {
                        menu = menu
                            .item(favorites_menu_item(
                                all_favorited,
                                shell.clone(),
                                fav_files.clone(),
                            ))
                            .separator();
                    }
                    menu = menu.item(item_with_icon(
                        "New Folder from Selection",
                        AssetIcon::FolderPlus,
                        Some(Box::new(NewFolderFromSelection)),
                        false,
                    ));
                    if !in_archive {
                        menu = compress_submenu(menu, shell.clone(), &items_for_menu, window, cx);
                    }
                    if in_virtual
                        && single
                        && let Some(item) =
                            open_file_location_item(shell.clone(), pane_id, first.clone())
                    {
                        menu = menu.item(item);
                    }

                    menu = menu
                        .item(item_with_icon(
                            "Copy as path",
                            AssetIcon::Copy,
                            Some(Box::new(CopyAsPath)),
                            false,
                        ))
                        .item(item_with_icon(
                            "Properties",
                            AssetIcon::Wrench,
                            Some(Box::new(ShowProperties)),
                            false,
                        ));
                }

                MenuKind::Empty => {}
            }

            menu
        });
    }

    fn show_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) {
        self.context_menu = None;
        self.open_crumb_dropdown = None;
        let menu = PopupMenu::build(window, cx, build);
        let menu_focus = menu.read(cx).focus_handle(cx);
        let sub = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
            this.dismiss_context_menu(window, cx);
        });
        window.focus(&menu_focus, cx);
        self.context_menu = Some((menu, position, sub));
        cx.notify();
    }
}

fn reveal_shortcut_target(
    shell: WeakEntity<ExplorerShell>,
    pane_id: PaneId,
    lnk_path: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            let resolved = cx
                .background_executor()
                .spawn(async move { fe_win::shortcut::resolve(&lnk_path).ok() })
                .await;
            if let Some(info) = resolved
                && !info.target.as_os_str().is_empty()
                && let Some(parent) = info.target.parent()
            {
                let parent = parent.to_path_buf();
                let target = info.target;
                let _ = cx.update(|window, cx| {
                    let _ = shell.update(cx, |s, cx| {
                        s.navigate_pane(pane_id, parent, window, cx);
                        if let Some(pane) = s.workspace.pane_mut(pane_id) {
                            pane.active_tab_mut()
                                .select_all(std::slice::from_ref(&target));
                        }
                        cx.notify();
                    });
                });
            }
        })
        .detach();
}
