#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};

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
mod folder_spec_input;
mod home;
mod photos;
mod picker;
mod progress_window;
mod quick_access_customize;
mod rename;
mod right_panel;
mod search_popup;
mod settings;
mod shell;
mod title_menus;
mod views;
mod windows;

use crossbeam_channel as channel;
use gpui_kit::component::{ActiveTheme, Theme, ThemeMode, TitleBar};
use gpui_kit::*;

use crate::actions::register_keybindings;
use crate::shell::ExplorerShell;

const SELECT_PREFIX: &str = "\u{1}select:";
const MOUNT_PREFIX: &str = "\u{1}mount:";

#[derive(Debug)]
enum LaunchCommand {
    Normal,
    OpenPath(PathBuf),
    MountDiscImage(PathBuf),
    Select(PathBuf),
    SelectInWindow(isize, PathBuf),
    Pick(String),
    CaughtDialog(
        fe_win::dialog_catch::CaughtDialog,
        std::sync::mpsc::SyncSender<fe_win::dialog_catch::DialogReply>,
    ),
}

impl LaunchCommand {
    fn to_ipc_message(&self) -> String {
        match self {
            Self::Normal => String::new(),
            Self::OpenPath(p) => p.to_string_lossy().into_owned(),
            Self::MountDiscImage(p) => format!("{MOUNT_PREFIX}{}", p.to_string_lossy()),
            Self::Select(p) | Self::SelectInWindow(_, p) => {
                format!("{SELECT_PREFIX}{}", p.to_string_lossy())
            }
            Self::Pick(pipe) => format!("{}{pipe}", picker::PICK_PREFIX),
            Self::CaughtDialog(_, _) => String::new(),
        }
    }

