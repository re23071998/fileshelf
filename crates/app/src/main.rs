#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

mod actions;
mod address_bar;
mod archive_ops;
mod archive_view;
mod batch_rename_window;
mod context_menu;
mod customize_view;
mod dialogs;
mod dnd;
mod file_ops;
mod home;
mod photos;
mod progress_window;
mod rename;
mod right_panel;
mod search_popup;
mod settings;
mod shell;
mod title_menus;
mod views;
mod windows;

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::*;

use crate::actions::register_keybindings;
use crate::shell::ExplorerShell;

pub(crate) fn open_explorer_window(initial_dir: Option<PathBuf>, dry_run: bool, cx: &mut App) {
    open_explorer_window_with_options(initial_dir, None, dry_run, cx);
}

pub(crate) fn open_explorer_window_from_saved(
    saved: fe_core::SavedWindow,
    dry_run: bool,
    cx: &mut App,
) {
    open_explorer_window_with_options(None, Some(saved), dry_run, cx);
}

fn open_explorer_window_with_options(
    initial_dir: Option<PathBuf>,
    saved: Option<fe_core::SavedWindow>,
    dry_run: bool,
    cx: &mut App,
) {
    // 40px activity bar + 166px left panel + 1024px (7x136px tiles + 6x8px gaps + 24px padding) + 12px margin
    let window_bounds = saved
        .as_ref()
        .and_then(|s| s.bounds)
        .filter(|b| b.is_valid())
        .map(settings::saved_to_window_bounds)
        .unwrap_or_else(|| {
            let bounds = Bounds::centered(None, size(px(1242.0), px(760.0)), cx);
            WindowBounds::Windowed(bounds)
        });
    let options = WindowOptions {
        window_bounds: Some(window_bounds),
        window_min_size: Some(size(px(860.0), px(540.0))),
        ..TitleBar::window_options()
    };

    gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(if dry_run {
            "file-explorer-re [DRY RUN]"
        } else {
            "file-explorer-re"
        });
        let win_handle = window.window_handle();
        let entity = cx.new(|cx| match saved {
            Some(saved_window) => ExplorerShell::new_restored(saved_window, dry_run, window, cx),
            None => ExplorerShell::new_at(initial_dir, dry_run, window, cx),
        });
        windows::register_window(win_handle, entity.downgrade(), cx);
        settings::schedule_session_save(cx);
        entity
    })
    .detach_and_log_err(cx);
}

struct FeAssets;

impl gpui_kit::AssetSource for FeAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if path == "icons/fe-spinner.svg" {
            return Ok(Some(std::borrow::Cow::Borrowed(include_bytes!(
                "../assets/spinner.svg"
            ))));
        }
        gpui_kit::assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<gpui_kit::SharedString>> {
        let mut items = gpui_kit::assets::AllAssets.list(path)?;
        if path.is_empty() || path == "icons" {
            items.push("icons/fe-spinner.svg".into());
        }
        Ok(items)
    }
}

fn main() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == fe_win::neighbours::ARG)
    {
        std::process::exit(fe_win::neighbours::helper_main());
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    fe_core::set_char_collator(fe_win::collate::compare_chars);
    let dry_run = std::env::args().any(|a| a == "--dry-run")
        || std::env::var("FE_DRY_RUN").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    gpui_kit::application()
        .with_assets(FeAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            windows::init_registry(cx);
            settings::init_settings(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            {
                let theme = Theme::global_mut(cx);
                theme.colors.popover = theme.colors.title_bar.blend(theme.input_background());
                theme.colors.border = hsla(0.0, 0.0, 0.23, 1.0);
            }
            register_keybindings(cx);

            cx.on_action(|_: &actions::Quit, cx| {
                settings::save_session_now(cx);
                cx.quit();
            });

            let app_settings = settings::app_settings(cx);
            let session = settings::load_saved_session();
            if app_settings.restore_last_session && !session.windows.is_empty() {
                for saved in session.windows {
                    open_explorer_window_from_saved(saved, dry_run, cx);
                }
            } else {
                // Even when not restoring tabs/splits, reuse the last window's bounds if valid.
                let last_bounds = session
                    .windows
                    .first()
                    .and_then(|w| w.bounds)
                    .filter(|b| b.is_valid());
                if let Some(bounds) = last_bounds {
                    let home_path = match app_settings.home_mode {
                        fe_core::HomeMode::Dashboard => fe_core::VirtualLocation::Home.path(),
                        fe_core::HomeMode::QuickAccess => {
                            fe_core::VirtualLocation::QuickAccess.path()
                        }
                        fe_core::HomeMode::UserLocation => app_settings
                            .custom_home_dir
                            .clone()
                            .unwrap_or_else(|| fe_core::VirtualLocation::QuickAccess.path()),
                    };
                    let saved = fe_core::SavedWindow {
                        bounds: Some(bounds),
                        root: fe_core::SavedSplitNode::Leaf(fe_core::SavedPane {
                            tabs: vec![home_path],
                            active_tab_index: 0,
                        }),
                        active_pane_index: 0,
                    };
                    open_explorer_window_from_saved(saved, dry_run, cx);
                } else {
                    open_explorer_window(None, dry_run, cx);
                }
            }
            cx.activate(true);
        });
}
