//! Pure inline & bulk rename computation, validation, and swap-safe step planning (no I/O).

use std::collections::{HashMap, HashSet};

use regex::RegexBuilder;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameItem {
    pub name: String,
    pub is_dir: bool,
    /// Modified time, ms since Unix epoch (`{date}`).
    pub modified_ms: i64,
    /// Created time, ms since Unix epoch (`{created}`; 0 when unknown).
    pub created_ms: i64,
}

impl RenameItem {
    pub fn new(name: impl Into<String>, is_dir: bool, modified_ms: i64) -> Self {
        Self {
            name: name.into(),
            is_dir,
            modified_ms,
            created_ms: 0,
        }
    }

    pub fn with_created(mut self, created_ms: i64) -> Self {
        self.created_ms = created_ms;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseKind {
    Lower,
    Upper,
    Title,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameMode {
    FindReplace {
        find: String,
        replace: String,
        case_insensitive: bool,
        regex: bool,
    },
    /// `{n}` / `{n:03}` counter, `{name}` stem, `{ext}` (no dot), `{date}`, `{created}`, `{today}`.
    Pattern {
        pattern: String,
        start: i64,
        step: i64,
    },
    Case(CaseKind),
    PrefixSuffix {
        prefix: String,
        suffix: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameSpec {
    pub mode: RenameMode,
    /// Apply the transform to the full filename (including extension) instead of stem only.
    pub include_ext: bool,
    /// Sibling names outside the batch (checked case-insensitively for collisions).
    pub existing: Vec<String>,
}

impl RenameSpec {
    pub fn new(mode: RenameMode) -> Self {
        Self {
            mode,
            include_ext: false,
            existing: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameError {
    Empty,
    InvalidChars,
    TrailingDotSpace,
    Reserved,
    TooLong,
    Duplicate,
    Exists,
    BadRegex(String),
}

impl std::fmt::Display for RenameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenameError::Empty => f.write_str("Name cannot be empty"),
            RenameError::InvalidChars => {
                f.write_str("Invalid character: < > : \" / \\ | ? * or control character")
            }
            RenameError::TrailingDotSpace => f.write_str("Name cannot end with a dot or space"),
            RenameError::Reserved => f.write_str("Reserved Windows device name"),
            RenameError::TooLong => f.write_str("Name is too long (max 255 UTF-16 code units)"),
            RenameError::Duplicate => f.write_str("Conflicts with another renamed item"),
            RenameError::Exists => f.write_str("An item with this name already exists"),
            RenameError::BadRegex(e) => write!(f, "Invalid regular expression: {e}"),
        }
    }
}

impl std::error::Error for RenameError {}

/// Split `(stem, ext_with_dot)`. A leading dot alone (`".gitignore"`) is treated as a stem.
pub fn split_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut new_word = true;
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            if new_word {
                for up in ch.to_uppercase() {
                    out.push(up);
                }
                new_word = false;
            } else {
                for lo in ch.to_lowercase() {
                    out.push(lo);
                }
            }
        } else {
            out.push(ch);
            new_word = true;
        }
    }
    out
}

fn format_date(ms: i64) -> String {
    use chrono::{DateTime, Local};
    DateTime::from_timestamp_millis(ms)
        .map(|d| d.with_timezone(&Local).format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

pub fn expand_template(pattern: &str, mut lookup: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let tok = &after[..close];
        match lookup(tok) {
            Some(text) => out.push_str(&text),
            None => {
                out.push('{');
                out.push_str(tok);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

struct Dates {
    modified: String,
    created: String,
    today: String,
}

fn expand_pattern(pattern: &str, n: i64, stem: &str, ext: &str, dates: &Dates) -> String {
    expand_template(pattern, |tok| match tok {
        "name" => Some(stem.to_string()),
        "ext" => Some(ext.trim_start_matches('.').to_string()),
        "date" => Some(dates.modified.clone()),
        "created" => Some(dates.created.clone()),
        "today" => Some(dates.today.clone()),
        "n" => Some(n.to_string()),
        t if t.starts_with("n:") => t[2..]
            .parse::<usize>()
            .ok()
            .map(|w| format!("{n:0w$}", w = w.min(32))),
        _ => None,
    })
}

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validate a single filename against Windows rules.
pub fn validate_filename(name: &str) -> Result<(), RenameError> {
    if name.trim().is_empty() {
        return Err(RenameError::Empty);
    }
    if name
        .chars()
        .any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 32)
    {
        return Err(RenameError::InvalidChars);
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(RenameError::TrailingDotSpace);
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_uppercase();
    if RESERVED.contains(&base.as_str()) {
        return Err(RenameError::Reserved);
    }
    if name.encode_utf16().count() > 255 {
        return Err(RenameError::TooLong);
    }
    Ok(())
}

/// Sanitize Windows-illegal filename characters cleanly when pasted or typed.
pub fn tidy_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 8);
    for c in name.chars() {
        match c {
            ':' => out.push_str(if out.ends_with(' ') { "- " } else { " - " }),
            '/' | '\\' | '|' => out.push('-'),
            '"' => out.push('\''),
            '*' | '?' | '<' | '>' => {}
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    let mut single = String::with_capacity(out.len());
    for c in out.chars() {
        if !(c == ' ' && single.ends_with(' ')) {
            single.push(c);
        }
    }
    single.trim_start().trim_end_matches([' ', '.']).to_string()
}

fn find_regex(spec: &RenameSpec) -> Option<Result<regex::Regex, RenameError>> {
    let RenameMode::FindReplace {
        find,
        case_insensitive,
        regex,
        ..
    } = &spec.mode
    else {
        return None;
    };
    if find.is_empty() {
        return None;
    }
    let pat = if *regex {
        find.clone()
    } else {
        regex::escape(find)
    };
    Some(
        RegexBuilder::new(&pat)
            .case_insensitive(*case_insensitive)
            .build()
            .map_err(|e| {
                RenameError::BadRegex(
                    e.to_string()
                        .lines()
                        .last()
                        .unwrap_or("")
                        .trim()
                        .to_string(),
                )
            }),
    )
}

fn transform(
    item: &RenameItem,
    idx: usize,
    spec: &RenameSpec,
    re: Option<&Result<regex::Regex, RenameError>>,
) -> Result<String, RenameError> {
    let (stem, ext) = split_ext(&item.name, item.is_dir);
    let (target, tail): (&str, &str) = if spec.include_ext {
        (&item.name, "")
    } else {
        (stem, ext)
    };
    let body = match &spec.mode {
        RenameMode::FindReplace { replace, regex, .. } => {
            if let Some(re) = re {
                let re = re.as_ref().map_err(Clone::clone)?;
                if *regex {
                    re.replace_all(target, replace.as_str()).into_owned()
                } else {
                    re.replace_all(target, regex::NoExpand(replace.as_str()))
                        .into_owned()
                }
            } else {
                target.to_string()
            }
        }
        RenameMode::Pattern {
            pattern,
            start,
            step,
        } => {
            let n = start.saturating_add(step.saturating_mul(idx as i64));
            let name_tok = if spec.include_ext {
                item.name.as_str()
            } else {
                stem
            };
            let when = |tok: &str, ms: i64| {
                if pattern.contains(tok) {
                    format_date(ms)
                } else {
                    String::new()
                }
            };
            let dates = Dates {
                modified: when("{date", item.modified_ms),
                created: when("{created", item.created_ms),
                today: when("{today", chrono::Local::now().timestamp_millis()),
            };
            expand_pattern(pattern, n, name_tok, ext, &dates)
        }
        RenameMode::Case(k) => {
            let (words, ext_part) = if spec.include_ext {
                split_ext(target, item.is_dir)
            } else {
                (target, "")
            };
            let words = match k {
                CaseKind::Lower => words.to_lowercase(),
                CaseKind::Upper => words.to_uppercase(),
                CaseKind::Title => title_case(words),
            };
            let ext_part = match k {
                CaseKind::Upper => ext_part.to_ascii_uppercase(),
                _ => ext_part.to_ascii_lowercase(),
            };
            format!("{words}{ext_part}")
        }
        RenameMode::PrefixSuffix { prefix, suffix } => format!("{prefix}{target}{suffix}"),
    };
    Ok(format!("{body}{tail}"))
}

/// Compute target names for every item in `items` and validate against duplicates and `spec.existing`.
pub fn compute_batch_rename(
    items: &[RenameItem],
    spec: &RenameSpec,
) -> Vec<Result<String, RenameError>> {
    let re = find_regex(spec);
    let mut out: Vec<Result<String, RenameError>> = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let n = transform(it, i, spec, re.as_ref())?;
            validate_filename(&n)?;
            Ok(n)
        })
        .collect();

    let mut count: HashMap<String, usize> = HashMap::new();
    for n in out.iter().flatten() {
        *count.entry(n.to_lowercase()).or_default() += 1;
    }
    let existing: HashSet<String> = spec.existing.iter().map(|s| s.to_lowercase()).collect();
    for r in out.iter_mut() {
        if let Ok(n) = r {
            let k = n.to_lowercase();
            if count.get(&k).copied().unwrap_or(0) > 1 {
                *r = Err(RenameError::Duplicate);
            } else if existing.contains(&k) {
                *r = Err(RenameError::Exists);
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameStep {
    pub from: String,
    pub to: String,
}

/// Order `(old, new)` pairs into a swap-safe rename plan using temporary names for cycles (`a ↔ b`).
pub fn plan_batch_rename(
    pairs: &[(String, String)],
    tmp: impl Fn(usize) -> String,
) -> Vec<RenameStep> {
    let changed: Vec<(usize, &(String, String))> = pairs
        .iter()
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .collect();
    let olds: HashSet<String> = changed
        .iter()
        .map(|(_, (a, _))| a.to_lowercase())
        .collect();
    let (mut out, mut direct, mut back) = (Vec::new(), Vec::new(), Vec::new());
    for (i, (old, new)) in changed {
        let case_only = old.to_lowercase() == new.to_lowercase();
        if !case_only && olds.contains(&new.to_lowercase()) {
            let t = tmp(i);
            out.push(RenameStep {
                from: old.clone(),
                to: t.clone(),
            });
            back.push(RenameStep {
                from: t,
                to: new.clone(),
            });
        } else {
            direct.push(RenameStep {
                from: old.clone(),
                to: new.clone(),
            });
        }
    }
    out.extend(direct);
    out.extend(back);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_ext_preserves_dotfiles_and_dirs() {
        assert_eq!(split_ext("photo.jpg", false), ("photo", ".jpg"));
        assert_eq!(split_ext(".gitignore", false), (".gitignore", ""));
        assert_eq!(split_ext("v1.0.backup", true), ("v1.0.backup", ""));
    }

    #[test]
    fn validate_filename_checks_windows_rules() {
        assert!(validate_filename("report.pdf").is_ok());
        assert_eq!(validate_filename("   "), Err(RenameError::Empty));
        assert_eq!(validate_filename("a:b.txt"), Err(RenameError::InvalidChars));
        assert_eq!(
            validate_filename("bad."),
            Err(RenameError::TrailingDotSpace)
        );
        assert_eq!(validate_filename("CON.txt"), Err(RenameError::Reserved));
    }

    #[test]
    fn pattern_mode_numbers_and_detects_collisions() {
        let items = vec![
            RenameItem::new("a.jpg", false, 0),
            RenameItem::new("b.jpg", false, 0),
        ];
        let mut spec = RenameSpec::new(RenameMode::Pattern {
            pattern: "img_{n:03}".into(),
            start: 1,
            step: 1,
        });
        spec.existing = vec!["img_002.jpg".into()];
        let out = compute_batch_rename(&items, &spec);
        assert_eq!(out[0], Ok("img_001.jpg".into()));
        assert_eq!(out[1], Err(RenameError::Exists));
    }

    #[test]
    fn plan_batch_rename_handles_swaps_safely() {
        let pairs = vec![
            ("a.txt".to_string(), "b.txt".to_string()),
            ("b.txt".to_string(), "a.txt".to_string()),
        ];
        let steps = plan_batch_rename(&pairs, |i| format!("__tmp_{i}"));
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0].to, "__tmp_0");
        assert_eq!(steps[1].to, "__tmp_1");
        assert_eq!(steps[2].to, "b.txt");
        assert_eq!(steps[3].to, "a.txt");
    }

    #[test]
    fn tidy_name_replaces_illegal_chars_naturally() {
        assert_eq!(
            tidy_name("Episode 1: The Beginning"),
            "Episode 1 - The Beginning"
        );
        assert_eq!(tidy_name("1/2 *test*."), "1-2 test");
    }
}
