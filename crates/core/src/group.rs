use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{FileEntry, SortOrder, natural_cmp};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum GroupBy {
    #[default]
    None,
    Name,
    Modified,
    Type,
    Size,
    Created,
}

#[derive(Clone, Debug)]
pub enum DisplayRow {
    GroupHeader {
        key: String,
        label: String,
        count: usize,
        collapsed: bool,
    },
    Entry {
        entry: FileEntry,
        depth: usize,
    },
}

const MS_PER_DAY: i64 = 86_400_000;

fn name_bucket(name: &str) -> (u8, &'static str) {
    let Some(ch) = name.chars().next() else {
        return (4, "Other");
    };
    if ch.is_ascii_digit() {
        return (0, "0-9");
    }
    match ch.to_ascii_uppercase() {
        'A'..='H' => (1, "A-H"),
        'I'..='P' => (2, "I-P"),
        'Q'..='Z' => (3, "Q-Z"),
        _ => (4, "Other"),
    }
}

fn size_bucket(entry: &FileEntry) -> (u8, &'static str) {
    let Some(bytes) = entry.size_bytes_value() else {
        return (0, "Unspecified");
    };
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;

    if bytes == 0 {
        (1, "Empty (0 KB)")
    } else if bytes <= 16 * KB {
        (2, "Tiny (0 - 16 KB)")
    } else if bytes <= MB {
        (3, "Small (16 KB - 1 MB)")
    } else if bytes <= 128 * MB {
        (4, "Medium (1 - 128 MB)")
    } else if bytes <= GB {
        (5, "Large (128 MB - 1 GB)")
    } else if bytes <= 4 * GB {
        (6, "Huge (1 - 4 GB)")
    } else {
        (7, "Gigantic (> 4 GB)")
    }
}

fn date_bucket(ts_ms: i64, now_ms: i64) -> (u8, &'static str) {
    if ts_ms <= 0 {
        return (7, "Unspecified");
    }
    let today_start = now_ms - now_ms.rem_euclid(MS_PER_DAY);
    let age_days = (today_start - ts_ms).div_euclid(MS_PER_DAY);

    if ts_ms >= today_start {
        (0, "Today")
    } else if age_days < 1 {
        (1, "Yesterday")
    } else if age_days < 7 {
        (2, "Earlier this week")
    } else if age_days < 14 {
        (3, "Last week")
    } else if age_days < 31 {
        (4, "Earlier this month")
    } else if age_days < 365 {
        (5, "Earlier this year")
    } else {
        (6, "A long time ago")
    }
}

/// Build the flattened virtualized display list (with optional collapsible group headers)
/// from already-sorted entries.
pub fn build_display_rows(
    entries: &[FileEntry],
    group_by: GroupBy,
    order: SortOrder,
    now_ms: i64,
    collapsed_groups: &HashSet<String>,
) -> Vec<DisplayRow> {
    if group_by == GroupBy::None {
        return entries
            .iter()
            .cloned()
            .map(|entry| DisplayRow::Entry { entry, depth: 0 })
            .collect();
    }

    if group_by == GroupBy::Type {
        let mut by_type: BTreeMap<String, Vec<FileEntry>> = BTreeMap::new();
        for entry in entries {
            by_type
                .entry(entry.type_label())
                .or_default()
                .push(entry.clone());
        }
        let mut groups: Vec<(String, Vec<FileEntry>)> = by_type.into_iter().collect();
        groups.sort_by(|a, b| {
            let ord = natural_cmp(&a.0, &b.0);
            match order {
                SortOrder::Asc => ord,
                SortOrder::Desc => ord.reverse(),
            }
        });
        return flatten_groups(groups, collapsed_groups);
    }

    let mut buckets: BTreeMap<u8, (String, Vec<FileEntry>)> = BTreeMap::new();
    for entry in entries {
        let (rank, label) = match group_by {
            GroupBy::Name => name_bucket(entry.name()),
            GroupBy::Size => size_bucket(entry),
            GroupBy::Modified => date_bucket(entry.modified_ms(), now_ms),
            GroupBy::Created => date_bucket(entry.created_ms(), now_ms),
            GroupBy::None | GroupBy::Type => unreachable!(),
        };
        buckets
            .entry(rank)
            .or_insert_with(|| (label.to_string(), Vec::new()))
            .1
            .push(entry.clone());
    }

    let mut ordered: Vec<(String, Vec<FileEntry>)> = buckets.into_values().collect();
    if order == SortOrder::Desc {
        ordered.reverse();
    }
    flatten_groups(ordered, collapsed_groups)
}