    fn from_ipc_message(msg: &str) -> Self {
        if let Some(pipe) = msg.strip_prefix(picker::PICK_PREFIX) {
            return Self::Pick(pipe.to_string());
        }
        if let Some(path) = msg.strip_prefix(MOUNT_PREFIX) {
            return Self::MountDiscImage(PathBuf::from(path));
        }
        if let Some(path) = msg.strip_prefix(SELECT_PREFIX) {
            return Self::Select(PathBuf::from(path));
        }
        let trimmed = msg.trim();
        if trimmed.is_empty() {
            Self::Normal
        } else {
            Self::OpenPath(PathBuf::from(trimmed))
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ShellArg {
    DefaultHome,
    Path(PathBuf),
}

fn map_shell_arg(raw: &str) -> Option<ShellArg> {
    let a = raw.trim().trim_matches('"').trim();
    let lower = a.to_ascii_lowercase();
    let norm = lower.strip_prefix("shell:").unwrap_or(&lower);
    match norm {
        "recyclebinfolder" | "::{645ff040-5081-101b-9f08-00aa002f954e}" => {
            Some(ShellArg::Path(fe_core::VirtualLocation::RecycleBin.path()))
        }
        // Default Explorer launch targets (Win11 Home, Quick Access, This PC) -> open the user's
        // configured home location rather than the legacy Dashboard Home.
        "mycomputerfolder"
        | "home"
        | "::{20d04fe0-3aea-1069-a2d8-08002b30309d}"
        | "::{f874310e-b6b7-47dc-bc84-b9e6b38f5903}"
        | "::{679f85cb-0220-4080-b29b-5540cc05aab6}" => Some(ShellArg::DefaultHome),
        "quickaccess" => Some(ShellArg::Path(fe_core::VirtualLocation::QuickAccess.path())),
        "favorites" => Some(ShellArg::Path(fe_core::VirtualLocation::Favorites.path())),
        "recent" => Some(ShellArg::Path(fe_core::VirtualLocation::Recent.path())),
        "frequent" => Some(ShellArg::Path(fe_core::VirtualLocation::Frequent.path())),
        _ => None,
    }
}

fn parse_cli_args(args: &[String]) -> LaunchCommand {
    let mut i = 1;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--dry-run" {
            i += 1;
            continue;
        }
        if arg == "--pick" {
            if let Some(pipe) = args.get(i + 1) {
                return LaunchCommand::Pick(pipe.clone());
            }
            i += 2;
            continue;
        }
        if arg == "--select" {
            if let Some(path) = args.get(i + 1) {
                return LaunchCommand::Select(PathBuf::from(path.trim_matches('"')));
            }
            i += 2;
            continue;
        }
        if let Some(rest) = arg
            .strip_prefix("/select,")
            .or_else(|| arg.strip_prefix("/SELECT,"))
        {
            let target = rest.trim().trim_matches('"');
            if !target.is_empty() {
                return LaunchCommand::Select(PathBuf::from(target));
            }
            i += 1;
            continue;
        }
        if !arg.starts_with("--") {
            if let Some(mapped) = map_shell_arg(arg) {
                return match mapped {
                    ShellArg::DefaultHome => LaunchCommand::Normal,
                    ShellArg::Path(p) => LaunchCommand::OpenPath(p),
                };
            }
            let p = if let Some(from_url) = address_bar::parse_file_url(arg) {
                from_url
            } else {
                let cleaned = arg.trim().trim_matches('"');
                if cleaned.is_empty() {
                    i += 1;
                    continue;
                }
                PathBuf::from(cleaned)
            };
            if archive_view::is_browsable(&p) && !archive_view::runs_as_program(&p) {
                return LaunchCommand::OpenPath(p);
            }
            if fe_win::is_disc_image(&p) && p.is_file() {
                return LaunchCommand::MountDiscImage(p);
            }
            if p.is_file() {
                return LaunchCommand::Select(p);
            }
            return LaunchCommand::OpenPath(p);
        }
        i += 1;
    }
    LaunchCommand::Normal
}

pub(crate) fn open_explorer_window(initial_dir: Option<PathBuf>, dry_run: bool, cx: &mut App) {
    open_explorer_window_with_options(initial_dir, None, None, None, dry_run, cx);
}

pub(crate) fn open_explorer_window_selecting(
    dir: PathBuf,
    select_path: PathBuf,
    dry_run: bool,
    cx: &mut App,
) {
    open_explorer_window_with_options(Some(dir), Some(select_path), None, None, dry_run, cx);
}

pub(crate) fn open_explorer_window_mounting(
    image_path: PathBuf,
    dry_run: bool,
    cx: &mut App,
) {
    let parent = image_path.parent().map(Path::to_path_buf);
    open_explorer_window_with_options(parent, None, None, Some(image_path), dry_run, cx);
}

pub(crate) fn open_explorer_window_from_saved(
    saved: fe_core::SavedWindow,
    dry_run: bool,
    cx: &mut App,
) {
    open_explorer_window_with_options(None, None, Some(saved), None, dry_run, cx);
}

fn open_explorer_window_with_options(
    initial_dir: Option<PathBuf>,
    select_path: Option<PathBuf>,
    saved: Option<fe_core::SavedWindow>,
    mount_image: Option<PathBuf>,
    dry_run: bool,
    cx: &mut App,
) {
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
        titlebar: Some(TitleBar::title_bar_options()),
        window_min_size: Some(size(px(860.0), px(540.0))),
        kind: WindowKind::Normal,
        ..Default::default()
    };

    gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(if dry_run {
            "Fileshelf [DRY RUN]"
        } else {
            "Fileshelf"
        });
        let win_handle = window.window_handle();
        let entity = cx.new(|cx| match saved {
            Some(saved_window) => ExplorerShell::new_restored(saved_window, dry_run, window, cx),
            None => {
                let mut shell = ExplorerShell::new_at(initial_dir, dry_run, window, cx);
                if let Some(sel) = select_path {
                    let pane_id = shell.workspace.active_pane_id();
                    if let Some(pane) = shell.workspace.pane_mut(pane_id) {
                        pane.active_tab_mut().select_all(&[sel]);
                    }
                }
                shell
            }
        });
        if let Some(img) = mount_image {
            entity.update(cx, |shell, cx| {
                let pane_id = shell.workspace.active_pane_id();
                shell.mount_and_open_disc_image(pane_id, img, window, cx);
            });
        }
        windows::register_window(win_handle, entity.downgrade(), cx);
        settings::schedule_session_save(cx);
        window.activate_window();
        let hwnd = crate::picker::hwnd_of(window);
        if hwnd != 0 {
            fe_win::window::apply_app_icon(hwnd);
            let active_dir = entity
                .read(cx)
                .workspace
                .active_pane()
                .active_tab()
                .path()
                .to_path_buf();
            let reg_dir = if fe_core::VirtualLocation::from_path(&active_dir).is_none()
                && crate::archive_view::split(&active_dir).is_none()
                && active_dir.is_dir()
            {
                active_dir
            } else {
                fe_win::default_start_dir()
            };
            fe_win::shell_windows::register_window(hwnd, reg_dir);
            std::thread::spawn(move || fe_win::window::bring_to_front(hwnd));
        }
        entity
    })
    .detach_and_log_err(cx);
}

