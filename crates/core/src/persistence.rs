use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{FolderViewSettings, HomeLayout, SidebarMode, SplitDirection, StatusBarStyle};

pub const APP_SETTINGS_SCHEMA_VERSION: u32 = 1;
pub const SESSION_SCHEMA_VERSION: u32 = 1;

pub const DEFAULT_SIDEBAR_WIDTH: f32 = 166.0;
pub const MIN_SIDEBAR_WIDTH: f32 = 166.0;
pub const MAX_SIDEBAR_WIDTH: f32 = 420.0;

pub const DEFAULT_RIGHT_PANEL_WIDTH: f32 = 300.0;
pub const MIN_RIGHT_PANEL_WIDTH: f32 = 240.0;
pub const MAX_RIGHT_PANEL_WIDTH: f32 = 520.0;

/// Visual-only customization for a pinned Quick Access item in the left sidebar.
///
/// Keyed in [`AppSettings::quick_access_custom`] by the normalized folder key so the
/// real folder name and native Windows icon are never modified.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct QuickAccessCustomization {
    /// Optional sidebar-only display label. Empty/whitespace falls back to the folder name.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Optional bundled Lucide icon variant name (e.g. `"Folder"`).
    #[serde(default)]
    pub icon: Option<String>,
}

/// Which destination clicking `Home` in the sidebar navigates to.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum HomeMode {
    Dashboard,
    #[default]
    QuickAccess,
    UserLocation,
}

/// Persisted global application preferences (panel sizes/states, sidebar visibility,
/// Home configuration, and session restore behavior).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub version: u32,
    /// Restore last open windows, split layouts, and tabs on startup.
    pub restore_last_session: bool,
    pub sidebar_mode: SidebarMode,
    pub sidebar_width: f32,
    pub right_panel_visible: bool,
    pub right_panel_width: f32,
    pub tab_bar_visible: bool,
    /// Show the 2 px top accent indicator on the selected tab.
    pub show_tab_indicator: bool,
    pub path_bar_visible: bool,
    pub status_bar_visible: bool,
    pub status_bar_style: StatusBarStyle,
    pub explorer_show_home: bool,
    pub explorer_show_favorites: bool,
    pub explorer_show_recent: bool,
    pub explorer_show_frequent: bool,
    pub explorer_show_recycle_bin: bool,
    pub explorer_show_quick_access: bool,
    pub explorer_show_this_pc: bool,
    pub explorer_quick_access_expanded: bool,
    pub explorer_this_pc_expanded: bool,
    pub home_mode: HomeMode,
    pub custom_home_dir: Option<PathBuf>,
    pub home_layout: HomeLayout,
    /// Optional WinEvent hook to catch hardcoded `explorer.exe` launches.
    pub explorer_catch_enabled: bool,
    /// Exe names (lowercase) that keep Windows' native Open/Save dialog.
    pub dialog_windows_apps: Vec<String>,
    /// Pinned start folder per calling app (`app.exe` lowercase -> folder path).
    pub dialog_folders: HashMap<String, String>,
    /// Last picked folder per calling app (`app.exe` lowercase -> folder path).
    pub dialog_last_folders: HashMap<String, String>,
    /// Remembered Open/Save picker window size (`[width, height]` logical px).
    pub picker_size: Option<[u16; 2]>,
    /// Sidebar-only Quick Access label/icon customizations keyed by normalized folder key.
    #[serde(default)]
    pub quick_access_custom: HashMap<String, QuickAccessCustomization>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: APP_SETTINGS_SCHEMA_VERSION,
            restore_last_session: true,
            sidebar_mode: SidebarMode::Expanded,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            right_panel_visible: false,
            right_panel_width: DEFAULT_RIGHT_PANEL_WIDTH,
            tab_bar_visible: true,
            show_tab_indicator: false,
            path_bar_visible: true,
            status_bar_visible: true,
            status_bar_style: StatusBarStyle::Floating,
            explorer_show_home: true,
            explorer_show_favorites: true,
            explorer_show_recent: true,
            explorer_show_frequent: true,
            explorer_show_recycle_bin: false,
            explorer_show_quick_access: true,
            explorer_show_this_pc: true,
            explorer_quick_access_expanded: true,
            explorer_this_pc_expanded: true,
            home_mode: HomeMode::QuickAccess,
            custom_home_dir: None,
            home_layout: HomeLayout::default(),
            explorer_catch_enabled: false,
            dialog_windows_apps: Vec::new(),
            dialog_folders: HashMap::new(),
            dialog_last_folders: HashMap::new(),
            picker_size: None,
            quick_access_custom: HashMap::new(),
        }
    }
}