fn flatten_groups(
    groups: Vec<(String, Vec<FileEntry>)>,
    collapsed_groups: &HashSet<String>,
) -> Vec<DisplayRow> {
    let mut rows = Vec::new();
    for (label, items) in groups {
        let count = items.len();
        let collapsed = collapsed_groups.contains(&label);
        rows.push(DisplayRow::GroupHeader {
            key: label.clone(),
            label,
            count,
            collapsed,
        });
        if !collapsed {
            rows.extend(
                items
                    .into_iter()
                    .map(|entry| DisplayRow::Entry { entry, depth: 0 }),
            );
        }
    }
    rows
}

/// Splice expanded subfolder children recursively underneath each directory entry
/// for `ViewMode::TreeDetails`.
pub fn expand_tree_rows(
    base_rows: Vec<DisplayRow>,
    expanded_dirs: &HashSet<std::path::PathBuf>,
    children_map: &std::collections::HashMap<std::path::PathBuf, Vec<FileEntry>>,
) -> Vec<DisplayRow> {
    if expanded_dirs.is_empty() {
        return base_rows;
    }

    fn push_children(
        dir: &std::path::Path,
        depth: usize,
        expanded_dirs: &HashSet<std::path::PathBuf>,
        children_map: &std::collections::HashMap<std::path::PathBuf, Vec<FileEntry>>,
        out: &mut Vec<DisplayRow>,
    ) {
        if depth > 16 {
            return;
        }
        let Some(children) = children_map.get(dir) else {
            return;
        };
        for child in children {
            let child_path = child.path().to_path_buf();
            let is_dir = child.is_dir();
            out.push(DisplayRow::Entry {
                entry: child.clone(),
                depth,
            });
            if is_dir && expanded_dirs.contains(&child_path) {
                push_children(&child_path, depth + 1, expanded_dirs, children_map, out);
            }
        }
    }

    let mut out = Vec::with_capacity(base_rows.len());
    for row in base_rows {
        match row {
            DisplayRow::GroupHeader { .. } => out.push(row),
            DisplayRow::Entry { entry, depth } => {
                let path = entry.path().to_path_buf();
                let is_dir = entry.is_dir();
                out.push(DisplayRow::Entry { entry, depth });
                if is_dir && expanded_dirs.contains(&path) {
                    push_children(&path, depth + 1, expanded_dirs, children_map, &mut out);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EntryKind;
    use std::path::PathBuf;

    #[test]
    fn groups_entries_by_name_buckets_and_collapses() {
        let entries = vec![
            FileEntry::new("100.txt", PathBuf::from(r"C:\100.txt"), EntryKind::File),
            FileEntry::new("alpha.txt", PathBuf::from(r"C:\alpha.txt"), EntryKind::File),
            FileEntry::new("zebra.txt", PathBuf::from(r"C:\zebra.txt"), EntryKind::File),
        ];

        let mut collapsed = HashSet::new();
        collapsed.insert("A-H".to_string());

        let rows = build_display_rows(&entries, GroupBy::Name, SortOrder::Asc, 0, &collapsed);
        let labels: Vec<String> = rows
            .iter()
            .map(|r| match r {
                DisplayRow::GroupHeader { label, count, .. } => format!("H:{label}({count})"),
                DisplayRow::Entry { entry, .. } => format!("E:{}", entry.name()),
            })
            .collect();

        assert_eq!(
            labels,
            vec![
                "H:0-9(1)",
                "E:100.txt",
                "H:A-H(1)",
                "H:Q-Z(1)",
                "E:zebra.txt"
            ]
        );
    }

    #[test]
    fn groups_entries_by_size_buckets() {
        let entries = vec![
            FileEntry::new("dir", PathBuf::from(r"C:\dir"), EntryKind::Directory),
            FileEntry::new("empty.txt", PathBuf::from(r"C:\empty.txt"), EntryKind::File)
                .size_bytes(Some(0)),
            FileEntry::new("big.bin", PathBuf::from(r"C:\big.bin"), EntryKind::File)
                .size_bytes(Some(50 * 1024 * 1024)),
        ];

        let rows = build_display_rows(&entries, GroupBy::Size, SortOrder::Asc, 0, &HashSet::new());
        let headers: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                DisplayRow::GroupHeader { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();

        assert_eq!(
            headers,
            vec!["Unspecified", "Empty (0 KB)", "Medium (1 - 128 MB)"]
        );
    }
}