/// Runs startup safety healing for HKCU registrations so a moved/deleted build never breaks
/// Windows folder opens or Open/Save dialogs.
fn heal_win11_registrations() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe_str = exe.to_string_lossy().into_owned();
    let _ = fe_win::default_fm::heal(&exe_str, fe_win::default_fm::CLASSES);
    let _ = fe_win::default_fm::add_archives(&exe_str, fe_win::default_fm::CLASSES);

    if let Some(dll) = exe.parent().map(|d| d.join(fe_win::dialog_reg::DLL_NAME)) {
        if dll.exists() {
            let dll_str = dll.to_string_lossy().into_owned();
            let _ = fe_win::dialog_reg::heal(&dll_str, fe_win::dialog_reg::CLASSES);
        }
    }
    let _ = fe_win::dialog_reg::drop_dangling(fe_win::dialog_reg::CLASSES);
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

fn dispatch_command(cmd: LaunchCommand, dry_run: bool, cx: &mut App) {
    match cmd {
        LaunchCommand::Pick(pipe) => {
            picker::begin(pipe, dry_run, cx);
        }
        LaunchCommand::CaughtDialog(caught, reply_tx) => {
            picker::begin_caught(caught, reply_tx, dry_run, cx);
        }
        LaunchCommand::SelectInWindow(hwnd, target) => {
            if !windows::select_in_window_by_hwnd(hwnd, target.clone(), cx) {
                let parent = target
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(fe_win::default_start_dir);
                open_explorer_window_selecting(parent, target, dry_run, cx);
            }
        }
        LaunchCommand::Select(target) => {
            let parent = target
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(fe_win::default_start_dir);
            open_explorer_window_selecting(parent, target, dry_run, cx);
        }
        LaunchCommand::MountDiscImage(image_path) => {
            open_explorer_window_mounting(image_path, dry_run, cx);
        }
        LaunchCommand::OpenPath(path) => {
            open_explorer_window(Some(path), dry_run, cx);
        }
        LaunchCommand::Normal => {
            open_explorer_window(None, dry_run, cx);
        }
    }
}