impl AppSettings {
    pub fn clamp_in_place(&mut self) {
        if !self.sidebar_width.is_finite() {
            self.sidebar_width = DEFAULT_SIDEBAR_WIDTH;
        }
        self.sidebar_width = self.sidebar_width.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);

        if !self.right_panel_width.is_finite() {
            self.right_panel_width = DEFAULT_RIGHT_PANEL_WIDTH;
        }
        self.right_panel_width = self
            .right_panel_width
            .clamp(MIN_RIGHT_PANEL_WIDTH, MAX_RIGHT_PANEL_WIDTH);
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(format!("read {}: {err}", path.display())),
        };
        let mut settings: Self = serde_json::from_str(&content)
            .map_err(|err| format!("parse {}: {err}", path.display()))?;
        settings.version = APP_SETTINGS_SCHEMA_VERSION;
        settings.clamp_in_place();
        Ok(settings)
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        atomic_write_json(path, self)
    }
}

/// Window outer geometry saved for session restore.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindowBounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

impl SavedWindowBounds {
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width >= 300.0
            && self.height >= 200.0
    }
}

/// Persisted tab list for a single pane in a split tree.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SavedPane {
    pub tabs: Vec<PathBuf>,
    #[serde(default)]
    pub active_tab_index: usize,
    /// Optional per-tab session view overrides parallel to `tabs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tab_views: Vec<Option<FolderViewSettings>>,
    /// Optional per-tab expanded Tree Details folders parallel to `tabs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tab_expanded_dirs: Vec<Vec<PathBuf>>,
    /// Optional per-tab open Columns view subfolder chains parallel to `tabs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tab_column_chains: Vec<Vec<PathBuf>>,
}

/// Serializable mirror of `SplitNode` (without transient runtime IDs).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum SavedSplitNode {
    Leaf(SavedPane),
    Branch {
        orientation: SplitDirection,
        children: Vec<SavedSplitNode>,
    },
}

/// Persisted state of a single explorer window.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedWindow {
    pub bounds: Option<SavedWindowBounds>,
    pub root: SavedSplitNode,
    #[serde(default)]
    pub active_pane_index: usize,
}

/// Persisted multi-window workspace session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionState {
    pub version: u32,
    pub windows: Vec<SavedWindow>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            version: SESSION_SCHEMA_VERSION,
            windows: Vec::new(),
        }
    }
}

