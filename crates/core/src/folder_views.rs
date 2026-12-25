use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{GroupBy, SortField, SortOrder, ViewMode};

pub const FOLDER_VIEWS_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_MAX_FOLDER_ENTRIES: usize = 4096;

pub const ICONS_SIZE_MIN: u32 = 32;
pub const ICONS_SIZE_MAX: u32 = 80;
pub const ICONS_SIZE_STEP: u32 = 4;
pub const ICONS_SIZE_DEFAULT: u32 = 64;

pub const ICONS_SPACING_MIN: u32 = 0;
pub const ICONS_SPACING_MAX: u32 = 40;
pub const ICONS_SPACING_STEP: u32 = 2;
pub const ICONS_SPACING_DEFAULT: u32 = 0;

pub const LARGE_ICONS_SIZE_MIN: u32 = 96;
pub const LARGE_ICONS_SIZE_MAX: u32 = 256;
pub const LARGE_ICONS_SIZE_STEP: u32 = 8;
pub const LARGE_ICONS_SIZE_DEFAULT: u32 = 96;

pub const LARGE_ICONS_SPACING_MIN: u32 = 0;
pub const LARGE_ICONS_SPACING_MAX: u32 = 48;
pub const LARGE_ICONS_SPACING_STEP: u32 = 2;
pub const LARGE_ICONS_SPACING_DEFAULT: u32 = 0;

const COMPACT_SPACING_THRESHOLD: u32 = 8;

pub const SMALL_ICONS_SPACING_MIN: u32 = 120;
pub const SMALL_ICONS_SPACING_MAX: u32 = 360;
pub const SMALL_ICONS_SPACING_STEP: u32 = 8;
pub const SMALL_ICONS_SPACING_DEFAULT: u32 = 232;

/// Computed layout metrics for `Icons` / `LargeIcons` grids so rendering and keyboard
/// navigation stay pixel-for-pixel in sync.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IconGridMetrics {
    pub icon_px: u32,
    pub thumb_request_px: u32,
    pub tile_w: f32,
    pub min_gap: f32,
    pub tile_row_units: usize,
}

/// Complete set of view settings that can be configured globally or per folder.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderViewSettings {
    pub view_mode: ViewMode,
    pub sort_field: SortField,
    pub sort_order: SortOrder,
    pub group_by: GroupBy,
    pub group_order: SortOrder,
    pub show_hidden: bool,
    pub show_dotfiles: bool,
    pub show_extensions: bool,
    pub large_icons_size: u32,
    pub large_icons_spacing: u32,
    pub icons_size: u32,
    pub icons_spacing: u32,
    pub small_icons_spacing: u32,
}

impl Default for FolderViewSettings {
    fn default() -> Self {
        Self {
            view_mode: ViewMode::TreeDetails,
            sort_field: SortField::Name,
            sort_order: SortOrder::Asc,
            group_by: GroupBy::None,
            group_order: SortOrder::Asc,
            show_hidden: false,
            show_dotfiles: false,
            show_extensions: true,
            large_icons_size: LARGE_ICONS_SIZE_DEFAULT,
            large_icons_spacing: LARGE_ICONS_SPACING_DEFAULT,
            icons_size: ICONS_SIZE_DEFAULT,
            icons_spacing: ICONS_SPACING_DEFAULT,
            small_icons_spacing: SMALL_ICONS_SPACING_DEFAULT,
        }
    }
}

impl FolderViewSettings {
    /// Clamp icon sizes and grid spacings to their non-overlapping valid ranges.
    pub fn clamp_in_place(&mut self) {
        self.large_icons_size = self
            .large_icons_size
            .clamp(LARGE_ICONS_SIZE_MIN, LARGE_ICONS_SIZE_MAX);
        self.large_icons_spacing = self
            .large_icons_spacing
            .clamp(LARGE_ICONS_SPACING_MIN, LARGE_ICONS_SPACING_MAX);
        self.icons_size = self.icons_size.clamp(ICONS_SIZE_MIN, ICONS_SIZE_MAX);
        self.icons_spacing = self
            .icons_spacing
            .clamp(ICONS_SPACING_MIN, ICONS_SPACING_MAX);
        self.small_icons_spacing = self
            .small_icons_spacing
            .clamp(SMALL_ICONS_SPACING_MIN, SMALL_ICONS_SPACING_MAX);
    }

