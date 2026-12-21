//! Persistent application settings and session stores:
//! - `%APPDATA%\file-explorer-re\folder_views.json`: global + per-folder view settings
//! - `%APPDATA%\file-explorer-re\settings.json`: panel sizes/visibility, sidebar, Home, session toggle
//! - `%APPDATA%\file-explorer-re\session.json`: open windows, bounds, split layouts, tabs

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use fe_core::{
    AppSettings, FolderViewSettings, FolderViewUpdateScope, FolderViewsStore, SavedWindowBounds,
    SessionState,
};
use gpui_kit::*;

#[cfg(debug_assertions)]
const APP_CONFIG_DIR: &str = "file-explorer-re-dev";
#[cfg(not(debug_assertions))]
const APP_CONFIG_DIR: &str = "file-explorer-re";
const FOLDER_VIEWS_FILE: &str = "folder_views.json";
const APP_SETTINGS_FILE: &str = "settings.json";
const SESSION_FILE: &str = "session.json";

pub(crate) struct FolderViewsGlobal {
    store: FolderViewsStore,
    path: PathBuf,
}

impl Global for FolderViewsGlobal {}

pub(crate) struct AppSettingsGlobal {
    settings: AppSettings,
    path: PathBuf,
    _save_task: Option<Task<()>>,
}

impl Global for AppSettingsGlobal {}

pub(crate) struct SessionPersistenceGlobal {
    path: PathBuf,
    _save_task: Option<Task<()>>,
}

impl Global for SessionPersistenceGlobal {}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("FE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_CONFIG_DIR)
}

fn config_file_path(file_name: &str) -> PathBuf {
    config_dir().join(file_name)
}

pub(crate) fn init_settings(cx: &mut App) {
    init_folder_views(cx);
    init_app_settings(cx);
    init_session_persistence(cx);
}

pub(crate) fn init_folder_views(cx: &mut App) {
    if cx.try_global::<FolderViewsGlobal>().is_some() {
        return;
    }
    let path = config_file_path(FOLDER_VIEWS_FILE);
    let store = match FolderViewsStore::load_from_path(&path) {
        Ok(store) => store,
        Err(err) => {
            log::warn!("failed to load folder views ({err}); using defaults");
            FolderViewsStore::default()
        }
    };
    cx.set_global(FolderViewsGlobal { store, path });
}

fn init_app_settings(cx: &mut App) {
    if cx.try_global::<AppSettingsGlobal>().is_some() {
        return;
    }
    let path = config_file_path(APP_SETTINGS_FILE);
    let settings = match AppSettings::load_from_path(&path) {
        Ok(settings) => settings,
        Err(err) => {
            log::warn!("failed to load app settings ({err}); using defaults");
            AppSettings::default()
        }
    };
    cx.set_global(AppSettingsGlobal {
        settings,
        path,
        _save_task: None,
    });
}

fn init_session_persistence(cx: &mut App) {
    if cx.try_global::<SessionPersistenceGlobal>().is_some() {
        return;
    }
    cx.set_global(SessionPersistenceGlobal {
        path: config_file_path(SESSION_FILE),
        _save_task: None,
    });
}

fn persist_folder_views(store: &FolderViewsStore, path: &Path) {
    if let Err(err) = store.save_to_path(path) {
        log::warn!("failed to save folder views to {}: {err}", path.display());
    }
}

fn persist_app_settings_file(settings: &AppSettings, path: &Path) {
    if let Err(err) = settings.save_to_path(path) {
        log::warn!("failed to save app settings to {}: {err}", path.display());
    }
}

fn persist_session_file(session: &SessionState, path: &Path) {
    if let Err(err) = session.save_to_path(path) {
        log::warn!("failed to save session to {}: {err}", path.display());
    }
}

// ── Folder Views ─────────────────────────────────────────────────────────────

pub(crate) fn global_view_settings(cx: &App) -> FolderViewSettings {
    cx.try_global::<FolderViewsGlobal>()
        .map(|g| g.store.global)
        .unwrap_or_default()
}

pub(crate) fn is_using_global_view(path: &Path, cx: &App) -> bool {
    cx.try_global::<FolderViewsGlobal>()
        .map(|g| g.store.is_using_global(path))
        .unwrap_or(true)
}

pub(crate) fn touch_and_resolve_view_settings(path: &Path, cx: &mut App) -> FolderViewSettings {
    init_folder_views(cx);
    let now = now_unix_ms();
    cx.update_global::<FolderViewsGlobal, _>(|g, _| g.store.touch_and_resolve(path, now))
}

pub(crate) fn set_use_global_view_with_seed(
    path: &Path,
    use_global: bool,
    seed: FolderViewSettings,
    cx: &mut App,
) -> FolderViewSettings {
    init_folder_views(cx);
    let now = now_unix_ms();
    cx.update_global::<FolderViewsGlobal, _>(|g, _| {
        let resolved = g.store.set_use_global_with_seed(path, use_global, seed, now);
        persist_folder_views(&g.store, &g.path);
        resolved
    })
}

