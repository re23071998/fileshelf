use regex::Regex;

use crate::FileEntry;

/// Parsed filter query supporting:
/// - `ext:png,jpg` / `-ext:lnk,tmp` extension include/exclude tokens
/// - `re:<pattern>` case-insensitive regular expressions
/// - `*` / `?` wildcard globs (case-insensitive)
/// - plain case-insensitive substring matching
/// Multiple clauses separated by `;` are OR'd; whitespace-separated `ext:` tokens filter alongside.
#[derive(Debug)]
pub struct NameFilter {
    include_exts: Vec<String>,
    exclude_exts: Vec<String>,
    clauses: Vec<Clause>,
}

#[derive(Debug)]
enum Clause {
    Substring(String),
    Glob(String),
    Regex(Regex),
}

impl NameFilter {
    pub fn parse(raw: &str) -> Self {
        let mut include_exts = Vec::new();
        let mut exclude_exts = Vec::new();
        let mut remainder_parts = Vec::new();

        for token in raw.split_whitespace() {
            let lower = token.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("ext:") {
                for ext in rest.split(',').filter(|s| !s.is_empty()) {
                    include_exts.push(ext.trim_start_matches('.').to_string());
                }
            } else if let Some(rest) = lower.strip_prefix("-ext:") {
                for ext in rest.split(',').filter(|s| !s.is_empty()) {
                    exclude_exts.push(ext.trim_start_matches('.').to_string());
                }
            } else {
                remainder_parts.push(token);
            }
        }

        let remainder = remainder_parts.join(" ");
        let mut clauses = Vec::new();
        for part in remainder.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(pattern) = part
                .strip_prefix("re:")
                .or_else(|| part.strip_prefix("RE:"))
            {
                if let Ok(re) = Regex::new(&format!("(?i){pattern}")) {
                    clauses.push(Clause::Regex(re));
                }
            } else if part.contains('*') || part.contains('?') {
                clauses.push(Clause::Glob(part.to_lowercase()));
            } else {
                clauses.push(Clause::Substring(part.to_lowercase()));
            }
        }

        Self {
            include_exts,
            exclude_exts,
            clauses,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.include_exts.is_empty() && self.exclude_exts.is_empty() && self.clauses.is_empty()
    }

    pub fn matches(&self, entry: &FileEntry) -> bool {
        let ext = entry.extension().unwrap_or("");
        if !self.include_exts.is_empty() {
            if entry.is_dir() || !self.include_exts.iter().any(|e| e == ext) {
                return false;
            }
        }
        if !self.exclude_exts.is_empty() && !entry.is_dir() {
            if self.exclude_exts.iter().any(|e| e == ext) {
                return false;
            }
        }

        if self.clauses.is_empty() {
            return true;
        }

        let name = entry.name();
        let name_lower = name.to_lowercase();
        let label = entry.label();
        let label_lower = label.map(str::to_lowercase);
        self.clauses.iter().any(|clause| match clause {
            Clause::Substring(needle) => {
                name_lower.contains(needle)
                    || label_lower.as_deref().is_some_and(|l| l.contains(needle))
            }
            Clause::Glob(pat) => {
                glob_match(pat, &name_lower)
                    || label_lower.as_deref().is_some_and(|l| glob_match(pat, l))
            }
            Clause::Regex(re) => {
                re.is_match(name) || label.is_some_and(|l| re.is_match(l))
            }
        })
    }
}

/// Case-folded `*` / `?` wildcard matcher (iterative two-pointer, no backtracking blowup).
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EntryKind;
    use std::path::PathBuf;

    fn file(name: &str) -> FileEntry {
        FileEntry::new(name, PathBuf::from(format!(r"C:\{name}")), EntryKind::File)
    }

    #[test]
    fn supports_ext_include_and_exclude() {
        let inc = NameFilter::parse("ext:png,jpg");
        assert!(inc.matches(&file("photo.PNG")));
        assert!(!inc.matches(&file("notes.txt")));

        let exc = NameFilter::parse("-ext:lnk,tmp");
        assert!(exc.matches(&file("notes.txt")));
        assert!(!exc.matches(&file("app.lnk")));
    }

    #[test]
    fn supports_wildcards_semicolon_or_and_regex() {
        let glob = NameFilter::parse("img_??.png;*.rs");
        assert!(glob.matches(&file("img_01.png")));
        assert!(glob.matches(&file("main.rs")));
        assert!(!glob.matches(&file("img_123.png")));

        let re = NameFilter::parse(r"re:^report_\d{4}\.pdf$");
        assert!(re.matches(&file("Report_2026.pdf")));
        assert!(!re.matches(&file("report_26.pdf")));
    }
}