    /// Compute layout metrics for `ViewMode::LargeIcons`, `ViewMode::Icons`, or `ViewMode::SmallIcons`.
    pub fn icon_grid_metrics(&self, mode: ViewMode) -> IconGridMetrics {
        const GRID_UNIT: f32 = 4.0;
        if mode == ViewMode::SmallIcons {
            let col_w = self
                .small_icons_spacing
                .clamp(SMALL_ICONS_SPACING_MIN, SMALL_ICONS_SPACING_MAX)
                as f32;
            return IconGridMetrics {
                icon_px: 16,
                thumb_request_px: 24,
                tile_w: col_w,
                min_gap: 8.0,
                tile_row_units: 6, // 24px (22px row + 2px vertical breathing room)
            };
        }
        let (icon_px, spacing, tile_w) = if mode == ViewMode::LargeIcons {
            let icon = self
                .large_icons_size
                .clamp(LARGE_ICONS_SIZE_MIN, LARGE_ICONS_SIZE_MAX);
            let gap = self
                .large_icons_spacing
                .clamp(LARGE_ICONS_SPACING_MIN, LARGE_ICONS_SPACING_MAX);
            let extra_w = if gap < COMPACT_SPACING_THRESHOLD {
                12.0 + (gap as f32 / COMPACT_SPACING_THRESHOLD as f32) * 28.0
            } else {
                40.0
            };
            (icon, gap, (icon as f32 + extra_w).round())
        } else {
            let icon = self.icons_size.clamp(ICONS_SIZE_MIN, ICONS_SIZE_MAX);
            let gap = self
                .icons_spacing
                .clamp(ICONS_SPACING_MIN, ICONS_SPACING_MAX);
            let (extra_w, min_tile_w) = if gap < COMPACT_SPACING_THRESHOLD {
                let t = gap as f32 / COMPACT_SPACING_THRESHOLD as f32;
                (16.0 + t * 32.0, 60.0 + t * 20.0)
            } else {
                (48.0, 80.0)
            };
            (icon, gap, (icon as f32 + extra_w).max(min_tile_w).round())
        };

        // Snap Win32 thumbnail/icon cache requests to standard size buckets >= icon_px
        // so dragging the slider stays sharp without thrashing the thumbnail cache.
        let thumb_request_px = [48u32, 64, 96, 128, 192, 256]
            .into_iter()
            .find(|&bucket| bucket >= icon_px)
            .unwrap_or(256);

        // Tile height is icon_px + 46px (6px top/bottom padding + 4px gap + 30px 2-line label).
        // Always reserve at least that height plus spacing so selection highlights never overlap vertically.
        let row_h = icon_px as f32 + 46.0 + spacing as f32;
        let tile_row_units = ((row_h / GRID_UNIT).ceil() as usize).max(16);

        IconGridMetrics {
            icon_px,
            thumb_request_px,
            tile_w,
            min_gap: spacing as f32,
            tile_row_units,
        }
    }
}

/// Persisted per-folder record.
///
/// When `use_global` is `true`, `settings` is kept intact (bypassed rather than deleted)
/// so unchecking `Use Global View Settings` restores the folder's previous custom config.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderViewEntry {
    pub use_global: bool,
    pub settings: FolderViewSettings,
    pub last_used_ms: i64,
}

impl Default for FolderViewEntry {
    fn default() -> Self {
        Self {
            use_global: true,
            settings: FolderViewSettings::default(),
            last_used_ms: 0,
        }
    }
}

/// Scope affected by a folder view mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FolderViewUpdateScope {
    /// The folder was using global view settings, so `global` was updated.
    Global(FolderViewSettings),
    /// The folder has per-folder view settings active, so only that folder was updated.
    PerFolder(FolderViewSettings),
}

impl FolderViewUpdateScope {
    pub fn settings(self) -> FolderViewSettings {
        match self {
            Self::Global(s) | Self::PerFolder(s) => s,
        }
    }
}

/// Centralized store for global + per-folder view settings, serialized to JSON.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderViewsStore {
    pub version: u32,
    pub global: FolderViewSettings,
    pub per_folder: BTreeMap<String, FolderViewEntry>,
}

impl Default for FolderViewsStore {
    fn default() -> Self {
        Self {
            version: FOLDER_VIEWS_SCHEMA_VERSION,
            global: FolderViewSettings::default(),
            per_folder: BTreeMap::new(),
        }
    }
}

