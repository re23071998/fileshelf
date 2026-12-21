#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

mod actions;
mod address_bar;
mod archive_ops;
mod archive_view;
mod batch_rename_window;
mod context_menu;
mod dialogs;
mod dnd;
mod file_ops;
mod home;
mod photos;
mod progress_window;
mod rename;
mod right_panel;
mod search_popup;
mod shell;
mod title_menus;
mod views;
mod windows;

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::*;

use crate::actions::register_keybindings;
use crate::shell::ExplorerShell;

pub(crate) fn open_explorer_window(initial_dir: Option<PathBuf>, dry_run: bool, cx: &mut App) {
    // 40px activity bar + 166px left panel + 1024px (7x136px tiles + 6x8px gaps + 24px padding) + 12px margin
    let bounds = Bounds::centered(None, size(px(1242.0), px(760.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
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
        let entity = cx.new(|cx| ExplorerShell::new_at(initial_dir, dry_run, window, cx));
        windows::register_window(win_handle, entity.downgrade(), cx);
        entity
    })
    .detach_and_log_err(cx);
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    fe_core::set_char_collator(fe_win::collate::compare_chars);
    let dry_run = std::env::args().any(|a| a == "--dry-run")
        || std::env::var("FE_DRY_RUN").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            windows::init_registry(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            {
                let theme = Theme::global_mut(cx);
                theme.colors.popover = theme.colors.title_bar.blend(theme.input_background());
                theme.colors.border = hsla(0.0, 0.0, 0.23, 1.0);
            }
            register_keybindings(cx);

            cx.on_action(|_: &actions::Quit, cx| {
                cx.quit();
            });

            open_explorer_window(None, dry_run, cx);
            cx.activate(true);
        });
}