pub(crate) fn set_global_view_settings(
    settings: FolderViewSettings,
    cx: &mut App,
) -> FolderViewSettings {
    init_folder_views(cx);
    cx.update_global::<FolderViewsGlobal, _>(|g, _| {
        let saved = g.store.set_global(settings);
        persist_folder_views(&g.store, &g.path);
        saved
    })
}

pub(crate) fn update_folder_view(
    path: &Path,
    cx: &mut App,
    f: impl FnOnce(&mut FolderViewSettings),
) -> FolderViewUpdateScope {
    update_folder_view_with_persist(path, true, cx, f)
}

pub(crate) fn update_folder_view_with_persist(
    path: &Path,
    persist: bool,
    cx: &mut App,
    f: impl FnOnce(&mut FolderViewSettings),
) -> FolderViewUpdateScope {
    init_folder_views(cx);
    let now = now_unix_ms();
    cx.update_global::<FolderViewsGlobal, _>(|g, _| {
        let scope = g.store.update_for_path(path, now, f);
        if persist {
            persist_folder_views(&g.store, &g.path);
        }
        scope
    })
}

// ── App Settings ─────────────────────────────────────────────────────────────

pub(crate) fn app_settings(cx: &App) -> AppSettings {
    cx.try_global::<AppSettingsGlobal>()
        .map(|g| g.settings.clone())
        .unwrap_or_default()
}

pub(crate) fn update_app_settings(cx: &mut App, f: impl FnOnce(&mut AppSettings)) {
    init_app_settings(cx);
    cx.update_global::<AppSettingsGlobal, _>(|g, _| {
        f(&mut g.settings);
        g.settings.clamp_in_place();
        g._save_task = None;
        persist_app_settings_file(&g.settings, &g.path);
    });
}

pub(crate) fn update_app_settings_debounced(cx: &mut App, f: impl FnOnce(&mut AppSettings)) {
    init_app_settings(cx);
    cx.update_global::<AppSettingsGlobal, _>(|g, _| {
        f(&mut g.settings);
        g.settings.clamp_in_place();
    });
    let task = cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(300))
            .await;
        let _ = cx.update(|cx| {
            if let Some(g) = cx.try_global::<AppSettingsGlobal>() {
                persist_app_settings_file(&g.settings, &g.path);
            }
        });
    });
    cx.update_global::<AppSettingsGlobal, _>(|g, _| {
        g._save_task = Some(task);
    });
}

// ── Session Persistence ──────────────────────────────────────────────────────

pub(crate) fn window_bounds_to_saved(wb: WindowBounds) -> SavedWindowBounds {
    let (bounds, maximized) = match wb {
        WindowBounds::Maximized(b) => (b, true),
        WindowBounds::Fullscreen(b) => (b, true),
        WindowBounds::Windowed(b) => (b, false),
    };
    SavedWindowBounds {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
        maximized,
    }
}

pub(crate) fn saved_to_window_bounds(saved: SavedWindowBounds) -> WindowBounds {
    let bounds = Bounds::new(
        point(px(saved.x), px(saved.y)),
        size(px(saved.width), px(saved.height)),
    );
    if saved.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    }
}

pub(crate) fn load_saved_session() -> SessionState {
    let path = config_file_path(SESSION_FILE);
    match SessionState::load_from_path(&path) {
        Ok(session) => session,
        Err(err) => {
            log::warn!("failed to load session ({err}); starting fresh");
            SessionState::default()
        }
    }
}

/// Snapshot every open explorer window and write `session.json` immediately.
pub(crate) fn save_session_now(cx: &mut App) {
    init_session_persistence(cx);
    let session = crate::windows::snapshot_all_windows(cx);
    if session.windows.is_empty() {
        return;
    }
    let path = cx
        .try_global::<SessionPersistenceGlobal>()
        .map(|g| g.path.clone())
        .unwrap_or_else(|| config_file_path(SESSION_FILE));
    persist_session_file(&session, &path);
}

/// Save session when a window is closing (`on_window_should_close`):
/// - If it is the last remaining window, saves it (using `closing_bounds` without re-entering the window)
///   and flushes its latest panel settings.
/// - If other windows remain open, saves those remaining windows.
pub(crate) fn save_session_on_window_close(
    closing_win_id: WindowId,
    closing_bounds: WindowBounds,
    cx: &mut App,
) {
    init_session_persistence(cx);
    let session = crate::windows::snapshot_for_closing_window(closing_win_id, closing_bounds, cx);
    if session.windows.is_empty() {
        return;
    }
    let path = cx
        .try_global::<SessionPersistenceGlobal>()
        .map(|g| g.path.clone())
        .unwrap_or_else(|| config_file_path(SESSION_FILE));
    persist_session_file(&session, &path);
}

/// Schedule a debounced session write (~500ms) so navigation, tab, split, and window-move
/// changes are persisted automatically without blocking UI interactions.
pub(crate) fn schedule_session_save(cx: &mut App) {
    init_session_persistence(cx);
    let task = cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(500))
            .await;
        let _ = cx.update(|cx| {
            save_session_now(cx);
        });
    });
    cx.update_global::<SessionPersistenceGlobal, _>(|g, _| {
        g._save_task = Some(task);
    });
}