/// Normalize a folder path into a canonical case-folded key suitable for Windows
/// filesystem paths, UNC paths, archive subpaths, and `shell:` virtual locations.
pub fn normalize_folder_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Virtual locations (e.g. `shell:RecycleBinFolder`).
    if trimmed.len() >= 6 && trimmed[..6].eq_ignore_ascii_case("shell:") {
        return trimmed.to_lowercase();
    }

    // Strip Windows verbatim prefix `\\?\` if present (handling `\\?\UNC\server\share`).
    let stripped = if let Some(rest) = trimmed.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        trimmed.to_string()
    };

    // Normalize slashes to backslashes and collapse redundant trailing separators.
    let mut norm = stripped.replace('/', r"\");
    let is_unc = norm.starts_with(r"\\");

    // Preserve drive root `c:\` (length 3 like `C:\`), otherwise strip trailing `\`.
    while norm.ends_with('\\') {
        let bytes = norm.as_bytes();
        if bytes.len() == 3 && bytes[1] == b':' {
            break;
        }
        // Don't strip UNC prefix `\\` completely.
        if is_unc && norm.len() <= 2 {
            break;
        }
        norm.pop();
    }

    // Ensure bare drive letter `C:` becomes `c:\`.
    let bytes = norm.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        norm.push('\\');
    }

    norm.to_lowercase()
}

impl FolderViewsStore {
    /// Returns `true` if `path` currently uses global view settings
    /// (either untouched or explicitly switched back to global while preserving its entry).
    pub fn is_using_global(&self, path: &Path) -> bool {
        let key = normalize_folder_key(path);
        self.per_folder.get(&key).map(|e| e.use_global).unwrap_or(true)
    }

    /// Returns the effective view settings for `path` without mutating the store.
    pub fn effective_for(&self, path: &Path) -> FolderViewSettings {
        let key = normalize_folder_key(path);
        match self.per_folder.get(&key) {
            Some(entry) if !entry.use_global => entry.settings,
            _ => self.global,
        }
    }

    /// Resolves effective view settings for `path` and refreshes `last_used_ms`
    /// if a per-folder entry already exists. Does not create entries for untouched folders.
    pub fn touch_and_resolve(&mut self, path: &Path, now_ms: i64) -> FolderViewSettings {
        let key = normalize_folder_key(path);
        if let Some(entry) = self.per_folder.get_mut(&key) {
            entry.last_used_ms = now_ms;
            if !entry.use_global {
                return entry.settings;
            }
        }
        self.global
    }

    /// Toggle whether `path` uses global view settings.
    ///
    /// - Setting `use_global = true` keeps any existing per-folder config stored (bypassed).
    /// - Setting `use_global = false` restores the previously stored per-folder config if one
    ///   exists, or forks the current `global` settings if this folder was untouched.
    pub fn set_use_global(
        &mut self,
        path: &Path,
        use_global: bool,
        now_ms: i64,
    ) -> FolderViewSettings {
        self.set_use_global_with_seed(path, use_global, self.global, now_ms)
    }

    /// Toggle whether `path` uses global view settings, using `seed` when forking an
    /// untouched folder into per-folder mode (e.g. preserving a tab's temporary global view).
    pub fn set_use_global_with_seed(
        &mut self,
        path: &Path,
        use_global: bool,
        mut seed: FolderViewSettings,
        now_ms: i64,
    ) -> FolderViewSettings {
        let key = normalize_folder_key(path);
        if key.is_empty() {
            return self.global;
        }

        if use_global {
            if let Some(entry) = self.per_folder.get_mut(&key) {
                entry.use_global = true;
                entry.last_used_ms = now_ms;
            }
            self.global
        } else {
            seed.clamp_in_place();
            let entry = self.per_folder.entry(key).or_insert(FolderViewEntry {
                use_global: false,
                settings: seed,
                last_used_ms: now_ms,
            });
            entry.use_global = false;
            entry.last_used_ms = now_ms;
            let resolved = entry.settings;
            self.prune(DEFAULT_MAX_FOLDER_ENTRIES);
            resolved
        }
    }

    /// Replace the persisted global defaults with `settings` (clamped).
    pub fn set_global(&mut self, mut settings: FolderViewSettings) -> FolderViewSettings {
        settings.clamp_in_place();
        self.global = settings;
        self.global
    }