fn main() {
    if let Some(first_arg) = std::env::args_os().nth(1) {
        if first_arg == fe_win::neighbours::ARG {
            std::process::exit(fe_win::neighbours::helper_main());
        }
        if first_arg == fe_win::dialog_catch::RECOVER_ARG {
            let token = std::env::args()
                .nth(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            std::process::exit(fe_win::dialog_catch::recover_main(token));
        }
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    fe_core::set_char_collator(fe_win::collate::compare_chars);

    let raw_args: Vec<String> = std::env::args().collect();
    let dry_run = raw_args.iter().any(|a| a == "--dry-run")
        || std::env::var("FE_DRY_RUN").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    // Forward non-folder shell places (e.g. Control Panel `::{CLSID}`, `shell:Fonts`) back to
    // Windows File Explorer without looping.
    if let Some(first_non_flag) = raw_args.iter().skip(1).find(|a| !a.starts_with("--")) {
        if map_shell_arg(first_non_flag).is_none()
            && !first_non_flag.starts_with("/select,")
            && !first_non_flag.starts_with("/SELECT,")
            && fe_win::default_fm::is_shell_place(first_non_flag)
        {
            if !fe_win::default_fm::forwarded_recently(first_non_flag) {
                fe_win::default_fm::note_forward(first_non_flag);
                fe_win::explorer_catch::quiet_for(std::time::Duration::from_secs(5));
                fe_win::default_fm::open_place_in_explorer(first_non_flag);
            }
            return;
        }
    }

    let launch_cmd = parse_cli_args(&raw_args);
    let ipc_msg = launch_cmd.to_ipc_message();

    // Check elevation mismatch before single-instance acquire to avoid orphaned duplicates.
    let instance_name = fe_win::single_instance::instance_name();
    if !matches!(launch_cmd, LaunchCommand::Pick(_))
        && (fe_win::single_instance::runs_elevated_elsewhere(&instance_name)
            || fe_win::single_instance::elevated_copy_runs())
    {
        log::warn!("an elevated copy of Fileshelf is already running; proceeding carefully");
    }

    let _instance_guard = match fe_win::single_instance::acquire(&ipc_msg) {
        fe_win::single_instance::Role::Primary(guard) => guard,
        fe_win::single_instance::Role::Forwarded => {
            return;
        }
    };

    heal_win11_registrations();

    let (ipc_tx, ipc_rx) = channel::unbounded::<LaunchCommand>();
    {
        let tx = ipc_tx.clone();
        fe_win::single_instance::serve(move |line| {
            let _ = tx.send(LaunchCommand::from_ipc_message(&line));
        });
    }

    gpui_kit::application()
        .with_assets(FeAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.set_cursor_hide_mode(CursorHideMode::Never);
            windows::init_registry(cx);
            settings::init_settings(cx);
            let initial_mode = if fe_win::window::system_prefers_dark() {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            Theme::change(initial_mode, None, cx);
            register_keybindings(cx);

            cx.on_action(|_: &actions::Quit, cx| {
                fe_win::shell_windows::shutdown();
                settings::save_session_now(cx);
                cx.quit();
            });

            let app_settings = settings::app_settings(cx);
            picker::mirror_windows_apps(app_settings.dialog_windows_apps.clone());

            // Register live windows and common folder stand-ins in Windows' IShellWindows
            // so `SHOpenFolderAndSelectItems` ("Show in folder") selects directly in Fileshelf.
            {
                let sw_tx = ipc_tx.clone();
                fe_win::shell_windows::init(move |hwnd, target| {
                    let cmd = match hwnd {
                        Some(h) if h != 0 => LaunchCommand::SelectInWindow(h, target),
                        _ => LaunchCommand::Select(target),
                    };
                    let _ = sw_tx.send(cmd);
                });
            }

            // Start out-of-process `#32770` Open dialog catcher alongside the COM DLL when enabled.
            if fe_win::dialog_reg::is_enabled(fe_win::dialog_reg::CLASSES) {
                let dlg_tx = ipc_tx.clone();
                fe_win::dialog_catch::set(true, move |caught, reply_tx| {
                    let _ = dlg_tx.send(LaunchCommand::CaughtDialog(caught, reply_tx));
                });
            }

            // Start optional hardcoded `explorer.exe` catcher if enabled in settings.
            if app_settings.explorer_catch_enabled {
                let catch_tx = ipc_tx.clone();
                fe_win::explorer_catch::set(true, move |caught| {
                    let _ = catch_tx.send(caught_to_command(caught));
                });
            }

            // Pump forwarded single-instance and explorer-catch commands onto the GPUI loop.
            let rx = ipc_rx.clone();
            cx.spawn(async move |cx| {
                loop {
                    let msg = cx.background_spawn({
                        let rx = rx.clone();
                        async move { rx.recv().ok() }
                    })
                    .await;
                    let Some(cmd) = msg else {
                        break;
                    };
                    let _ = cx.update(|cx| dispatch_command(cmd, dry_run, cx));
                }
            })
            .detach();

            // Store the IPC sender globally so menu toggles can enable `explorer_catch` at runtime.
            cx.set_global(IpcSenderGlobal(ipc_tx));

            match launch_cmd {
                LaunchCommand::Pick(pipe) => {
                    picker::begin(pipe, dry_run, cx);
                }
                LaunchCommand::CaughtDialog(caught, reply_tx) => {
                    picker::begin_caught(caught, reply_tx, dry_run, cx);
                }
                LaunchCommand::SelectInWindow(hwnd, target) => {
                    if !windows::select_in_window_by_hwnd(hwnd, target.clone(), cx) {
                        let parent = target
                            .parent()
                            .map(Path::to_path_buf)
                            .unwrap_or_else(fe_win::default_start_dir);
                        open_explorer_window_selecting(parent, target, dry_run, cx);
                    }
                }
                LaunchCommand::Select(target) => {
                    let parent = target
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(fe_win::default_start_dir);
                    open_explorer_window_selecting(parent, target, dry_run, cx);
                }
                LaunchCommand::MountDiscImage(image_path) => {
                    open_explorer_window_mounting(image_path, dry_run, cx);
                }
                LaunchCommand::OpenPath(path) => {
                    open_explorer_window(Some(path), dry_run, cx);
                }
                LaunchCommand::Normal => {
                    let session = settings::load_saved_session();
                    if app_settings.restore_last_session && !session.windows.is_empty() {
                        for saved in session.windows {
                            open_explorer_window_from_saved(saved, dry_run, cx);
                        }
                    } else {
                        let last_bounds = session
                            .windows
                            .first()
                            .and_then(|w| w.bounds)
                            .filter(|b| b.is_valid());
                        if let Some(bounds) = last_bounds {
                            let home_path = match app_settings.home_mode {
                                fe_core::HomeMode::Dashboard | fe_core::HomeMode::QuickAccess => {
                                    fe_core::VirtualLocation::QuickAccess.path()
                                }
                                fe_core::HomeMode::UserLocation => app_settings
                                    .custom_home_dir
                                    .clone()
                                    .unwrap_or_else(|| {
                                        fe_core::VirtualLocation::QuickAccess.path()
                                    }),
                            };
                            let saved = fe_core::SavedWindow {
                                bounds: Some(bounds),
                                root: fe_core::SavedSplitNode::Leaf(fe_core::SavedPane {
                                    tabs: vec![home_path],
                                    active_tab_index: 0,
                                    tab_views: Vec::new(),
                                    tab_expanded_dirs: Vec::new(),
                                    tab_column_chains: Vec::new(),
                                }),
                                active_pane_index: 0,
                            };
                            open_explorer_window_from_saved(saved, dry_run, cx);
                        } else {
                            open_explorer_window(None, dry_run, cx);
                        }
                    }
                }
            }
            cx.activate(true);
        });
}

/// Applies the active GPUI theme colors to a native Win32 titlebar via DWM.
pub(crate) fn apply_native_titlebar_theme(window: &Window, cx: &App) {
    let hwnd = crate::picker::hwnd_of(window);
    if hwnd == 0 {
        return;
    }
    let theme = cx.theme();
    let to_rgb8 = |c: Hsla| {
        let rgb = c.to_rgb();
        (
            (rgb.r.clamp(0.0, 1.0) * 255.0).round() as u8,
            (rgb.g.clamp(0.0, 1.0) * 255.0).round() as u8,
            (rgb.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        )
    };
    fe_win::window::apply_titlebar_colors(
        hwnd,
        to_rgb8(theme.background),
        to_rgb8(theme.foreground),
        theme.is_dark(),
    );
}

/// Syncs the global `gpui-kit` theme (Light / Dark) with the current Windows system appearance
/// and optionally refreshes a native Win32 DWM titlebar.
pub(crate) fn sync_system_theme(window: &mut Window, native_titlebar: bool, cx: &mut App) {
    let want_dark = matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    if cx.theme().is_dark() != want_dark {
        let mode = if want_dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, Some(window), cx);
    }
    if native_titlebar {
        apply_native_titlebar_theme(window, cx);
    }
}

struct IpcSenderGlobal(channel::Sender<LaunchCommand>);
impl Global for IpcSenderGlobal {}

fn caught_to_command(caught: fe_win::explorer_catch::Caught) -> LaunchCommand {
    let Some(folder) = caught.folder else {
        return LaunchCommand::Normal;
    };
    match caught.selected {
        Some(sel) if sel.parent() == Some(folder.as_path()) => LaunchCommand::Select(sel),
        _ => LaunchCommand::OpenPath(folder),
    }
}

/// Enables or disables `explorer_catch` at runtime from the UI.
pub(crate) fn set_explorer_catch_enabled(enabled: bool, cx: &mut App) {
    settings::update_app_settings(cx, |s| {
        s.explorer_catch_enabled = enabled;
    });
    if let Some(tx) = cx.try_global::<IpcSenderGlobal>().map(|g| g.0.clone()) {
        fe_win::explorer_catch::set(enabled, move |caught| {
            let _ = tx.send(caught_to_command(caught));
        });
    } else {
        fe_win::explorer_catch::set(enabled, |_| {});
    }
}

/// Enables or disables the out-of-process `#32770` Open dialog catcher at runtime from the UI.
pub(crate) fn set_dialog_catch_enabled(enabled: bool, cx: &mut App) {
    if let Some(tx) = cx.try_global::<IpcSenderGlobal>().map(|g| g.0.clone()) {
        fe_win::dialog_catch::set(enabled, move |caught, reply_tx| {
            let _ = tx.send(LaunchCommand::CaughtDialog(caught, reply_tx));
        });
    } else {
        fe_win::dialog_catch::set(enabled, |_, tx| {
            let _ = tx.send(fe_win::dialog_catch::DialogReply::Windows);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_all_supported_shell_and_clsid_args() {
        assert_eq!(
            map_shell_arg("shell:RecycleBinFolder"),
            Some(ShellArg::Path(fe_core::VirtualLocation::RecycleBin.path()))
        );
        assert_eq!(
            map_shell_arg("::{645FF040-5081-101B-9F08-00AA002F954E}"),
            Some(ShellArg::Path(fe_core::VirtualLocation::RecycleBin.path()))
        );
        assert_eq!(map_shell_arg("shell:Home"), Some(ShellArg::DefaultHome));
        assert_eq!(
            map_shell_arg("shell:MyComputerFolder"),
            Some(ShellArg::DefaultHome)
        );
        assert_eq!(
            map_shell_arg("::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}"),
            Some(ShellArg::DefaultHome)
        );
        assert_eq!(
            map_shell_arg("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
            Some(ShellArg::DefaultHome)
        );
        assert_eq!(
            map_shell_arg("::{679F85CB-0220-4080-B29B-5540CC05AAB6}"),
            Some(ShellArg::DefaultHome)
        );
        assert!(matches!(
            parse_cli_args(&[
                "fileshelf.exe".into(),
                "::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}".into()
            ]),
            LaunchCommand::Normal
        ));
        assert_eq!(
            map_shell_arg("shell:QuickAccess"),
            Some(ShellArg::Path(
                fe_core::VirtualLocation::QuickAccess.path()
            ))
        );
        assert_eq!(
            map_shell_arg("shell:Favorites"),
            Some(ShellArg::Path(fe_core::VirtualLocation::Favorites.path()))
        );
        assert_eq!(
            map_shell_arg("shell:Recent"),
            Some(ShellArg::Path(fe_core::VirtualLocation::Recent.path()))
        );
        assert_eq!(
            map_shell_arg("shell:Frequent"),
            Some(ShellArg::Path(fe_core::VirtualLocation::Frequent.path()))
        );
        assert_eq!(map_shell_arg("shell:Fonts"), None);
    }

    #[test]
    fn parses_file_urls_archives_and_disc_images() {
        assert_eq!(
            address_bar::parse_file_url("file:///C:/Users/Test%20User/archive.zip"),
            Some(PathBuf::from(r"C:\Users\Test User\archive.zip"))
        );
        assert_eq!(
            address_bar::parse_file_url("file://localhost/D:/Docs/"),
            Some(PathBuf::from(r"D:\Docs\"))
        );
        assert_eq!(
            address_bar::parse_file_url("file://server/share/My%20Folder"),
            Some(PathBuf::from(r"\\server\share\My Folder"))
        );

        let base = std::env::temp_dir().join(format!("fe-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let zip_path = base.join("bundle.zip");
        let cbz_path = base.join("comic.cbz");
        let iso_path = base.join("disc.iso");
        let txt_path = base.join("notes.txt");
        for p in [&zip_path, &cbz_path, &iso_path, &txt_path] {
            std::fs::write(p, b"test").unwrap();
        }

        assert!(matches!(
            parse_cli_args(&["fileshelf.exe".into(), zip_path.to_string_lossy().into()]),
            LaunchCommand::OpenPath(p) if p == zip_path
        ));
        assert!(matches!(
            parse_cli_args(&["fileshelf.exe".into(), cbz_path.to_string_lossy().into()]),
            LaunchCommand::OpenPath(p) if p == cbz_path
        ));
        assert!(matches!(
            parse_cli_args(&["fileshelf.exe".into(), iso_path.to_string_lossy().into()]),
            LaunchCommand::MountDiscImage(p) if p == iso_path
        ));
        assert!(matches!(
            parse_cli_args(&["fileshelf.exe".into(), txt_path.to_string_lossy().into()]),
            LaunchCommand::Select(p) if p == txt_path
        ));

        let url = format!(
            "file:///{}",
            zip_path.to_string_lossy().replace('\\', "/")
        );
        assert!(matches!(
            parse_cli_args(&["fileshelf.exe".into(), url]),
            LaunchCommand::OpenPath(p) if p == zip_path
        ));

        let _ = std::fs::remove_dir_all(&base);
    }
}
