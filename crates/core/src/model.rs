use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Windows `FILE_ATTRIBUTE_*` bitflags mirrored in pure Rust for `fe-core`.
pub mod attrs {
    pub const READONLY: u32 = 0x0000_0001;
    pub const HIDDEN: u32 = 0x0000_0002;
    pub const SYSTEM: u32 = 0x0000_0004;
    pub const DIRECTORY: u32 = 0x0000_0010;
    pub const ARCHIVE: u32 = 0x0000_0020;
    pub const REPARSE_POINT: u32 = 0x0000_0400;
    pub const COMPRESSED: u32 = 0x0000_0800;
    pub const OFFLINE: u32 = 0x0000_1000;
    pub const ENCRYPTED: u32 = 0x0000_4000;
    pub const RECALL_ON_OPEN: u32 = 0x0004_0000;
    pub const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
}

/// Convert a Windows `FILETIME` (100ns ticks since 1601-01-01) into Unix milliseconds.
pub fn filetime_to_unix_ms(low: u32, high: u32) -> i64 {
    const WINDOWS_TO_UNIX_SECS: i64 = 11_644_473_600;
    let ticks = ((high as u64) << 32) | (low as u64);
    if ticks == 0 {
        return 0;
    }
    let ms_since_1601 = (ticks / 10_000) as i64;
    ms_since_1601 - WINDOWS_TO_UNIX_SECS * 1000
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum EntryKind {
    Directory,
    File,
    Symlink,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    name: Arc<str>,
    label: Option<Arc<str>>,
    path: PathBuf,
    kind: EntryKind,
    size_bytes: Option<u64>,
    modified_ms: i64,
    created_ms: i64,
    #[serde(default)]
    accessed_ms: i64,
    modified_label: Arc<str>,
    extension: Option<Arc<str>>,
    attrs: u32,
    is_link: bool,
    is_cloud: bool,
}

impl FileEntry {
    pub fn new(name: impl Into<String>, path: PathBuf, kind: EntryKind) -> Self {
        let name: Arc<str> = Arc::from(name.into());
        let extension = if kind == EntryKind::File {
            path.extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| Arc::from(ext.to_ascii_lowercase()))
        } else {
            None
        };
        Self {
            name,
            label: None,
            path,
            kind,
            size_bytes: None,
            modified_ms: 0,
            created_ms: 0,
            accessed_ms: 0,
            modified_label: Arc::from(""),
            extension,
            attrs: if kind == EntryKind::Directory {
                attrs::DIRECTORY
            } else {
                0
            },
            is_link: kind == EntryKind::Symlink,
            is_cloud: false,
        }
    }

    pub fn size_bytes(mut self, size_bytes: Option<u64>) -> Self {
        self.size_bytes = size_bytes;
        self
    }

    pub fn modified_ms_set(mut self, modified_ms: i64) -> Self {
        self.modified_ms = modified_ms;
        self
    }

    pub fn created_ms_set(mut self, created_ms: i64) -> Self {
        self.created_ms = created_ms;
        self
    }

    pub fn accessed_ms_set(mut self, accessed_ms: i64) -> Self {
        self.accessed_ms = accessed_ms;
        self
    }

    pub fn modified_label(mut self, modified_label: impl Into<String>) -> Self {
        self.modified_label = Arc::from(modified_label.into());
        self
    }

    pub fn attrs_set(mut self, attrs_bits: u32) -> Self {
        self.attrs = attrs_bits;
        self
    }

    pub fn is_link_set(mut self, is_link: bool) -> Self {
        self.is_link = is_link;
        self
    }

    pub fn is_cloud_set(mut self, is_cloud: bool) -> Self {
        self.is_cloud = is_cloud;
        self
    }

    pub fn label_set(mut self, label: Option<Arc<str>>) -> Self {
        self.label = label;
        self
    }

    pub fn set_label(&mut self, label: Option<Arc<str>>) {
        self.label = label;
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Localized display name when present (e.g. from `desktop.ini`), otherwise `name()`.
    pub fn shown_name(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.name)
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Directory
    }

    pub fn size_bytes_value(&self) -> Option<u64> {
        self.size_bytes
    }

    pub fn modified_ms(&self) -> i64 {
        self.modified_ms
    }

    pub fn created_ms(&self) -> i64 {
        self.created_ms
    }

    pub fn accessed_ms(&self) -> i64 {
        self.accessed_ms
    }

    pub fn modified_label_value(&self) -> &str {
        &self.modified_label
    }

    pub fn extension(&self) -> Option<&str> {
        self.extension.as_deref()
    }

    pub fn attrs_value(&self) -> u32 {
        self.attrs
    }

    pub fn is_hidden(&self) -> bool {
        (self.attrs & attrs::HIDDEN) != 0
    }

    pub fn is_system(&self) -> bool {
        (self.attrs & attrs::SYSTEM) != 0
    }

    /// Protected operating system ("super-hidden") files have both `HIDDEN` and `SYSTEM`
    /// attributes set (e.g. `desktop.ini`, `Thumbs.db`, `$RECYCLE.BIN`, `pagefile.sys`,
    /// `System Volume Information`, `NTUSER.DAT`, legacy profile junctions).
    pub fn is_protected_system(&self) -> bool {
        self.is_hidden() && self.is_system()
    }

    pub fn is_dotfile(&self) -> bool {
        self.name.starts_with('.')
    }

    /// Whether this entry is a Windows `.lnk` shortcut file (case-insensitive).
    pub fn is_shortcut(&self) -> bool {
        !self.is_dir()
            && (self.extension.as_deref() == Some("lnk")
                || self
                    .path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")))
    }

    /// Display name respecting localized folder labels and the "Show File Extensions" setting.
    /// Folders and dotfiles (e.g. `.gitignore`) always keep their full name; `.lnk` shortcuts
    /// always hide their extension even when `show_extensions` is enabled.
    pub fn display_name(&self, show_extensions: bool) -> &str {
        if let Some(label) = self.label.as_deref() {
            return label;
        }
        if self.is_dir() || self.is_dotfile() {
            return &self.name;
        }
        if show_extensions && !self.is_shortcut() {
            return &self.name;
        }
        match self.name.rfind('.') {
            Some(dot) if dot > 0 => &self.name[..dot],
            _ => &self.name,
        }
    }

    pub fn is_link(&self) -> bool {
        self.is_link
    }

    pub fn is_cloud_placeholder(&self) -> bool {
        self.is_cloud
            || (self.attrs
                & (attrs::OFFLINE | attrs::RECALL_ON_OPEN | attrs::RECALL_ON_DATA_ACCESS))
                != 0
    }

    pub fn type_label(&self) -> String {
        if self.is_link {
            return if self.is_dir() {
                "Folder Link".to_string()
            } else {
                "Shortcut".to_string()
            };
        }
        match self.kind {
            EntryKind::Directory => "File folder".to_string(),
            EntryKind::Symlink => "Shortcut".to_string(),
            EntryKind::File => match &self.extension {
                Some(ext) if !ext.is_empty() => format!("{} File", ext.to_ascii_uppercase()),
                _ => "File".to_string(),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum DriveKind {
    #[default]
    Fixed,
    Removable,
    Network,
    Optical,
    RamDisk,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DriveInfo {
    root: PathBuf,
    label: String,
    kind: DriveKind,
    fs_name: String,
    total_bytes: u64,
    free_bytes: u64,
    no_media: bool,
}

impl DriveInfo {
    pub fn new(root: PathBuf, label: impl Into<String>, total_bytes: u64, free_bytes: u64) -> Self {
        Self {
            root,
            label: label.into(),
            kind: DriveKind::Fixed,
            fs_name: String::new(),
            total_bytes,
            free_bytes,
            no_media: false,
        }
    }

    pub fn kind_set(mut self, kind: DriveKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn fs_name_set(mut self, fs_name: impl Into<String>) -> Self {
        self.fs_name = fs_name.into();
        self
    }

    pub fn no_media_set(mut self, no_media: bool) -> Self {
        self.no_media = no_media;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn kind(&self) -> DriveKind {
        self.kind
    }

    pub fn fs_name(&self) -> &str {
        &self.fs_name
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn free_bytes(&self) -> u64 {
        self.free_bytes
    }

    pub fn no_media(&self) -> bool {
        self.no_media
    }

    pub fn display_name(&self) -> String {
        let drive = self
            .root
            .to_string_lossy()
            .trim_end_matches('\\')
            .to_string();
        if !self.label.is_empty() {
            return format!("{} ({drive})", self.label);
        }
        let fallback = match self.kind {
            DriveKind::Fixed => "Local Disk",
            DriveKind::Removable => "Removable Disk",
            DriveKind::Network => "Network Drive",
            DriveKind::Optical => "Optical Drive",
            DriveKind::RamDisk => "RAM Disk",
            DriveKind::Unknown => "Drive",
        };
        format!("{fallback} ({drive})")
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuickAccessItem {
    name: String,
    path: PathBuf,
}

impl QuickAccessItem {
    pub fn new(name: impl Into<String>, path: PathBuf) -> Self {
        Self {
            name: name.into(),
            path,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum ViewMode {
    Pictures,
    LargeIcons,
    Icons,
    SmallIcons,
    Details,
    #[default]
    TreeDetails,
    Columns,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum SortField {
    #[default]
    Name,
    Modified,
    Created,
    Type,
    Size,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

impl SortOrder {
    pub fn toggled(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum VirtualLocation {
    Home,
    QuickAccess,
    Favorites,
    Recent,
    Frequent,
    RecycleBin,
    SearchResults,
}

impl VirtualLocation {
    pub fn from_path(path: &Path) -> Option<Self> {
        let s = path.to_str()?;
        if s == "shell:SearchResults" || s.starts_with("shell:SearchResults?") {
            return Some(Self::SearchResults);
        }
        match s {
            "shell:Home" => Some(Self::Home),
            "shell:QuickAccess" => Some(Self::QuickAccess),
            "shell:Favorites" => Some(Self::Favorites),
            "shell:Recent" => Some(Self::Recent),
            "shell:Frequent" => Some(Self::Frequent),
            "shell:RecycleBinFolder" => Some(Self::RecycleBin),
            _ => None,
        }
    }

    pub fn path(self) -> PathBuf {
        match self {
            Self::Home => PathBuf::from("shell:Home"),
            Self::QuickAccess => PathBuf::from("shell:QuickAccess"),
            Self::Favorites => PathBuf::from("shell:Favorites"),
            Self::Recent => PathBuf::from("shell:Recent"),
            Self::Frequent => PathBuf::from("shell:Frequent"),
            Self::RecycleBin => PathBuf::from("shell:RecycleBinFolder"),
            Self::SearchResults => PathBuf::from("shell:SearchResults"),
        }
    }

    pub fn search_results_path(id: u64, query: &str) -> PathBuf {
        let clean_query: String = query
            .chars()
            .map(|c| match c {
                '\r' | '\n' | '\0' => ' ',
                other => other,
            })
            .collect();
        PathBuf::from(format!(
            "shell:SearchResults?id={id}&q={}",
            clean_query.trim()
        ))
    }

    pub fn search_query(path: &Path) -> Option<&str> {
        let s = path.to_str()?;
        let rest = s.strip_prefix("shell:SearchResults?")?;
        let (_, q) = rest.split_once("&q=")?;
        let q = q.trim();
        if q.is_empty() { None } else { Some(q) }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::QuickAccess => "Quick Access",
            Self::Favorites => "Favorites",
            Self::Recent => "Recent",
            Self::Frequent => "Frequent",
            Self::RecycleBin => "Recycle Bin",
            Self::SearchResults => "Search Results",
        }
    }

    /// True for virtual views that are always ordered by Date Accessed (newest first)
    /// with manual sorting disabled.
    pub fn is_accessed_sorted(self) -> bool {
        matches!(self, Self::Recent | Self::Frequent)
    }

    /// True for virtual views whose item order is fixed (left-panel order for Quick Access,
    /// Date Accessed for Recent/Frequent) with manual sorting disabled.
    pub fn is_sort_locked(self) -> bool {
        matches!(self, Self::QuickAccess | Self::Recent | Self::Frequent)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct HomeWidgetId(pub u64);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum HomeWidgetSource {
    QuickAccess,
    ThisPc,
    Favorites,
    Recent,
    Frequent,
    Folder(PathBuf),
}

impl HomeWidgetSource {
    pub fn title(&self) -> String {
        match self {
            Self::QuickAccess => "Quick Access".to_string(),
            Self::ThisPc => "This PC".to_string(),
            Self::Favorites => "Favorites".to_string(),
            Self::Recent => "Recent".to_string(),
            Self::Frequent => "Frequent".to_string(),
            Self::Folder(path) => path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| path.to_string_lossy().to_string()),
        }
    }

    pub fn open_path(&self) -> Option<PathBuf> {
        match self {
            Self::QuickAccess | Self::ThisPc => None,
            Self::Favorites => Some(VirtualLocation::Favorites.path()),
            Self::Recent => Some(VirtualLocation::Recent.path()),
            Self::Frequent => Some(VirtualLocation::Frequent.path()),
            Self::Folder(path) => Some(path.clone()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum HomeViewMode {
    #[default]
    Details,
    SmallIcons,
    Icons,
    LargeIcons,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HomeWidget {
    pub id: HomeWidgetId,
    pub source: HomeWidgetSource,
    pub col_span: u8,
    pub row_span: u8,
    pub view_mode: HomeViewMode,
    pub sort_field: SortField,
    pub sort_order: SortOrder,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlacedHomeWidget {
    pub id: HomeWidgetId,
    pub index: usize,
    pub col: usize,
    pub row: usize,
    pub col_span: usize,
    pub row_span: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HomeLayout {
    next_id: u64,
    widgets: Vec<HomeWidget>,
}

impl Default for HomeLayout {
    fn default() -> Self {
        Self {
            next_id: 5,
            widgets: vec![
                HomeWidget {
                    id: HomeWidgetId(1),
                    source: HomeWidgetSource::QuickAccess,
                    col_span: 2,
                    row_span: 2,
                    view_mode: HomeViewMode::Icons,
                    sort_field: SortField::Name,
                    sort_order: SortOrder::Asc,
                },
                HomeWidget {
                    id: HomeWidgetId(2),
                    source: HomeWidgetSource::ThisPc,
                    col_span: 2,
                    row_span: 2,
                    view_mode: HomeViewMode::Details,
                    sort_field: SortField::Name,
                    sort_order: SortOrder::Asc,
                },
                HomeWidget {
                    id: HomeWidgetId(3),
                    source: HomeWidgetSource::Favorites,
                    col_span: 2,
                    row_span: 2,
                    view_mode: HomeViewMode::Details,
                    sort_field: SortField::Modified,
                    sort_order: SortOrder::Desc,
                },
                HomeWidget {
                    id: HomeWidgetId(4),
                    source: HomeWidgetSource::Recent,
                    col_span: 2,
                    row_span: 2,
                    view_mode: HomeViewMode::Details,
                    sort_field: SortField::Modified,
                    sort_order: SortOrder::Desc,
                },
            ],
        }
    }
}

impl HomeLayout {
    pub fn widgets(&self) -> &[HomeWidget] {
        &self.widgets
    }

    pub fn widget(&self, id: HomeWidgetId) -> Option<&HomeWidget> {
        self.widgets.iter().find(|w| w.id == id)
    }

    pub fn widget_mut(&mut self, id: HomeWidgetId) -> Option<&mut HomeWidget> {
        self.widgets.iter_mut().find(|w| w.id == id)
    }

    pub fn add_widget(&mut self, source: HomeWidgetSource) -> HomeWidgetId {
        let id = HomeWidgetId(self.next_id);
        self.next_id += 1;
        let view_mode = match source {
            HomeWidgetSource::QuickAccess => HomeViewMode::Icons,
            _ => HomeViewMode::Details,
        };
        let (sort_field, sort_order) = match source {
            HomeWidgetSource::Recent | HomeWidgetSource::Favorites => {
                (SortField::Modified, SortOrder::Desc)
            }
            _ => (SortField::Name, SortOrder::Asc),
        };
        self.widgets.push(HomeWidget {
            id,
            source,
            col_span: 2,
            row_span: 2,
            view_mode,
            sort_field,
            sort_order,
        });
        id
    }

    pub fn remove_widget(&mut self, id: HomeWidgetId) -> bool {
        let before = self.widgets.len();
        self.widgets.retain(|w| w.id != id);
        self.widgets.len() != before
    }

    pub fn reorder_widget(&mut self, from_id: HomeWidgetId, to_id: HomeWidgetId) -> bool {
        if from_id == to_id {
            return false;
        }
        let Some(from_ix) = self.widgets.iter().position(|w| w.id == from_id) else {
            return false;
        };
        let Some(to_ix) = self.widgets.iter().position(|w| w.id == to_id) else {
            return false;
        };
        let widget = self.widgets.remove(from_ix);
        self.widgets.insert(to_ix, widget);
        true
    }

    pub fn resize_widget(&mut self, id: HomeWidgetId, col_span: u8, row_span: u8) -> bool {
        let Some(w) = self.widget_mut(id) else {
            return false;
        };
        let new_c = col_span.clamp(1, 4);
        let new_r = row_span.clamp(1, 4);
        if w.col_span == new_c && w.row_span == new_r {
            return false;
        }
        w.col_span = new_c;
        w.row_span = new_r;
        true
    }

    /// Pack widgets into a responsive `cols`-column bento grid, returning each widget's
    /// grid coordinates and the total number of occupied rows.
    pub fn pack(&self, cols: usize) -> (Vec<PlacedHomeWidget>, usize) {
        let cols = cols.max(1);
        let mut occupied: Vec<Vec<bool>> = Vec::new();
        let mut placed = Vec::with_capacity(self.widgets.len());

        for (index, widget) in self.widgets.iter().enumerate() {
            let w = (widget.col_span as usize).clamp(1, cols);
            let h = (widget.row_span as usize).clamp(1, 4);

            let mut row = 0usize;
            let found = 'search: loop {
                while occupied.len() < row + h {
                    occupied.push(vec![false; cols]);
                }
                for col in 0..=(cols - w) {
                    let mut fits = true;
                    'check: for r in row..(row + h) {
                        for c in col..(col + w) {
                            if occupied[r][c] {
                                fits = false;
                                break 'check;
                            }
                        }
                    }
                    if fits {
                        break 'search (row, col);
                    }
                }
                row += 1;
            };

            let (r0, c0) = found;
            for r in r0..(r0 + h) {
                for c in c0..(c0 + w) {
                    occupied[r][c] = true;
                }
            }
            placed.push(PlacedHomeWidget {
                id: widget.id,
                index,
                col: c0,
                row: r0,
                col_span: w,
                row_span: h,
            });
        }

        (placed, occupied.len())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BreadcrumbSegment {
    label: String,
    path: PathBuf,
}

impl BreadcrumbSegment {
    pub fn new(label: impl Into<String>, path: PathBuf) -> Self {
        Self {
            label: label.into(),
            path,
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Split a Windows filesystem path into clickable breadcrumb segments.
pub fn breadcrumb_segments(path: &Path) -> Vec<BreadcrumbSegment> {
    if let Some(virt) = VirtualLocation::from_path(path) {
        return vec![BreadcrumbSegment::new(virt.label(), virt.path())];
    }
    let mut segments = Vec::new();
    let mut current = PathBuf::new();

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                let raw = prefix.as_os_str().to_string_lossy().to_string();
                current.push(prefix.as_os_str());
                current.push(std::path::MAIN_SEPARATOR_STR);
                segments.push(BreadcrumbSegment::new(raw, current.clone()));
            }
            Component::RootDir => {
                if current.as_os_str().is_empty() {
                    current.push(std::path::MAIN_SEPARATOR_STR);
                    segments.push(BreadcrumbSegment::new("\\", current.clone()));
                }
            }
            Component::Normal(part) => {
                let label = part.to_string_lossy().to_string();
                current.push(part);
                segments.push(BreadcrumbSegment::new(label, current.clone()));
            }
            Component::CurDir | Component::ParentDir => {}
        }
    }

    segments
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit_ix = 0;
    while value >= 1024.0 && unit_ix + 1 < UNITS.len() {
        value /= 1024.0;
        unit_ix += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit_ix])
    } else if value >= 10.0 {
        format!("{value:.1} {}", UNITS[unit_ix])
    } else {
        format!("{value:.2} {}", UNITS[unit_ix])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_always_hides_lnk_extension() {
        let lnk = FileEntry::new("Fileshelf.lnk", PathBuf::from(r"C:\Desktop\Fileshelf.lnk"), EntryKind::File);
        assert!(lnk.is_shortcut());
        assert_eq!(lnk.display_name(true), "Fileshelf");
        assert_eq!(lnk.display_name(false), "Fileshelf");

        let upper = FileEntry::new("Notes.LNK", PathBuf::from(r"C:\Desktop\Notes.LNK"), EntryKind::File);
        assert!(upper.is_shortcut());
        assert_eq!(upper.display_name(true), "Notes");

        let txt = FileEntry::new("readme.txt", PathBuf::from(r"C:\Desktop\readme.txt"), EntryKind::File);
        assert!(!txt.is_shortcut());
        assert_eq!(txt.display_name(true), "readme.txt");
        assert_eq!(txt.display_name(false), "readme");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_byte_sizes() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.00 KB");
        assert_eq!(format_bytes(15 * 1024 * 1024), "15.0 MB");
    }

    #[test]
    fn splits_windows_breadcrumbs() {
        let segs = breadcrumb_segments(Path::new(r"C:\Users\re\Documents"));
        let labels: Vec<&str> = segs.iter().map(|s| s.label()).collect();
        assert_eq!(labels, vec!["C:", "Users", "re", "Documents"]);
        assert_eq!(segs[0].path(), Path::new(r"C:\"));
        assert_eq!(segs[3].path(), Path::new(r"C:\Users\re\Documents"));
    }

    #[test]
    fn converts_windows_filetime() {
        // 1970-01-01T00:00:00Z = 11644473600 * 10_000_000 ticks
        let epoch_ticks: u64 = 116_444_736_000_000_000;
        let low = (epoch_ticks & 0xFFFF_FFFF) as u32;
        let high = (epoch_ticks >> 32) as u32;
        assert_eq!(filetime_to_unix_ms(low, high), 0);
    }

    #[test]
    fn home_layout_packs_bento_grid_without_overlap() {
        let mut layout = HomeLayout::default();
        let (placed, rows) = layout.pack(4);
        assert_eq!(placed.len(), 4);
        assert_eq!(rows, 4);
        assert_eq!((placed[0].col, placed[0].row), (0, 0));
        assert_eq!((placed[1].col, placed[1].row), (2, 0));
        assert_eq!((placed[2].col, placed[2].row), (0, 2));
        assert_eq!((placed[3].col, placed[3].row), (2, 2));

        // Resize first widget to 2x1 and second to 2x2 -> third (2x2) slides into row 1, col 0
        layout.resize_widget(HomeWidgetId(1), 2, 1);
        let (placed2, _) = layout.pack(4);
        assert_eq!((placed2[2].col, placed2[2].row), (0, 1));
    }

    #[test]
    fn display_name_hides_only_file_extensions() {
        let file = FileEntry::new("notes.txt", PathBuf::from(r"C:\notes.txt"), EntryKind::File);
        assert_eq!(file.display_name(true), "notes.txt");
        assert_eq!(file.display_name(false), "notes");

        let dotfile = FileEntry::new(".gitignore", PathBuf::from(r"C:\.gitignore"), EntryKind::File);
        assert_eq!(dotfile.display_name(false), ".gitignore");

        let dir = FileEntry::new("app.v2", PathBuf::from(r"C:\app.v2"), EntryKind::Directory);
        assert_eq!(dir.display_name(false), "app.v2");
    }
}