    /// Mutate view settings for `path`:
    /// - If `path` is using global settings, mutates `self.global`.
    /// - If `path` is using per-folder settings, mutates `self.per_folder[key].settings`.
    pub fn update_for_path(
        &mut self,
        path: &Path,
        now_ms: i64,
        f: impl FnOnce(&mut FolderViewSettings),
    ) -> FolderViewUpdateScope {
        let key = normalize_folder_key(path);
        if key.is_empty() || self.is_using_global(path) {
            f(&mut self.global);
            self.global.clamp_in_place();
            FolderViewUpdateScope::Global(self.global)
        } else {
            let entry = self.per_folder.entry(key).or_insert(FolderViewEntry {
                use_global: false,
                settings: self.global,
                last_used_ms: now_ms,
            });
            f(&mut entry.settings);
            entry.settings.clamp_in_place();
            entry.last_used_ms = now_ms;
            let updated = entry.settings;
            self.prune(DEFAULT_MAX_FOLDER_ENTRIES);
            FolderViewUpdateScope::PerFolder(updated)
        }
    }

    /// Evict oldest entries by `last_used_ms` if the store exceeds `max_entries`.
    pub fn prune(&mut self, max_entries: usize) {
        if self.per_folder.len() <= max_entries {
            return;
        }
        let excess = self.per_folder.len() - max_entries;
        let mut by_age: Vec<(i64, String)> = self
            .per_folder
            .iter()
            .map(|(k, v)| (v.last_used_ms, k.clone()))
            .collect();
        by_age.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, key) in by_age.into_iter().take(excess) {
            self.per_folder.remove(&key);
        }
    }

    /// Load from a JSON file on disk. Returns `Default` if the file does not exist or fails to parse.
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(format!("read {}: {err}", path.display())),
        };
        let mut store: Self = serde_json::from_str(&content)
            .map_err(|err| format!("parse {}: {err}", path.display()))?;
        store.version = FOLDER_VIEWS_SCHEMA_VERSION;
        store.global.clamp_in_place();
        for entry in store.per_folder.values_mut() {
            entry.settings.clamp_in_place();
        }
        Ok(store)
    }

    /// Atomically write the store as pretty-printed JSON (`*.tmp` then rename).
    pub fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        let tmp_path = path.with_extension("json.tmp");
        std::fs::write(&tmp_path, json)?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_paths() {
        assert_eq!(normalize_folder_key(Path::new(r"C:\Users\Re\")), r"c:\users\re");
        assert_eq!(normalize_folder_key(Path::new(r"C:/Users/Re")), r"c:\users\re");
        assert_eq!(normalize_folder_key(Path::new(r"C:\")), r"c:\");
        assert_eq!(normalize_folder_key(Path::new(r"C:")), r"c:\");
        assert_eq!(
            normalize_folder_key(Path::new(r"\\?\C:\Users\Re\")),
            r"c:\users\re"
        );
        assert_eq!(
            normalize_folder_key(Path::new(r"\\?\UNC\Server\Share\Dir\")),
            r"\\server\share\dir"
        );
        assert_eq!(
            normalize_folder_key(Path::new("shell:RecycleBinFolder")),
            "shell:recyclebinfolder"
        );
    }

    #[test]
    fn global_vs_per_folder_preserves_bypassed_config() {
        let mut store = FolderViewsStore::default();
        let pics = Path::new(r"C:\Users\Re\Pictures");
        let docs = Path::new(r"C:\Users\Re\Documents");

        // Untouched folders use global.
        assert!(store.is_using_global(pics));
        assert_eq!(store.effective_for(pics), FolderViewSettings::default());

        // Updating while using global mutates global for all untouched folders.
        let scope = store.update_for_path(docs, 100, |s| {
            s.show_dotfiles = true;
            s.sort_field = SortField::Modified;
        });
        assert!(matches!(scope, FolderViewUpdateScope::Global(_)));
        assert!(store.effective_for(pics).show_dotfiles);
        assert_eq!(store.effective_for(pics).sort_field, SortField::Modified);

        // Uncheck "Use Global View Settings" on Pictures -> forks current global.
        let forked = store.set_use_global(pics, false, 200);
        assert!(!store.is_using_global(pics));
        assert_eq!(forked, store.global);

        // Customize Pictures only.
        let scope = store.update_for_path(pics, 250, |s| {
            s.view_mode = ViewMode::Pictures;
            s.show_extensions = false;
            s.show_hidden = true;
        });
        assert!(matches!(scope, FolderViewUpdateScope::PerFolder(_)));
        assert_eq!(store.effective_for(pics).view_mode, ViewMode::Pictures);
        assert!(!store.effective_for(pics).show_extensions);
        assert!(store.effective_for(pics).show_hidden);
        // Global / Documents unaffected.
        assert_eq!(store.effective_for(docs).view_mode, ViewMode::TreeDetails);
        assert!(store.effective_for(docs).show_extensions);

        // Re-check "Use Global View Settings" on Pictures -> bypasses (does NOT delete!) custom config.
        let reverted = store.set_use_global(pics, true, 300);
        assert!(store.is_using_global(pics));
        assert_eq!(reverted, store.global);
        assert_eq!(store.effective_for(pics).view_mode, ViewMode::TreeDetails);

        // Uncheck "Use Global View Settings" again -> restores saved Pictures config!
        let restored = store.set_use_global(pics, false, 400);
        assert!(!store.is_using_global(pics));
        assert_eq!(restored.view_mode, ViewMode::Pictures);
        assert!(!restored.show_extensions);
        assert!(restored.show_hidden);
    }

    #[test]
    fn prune_evicts_oldest_entries() {
        let mut store = FolderViewsStore::default();
        store.set_use_global(Path::new(r"C:\A"), false, 10);
        store.set_use_global(Path::new(r"C:\B"), false, 30);
        store.set_use_global(Path::new(r"C:\C"), false, 20);
        store.prune(2);
        assert_eq!(store.per_folder.len(), 2);
        assert!(!store.per_folder.contains_key(r"c:\a"));
        assert!(store.per_folder.contains_key(r"c:\b"));
        assert!(store.per_folder.contains_key(r"c:\c"));
    }

    #[test]
    fn save_and_load_roundtrip() {
        let mut store = FolderViewsStore::default();
        store.global.show_hidden = true;
        store.set_use_global(Path::new(r"C:\Photos"), false, 123);
        store.update_for_path(Path::new(r"C:\Photos"), 124, |s| {
            s.view_mode = ViewMode::Pictures;
            s.show_extensions = false;
        });
        store.set_use_global(Path::new(r"C:\Photos"), true, 125);

        let dir = std::env::temp_dir().join(format!(
            "fe_core_folder_views_test_{}",
            std::process::id()
        ));
        let file = dir.join("folder_views.json");
        store.save_to_path(&file).expect("save");
        let loaded = FolderViewsStore::load_from_path(&file).expect("load");
        assert_eq!(loaded, store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn icon_limits_do_not_clash_and_clamp() {
        assert!(ICONS_SIZE_MAX < LARGE_ICONS_SIZE_MIN);

        let mut settings = FolderViewSettings {
            icons_size: 999,
            icons_spacing: 0,
            large_icons_size: 10,
            large_icons_spacing: 999,
            small_icons_spacing: 999,
            ..Default::default()
        };
        settings.clamp_in_place();
        assert_eq!(settings.icons_size, ICONS_SIZE_MAX);
        assert_eq!(settings.icons_spacing, ICONS_SPACING_MIN);
        assert_eq!(settings.large_icons_size, LARGE_ICONS_SIZE_MIN);
        assert_eq!(settings.large_icons_spacing, LARGE_ICONS_SPACING_MAX);
        assert_eq!(settings.small_icons_spacing, SMALL_ICONS_SPACING_MAX);

        let defaults = FolderViewSettings::default();
        let small_icons = defaults.icon_grid_metrics(ViewMode::SmallIcons);
        assert_eq!(small_icons.icon_px, 16);
        assert_eq!(small_icons.tile_w, SMALL_ICONS_SPACING_DEFAULT as f32);
        assert_eq!(small_icons.min_gap, 8.0);
        assert_eq!(small_icons.tile_row_units, 6);

        let small = defaults.icon_grid_metrics(ViewMode::Icons);
        assert_eq!(small.icon_px, 64);
        assert_eq!(small.tile_w, 80.0);
        assert_eq!(small.min_gap, 0.0);
        assert_eq!(small.thumb_request_px, 64);

        let large = defaults.icon_grid_metrics(ViewMode::LargeIcons);
        assert_eq!(large.icon_px, 96);
        assert_eq!(large.tile_w, 108.0);
        assert_eq!(large.min_gap, 0.0);
        assert_eq!(large.thumb_request_px, 96);

        let tight = FolderViewSettings {
            icons_spacing: 0,
            large_icons_spacing: 0,
            ..Default::default()
        };
        for mode in [ViewMode::Icons, ViewMode::LargeIcons] {
            let m = tight.icon_grid_metrics(mode);
            assert!(
                (m.tile_row_units as f32 * 4.0) >= (m.icon_px as f32 + 46.0),
                "row height must not be smaller than tile height at spacing 0"
            );
        }
    }
}