impl SessionState {
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(format!("read {}: {err}", path.display())),
        };
        let mut session: Self = serde_json::from_str(&content)
            .map_err(|err| format!("parse {}: {err}", path.display()))?;
        session.version = SESSION_SCHEMA_VERSION;
        Ok(session)
    }

    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        atomic_write_json(path, self)
    }
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(value)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let tmp_path = path.with_extension("json.tmp");
    std::fs::write(&tmp_path, json)?;
    std::fs::rename(&tmp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkspaceState;

    #[test]
    fn app_settings_roundtrip_and_clamp() {
        let mut settings = AppSettings::default();
        settings.restore_last_session = false;
        settings.sidebar_mode = SidebarMode::Rail;
        settings.sidebar_width = 999.0;
        settings.right_panel_visible = true;
        settings.right_panel_width = 50.0;
        settings.home_mode = HomeMode::Dashboard;
        settings.custom_home_dir = Some(PathBuf::from(r"C:\Projects"));
        settings.explorer_show_recycle_bin = true;
        settings.clamp_in_place();

        assert_eq!(settings.sidebar_width, MAX_SIDEBAR_WIDTH);
        assert_eq!(settings.right_panel_width, MIN_RIGHT_PANEL_WIDTH);

        let dir = std::env::temp_dir().join(format!("fe_core_settings_test_{}", std::process::id()));
        let file = dir.join("settings.json");
        settings.save_to_path(&file).expect("save");
        let loaded = AppSettings::load_from_path(&file).expect("load");
        assert_eq!(loaded, settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn quick_access_custom_roundtrip_and_legacy_default() {
        let mut settings = AppSettings::default();
        settings.quick_access_custom.insert(
            r"c:\users\re\projects".to_string(),
            QuickAccessCustomization {
                display_name: Some("Work".to_string()),
                icon: Some("Briefcase".to_string()),
            },
        );
        let dir = std::env::temp_dir().join(format!(
            "fe_core_qa_custom_test_{}",
            std::process::id()
        ));
        let file = dir.join("settings.json");
        settings.save_to_path(&file).expect("save");
        let loaded = AppSettings::load_from_path(&file).expect("load");
        assert_eq!(loaded.quick_access_custom, settings.quick_access_custom);

        let legacy = r#"{"version":1,"sidebar_width":200.0}"#;
        let parsed: AppSettings = serde_json::from_str(legacy).expect("legacy parse");
        assert!(parsed.quick_access_custom.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_split_tree_roundtrip() {
        let mut ws = WorkspaceState::new(PathBuf::from(r"C:\Alpha"));
        let p1 = ws.active_pane_id();
        ws.open_new_tab(p1, PathBuf::from(r"C:\Beta"));
        let p2 = ws
            .split_pane(p1, SplitDirection::Horizontal)
            .expect("split h");
        ws.open_new_tab(p2, PathBuf::from(r"C:\Gamma"));
        let p3 = ws
            .split_pane(p2, SplitDirection::Vertical)
            .expect("split v");
        ws.set_active_pane(p3);

        let mut custom_view = FolderViewSettings::default();
        custom_view.view_mode = crate::ViewMode::Columns;
        custom_view.sort_field = crate::SortField::Modified;
        custom_view.show_hidden = true;
        {
            let p1_tabs = ws.pane_mut(p1).unwrap().tabs_mut();
            p1_tabs[0].expand_dir(PathBuf::from(r"C:\Alpha\Sub1"));
            p1_tabs[0].expand_dir(PathBuf::from(r"C:\Alpha\Sub1\Deep"));
            p1_tabs[1].set_session_global_view(Some(custom_view));
            p1_tabs[1].set_column_selection(0, Some(PathBuf::from(r"C:\Beta\One")));
            p1_tabs[1].set_column_selection(1, Some(PathBuf::from(r"C:\Beta\One\Two")));
        }

        let (root, active_idx) = ws.export_split_snapshot();
        let session = SessionState {
            version: SESSION_SCHEMA_VERSION,
            windows: vec![SavedWindow {
                bounds: Some(SavedWindowBounds {
                    x: 100.0,
                    y: 50.0,
                    width: 1280.0,
                    height: 800.0,
                    maximized: false,
                }),
                root,
                active_pane_index: active_idx,
            }],
        };

        let dir = std::env::temp_dir().join(format!("fe_core_session_test_{}", std::process::id()));
        let file = dir.join("session.json");
        session.save_to_path(&file).expect("save");
        let loaded = SessionState::load_from_path(&file).expect("load");
        assert_eq!(loaded, session);

        let win = &loaded.windows[0];
        let restored = WorkspaceState::from_saved_split(
            win.root.clone(),
            win.active_pane_index,
            PathBuf::from(r"C:\Fallback"),
        );
        assert_eq!(restored.pane_count(), 3);
        let restored_ids = restored.pane_ids();
        assert_eq!(restored.active_pane_id(), restored_ids[2]);
        let p1_restored = restored.pane(restored_ids[0]).unwrap();
        assert_eq!(p1_restored.tabs().len(), 2);
        assert_eq!(p1_restored.tabs()[0].session_global_view(), None);
        assert!(p1_restored.tabs()[0].expanded_dirs().contains(Path::new(r"C:\Alpha\Sub1")));
        assert!(p1_restored.tabs()[0].expanded_dirs().contains(Path::new(r"C:\Alpha\Sub1\Deep")));
        assert_eq!(p1_restored.tabs()[1].session_global_view(), Some(custom_view));
        assert_eq!(p1_restored.tabs()[1].view_mode(), crate::ViewMode::Columns);
        assert_eq!(
            p1_restored.tabs()[1].column_chain(),
            &[
                PathBuf::from(r"C:\Beta\One"),
                PathBuf::from(r"C:\Beta\One\Two"),
            ]
        );
        assert_eq!(restored.pane(restored_ids[1]).unwrap().tabs().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
