//! Justified-row layout for Pictures view mode.
//!
//! Photos and videos fill each row edge-to-edge at their true aspect ratio (no cropping),
//! quantized to `UNIT` px slices so GPUI's `uniform_list` can virtualize arbitrarily large
//! folders. Non-media items (folders, documents) appear below each group as compact tiles.

use std::path::{Path, PathBuf};

use fe_core::FileEntry;

pub const UNIT: f32 = 4.0;
pub const GAP: f32 = 4.0;
pub const TARGET_ROW_H: f32 = 180.0;
pub const HEADER_UNITS: usize = 9;
pub const OTHER_W: f32 = 96.0;
pub const OTHER_PITCH: f32 = 104.0; // 26 * UNIT

#[derive(Debug, Clone, PartialEq)]
pub struct JustifiedRow {
    pub start: usize,
    pub end: usize,
    pub height: f32,
}

/// Pack items with given aspect ratios (`width / height`) into rows that fill `width`,
/// picking the row break whose scaled height is closest (in log-ratio) to `target_h`.
/// The final row is kept at `target_h` rather than stretched.
pub fn justify_rows(aspects: &[f32], width: f32, target_h: f32, gap: f32) -> Vec<JustifiedRow> {
    let n = aspects.len();
    let clamp_a = |i: usize| aspects[i].clamp(0.25, 6.0);
    let mut rows = Vec::new();
    if n == 0 || target_h <= 0.0 {
        return rows;
    }
    if width <= 0.0 {
        return (0..n)
            .map(|i| JustifiedRow {
                start: i,
                end: i + 1,
                height: target_h,
            })
            .collect();
    }

    let mut start = 0;
    while start < n {
        let mut sum = 0.0;
        let mut j = start;
        loop {
            sum += clamp_a(j);
            let count = (j - start + 1) as f32;
            let natural = sum * target_h + gap * (count - 1.0);
            if natural >= width {
                let with_h = (width - gap * (count - 1.0)).max(1.0) / sum;
                if count > 1.0 {
                    let less = sum - clamp_a(j);
                    let without_h = (width - gap * (count - 2.0)).max(1.0) / less;
                    if (without_h / target_h).ln().abs() < (with_h / target_h).ln().abs() {
                        rows.push(JustifiedRow {
                            start,
                            end: j,
                            height: without_h,
                        });
                        start = j;
                        break;
                    }
                }
                rows.push(JustifiedRow {
                    start,
                    end: j + 1,
                    height: with_h,
                });
                start = j + 1;
                break;
            }
            j += 1;
            if j == n {
                rows.push(JustifiedRow {
                    start,
                    end: n,
                    height: target_h,
                });
                start = n;
                break;
            }
        }
    }
    rows
}

pub struct PhotoSection {
    pub header: Option<(String, String, usize, bool)>,
    pub items: Vec<FileEntry>,
}

pub enum PhotoLineKind {
    Header {
        key: String,
        label: String,
        count: usize,
        collapsed: bool,
    },
    /// `(entry, x, width)` of each picture/video tile, drawn `height` tall.
    Pics {
        items: Vec<(FileEntry, f32, f32)>,
        height: f32,
    },
    /// `(entry, x)` of each non-media tile (folders, documents).
    Others {
        items: Vec<(FileEntry, f32)>,
    },
}

pub struct PhotoLine {
    pub kind: PhotoLineKind,
    pub first: usize,
    pub units: usize,
}

pub struct PhotoLayout {
    pub lines: Vec<PhotoLine>,
    pub total_units: usize,
}

