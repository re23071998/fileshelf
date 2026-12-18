#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod shell;
mod views;

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::*;

use crate::actions::register_keybindings;
use crate::shell::ExplorerShell;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            register_keybindings(cx);

            cx.on_action(|_: &actions::Quit, cx| {
                cx.quit();
            });

            let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(860.0), px(540.0))),
                ..TitleBar::window_options()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                window.set_window_title("file-explorer-re");
                cx.new(|cx| ExplorerShell::new(window, cx))
            })
            .detach_and_log_err(cx);

            cx.activate(true);
        });
}
