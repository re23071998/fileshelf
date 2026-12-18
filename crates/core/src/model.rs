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

    pub fn is_dotfile(&self) -> bool {
        self.name.starts_with('.')
    }

    /// Display name respecting localized folder labels and the "Show File Extensions" setting.
    /// Folders and dotfiles (e.g. `.gitignore`) always keep their full name.
    pub fn display_name(&self, show_extensions: bool) -> &str {
        if let Some(label) = self.label.as_deref() {
            return label;
        }
        if show_extensions || self.is_dir() || self.is_dotfile() {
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
    #[default]
    Details,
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