impl PhotoLayout {
    pub fn build(
        sections: Vec<PhotoSection>,
        width: f32,
        target_h: f32,
        is_media: impl Fn(&FileEntry) -> bool,
        aspect_of: impl Fn(&FileEntry) -> f32,
    ) -> Self {
        let mut lines = Vec::new();
        let mut total_units = 0usize;

        for section in sections {
            if let Some((key, label, count, collapsed)) = section.header {
                lines.push(PhotoLine {
                    kind: PhotoLineKind::Header {
                        key,
                        label,
                        count,
                        collapsed,
                    },
                    first: total_units,
                    units: HEADER_UNITS,
                });
                total_units += HEADER_UNITS;
            }

            let mut pics = Vec::new();
            let mut others = Vec::new();
            for entry in section.items {
                if !entry.is_dir() && is_media(&entry) {
                    pics.push(entry);
                } else {
                    others.push(entry);
                }
            }

            let aspects: Vec<f32> = pics.iter().map(&aspect_of).collect();
            for row in justify_rows(&aspects, width, target_h, GAP) {
                let units = (((row.height + GAP) / UNIT).round() as usize).max(6);
                let height = units as f32 * UNIT - GAP;
                let mut x = 0.0;
                let mut items = Vec::with_capacity(row.end - row.start);
                for i in row.start..row.end {
                    let w = aspects[i].clamp(0.25, 6.0) * row.height;
                    items.push((pics[i].clone(), x, w));
                    x += w + GAP;
                }
                lines.push(PhotoLine {
                    kind: PhotoLineKind::Pics { items, height },
                    first: total_units,
                    units,
                });
                total_units += units;
            }

            let per_row = (((width + GAP) / (OTHER_W + GAP)).floor() as usize).max(1);
            let other_units = (OTHER_PITCH / UNIT).round() as usize;
            for chunk in others.chunks(per_row) {
                let items = chunk
                    .iter()
                    .enumerate()
                    .map(|(k, entry)| (entry.clone(), k as f32 * (OTHER_W + GAP)))
                    .collect();
                lines.push(PhotoLine {
                    kind: PhotoLineKind::Others { items },
                    first: total_units,
                    units: other_units,
                });
                total_units += other_units;
            }
        }

        Self { lines, total_units }
    }

    pub fn line_at(&self, unit: usize) -> usize {
        self.lines
            .partition_point(|l| l.first + l.units <= unit)
            .min(self.lines.len().saturating_sub(1))
    }

    fn span(kind: &PhotoLineKind, target: &Path) -> Option<(f32, f32)> {
        match kind {
            PhotoLineKind::Header { .. } => None,
            PhotoLineKind::Pics { items, .. } => items
                .iter()
                .find(|(e, _, _)| e.path() == target)
                .map(|(_, x, w)| (*x, *w)),
            PhotoLineKind::Others { items } => items
                .iter()
                .find(|(e, _)| e.path() == target)
                .map(|(_, x)| (*x, OTHER_W)),
        }
    }

    /// The 4px-unit offset of the line holding `target`, for `uniform_list::scroll_to_item`.
    pub fn unit_of(&self, target: &Path) -> Option<usize> {
        for line in &self.lines {
            if Self::span(&line.kind, target).is_some() {
                return Some(line.first);
            }
        }
        None
    }

    /// The item directly below (`down == true`) or above (`down == false`) `target`: the one in
    /// the next non-header line whose horizontal midpoint is nearest to `target`'s midpoint.
    pub fn vertical(&self, target: &Path, down: bool) -> Option<PathBuf> {
        let (li, (x, w)) = self.lines.iter().enumerate().find_map(|(i, line)| {
            Self::span(&line.kind, target).map(|span| (i, span))
        })?;
        let mid = x + w * 0.5;
        let mut at = li as isize;
        loop {
            at += if down { 1 } else { -1 };
            let line = usize::try_from(at).ok().and_then(|a| self.lines.get(a))?;
            let cands: Vec<(&Path, f32, f32)> = match &line.kind {
                PhotoLineKind::Header { .. } => continue,
                PhotoLineKind::Pics { items, .. } => {
                    items.iter().map(|(e, sx, sw)| (e.path(), *sx, *sw)).collect()
                }
                PhotoLineKind::Others { items } => {
                    items.iter().map(|(e, sx)| (e.path(), *sx, OTHER_W)).collect()
                }
            };
            return cands
                .into_iter()
                .min_by(|a, b| {
                    (a.1 + a.2 * 0.5 - mid)
                        .abs()
                        .total_cmp(&(b.1 + b.2 * 0.5 - mid).abs())
                })
                .map(|(p, _, _)| p.to_path_buf());
        }
    }
}
