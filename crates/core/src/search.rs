//! Fuzzy, substring, and filter-syntax file search scoring with character-level match highlights.
//!
//! Used by the Quick-Open style search popup to rank matches in both the current folder
//! (`In this folder`) and subdirectories (`In subfolders`), and to highlight matched characters
//! in filenames and relative paths.

use regex::Regex;

/// Parsed search query supporting:
/// - `ext:png,jpg` / `-ext:lnk,tmp` extension include/exclude tokens
/// - `re:<pattern>` case-insensitive regular expressions
/// - `*` / `?` wildcard globs
/// - fuzzy + substring matching against filename and `rel_dir\name` (default)
#[derive(Debug, Clone)]
pub struct SearchQuery {
    include_exts: Vec<String>,
    exclude_exts: Vec<String>,
    mode: QueryMode,
}

#[derive(Debug, Clone)]
enum QueryMode {
    /// Only extension filters were supplied (no text pattern).
    All,
    /// Standard fuzzy/substring query (trimmed, lowercased chars).
    Fuzzy { raw_lower: String, chars: Vec<char> },
    /// Wildcard glob (`*` / `?`, lowercased).
    Glob(String),
    /// Case-insensitive regex (`re:...`).
    Regex(Regex),
}

/// Match result with ranking score and matched **byte** ranges (or char indices) for highlighting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// Higher is better.
    pub score: i32,
    /// Character indices in `name` that matched the query.
    pub name_indices: Vec<usize>,
    /// Character indices in `rel_dir` that matched the query.
    pub rel_dir_indices: Vec<usize>,
}

impl SearchQuery {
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
        let mode = if remainder.is_empty() {
            QueryMode::All
        } else if let Some(pattern) = remainder
            .strip_prefix("re:")
            .or_else(|| remainder.strip_prefix("RE:"))
        {
            match Regex::new(&format!("(?i){pattern}")) {
                Ok(re) => QueryMode::Regex(re),
                Err(_) => {
                    let raw_lower = remainder.to_lowercase();
                    let chars = raw_lower.chars().collect();
                    QueryMode::Fuzzy { raw_lower, chars }
                }
            }
        } else if remainder.contains('*') || remainder.contains('?') {
            QueryMode::Glob(remainder.to_lowercase())
        } else {
            let raw_lower = remainder.to_lowercase();
            let chars = raw_lower.chars().collect();
            QueryMode::Fuzzy { raw_lower, chars }
        };

        Self {
            include_exts,
            exclude_exts,
            mode,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.include_exts.is_empty()
            && self.exclude_exts.is_empty()
            && matches!(self.mode, QueryMode::All)
    }

    /// Score a candidate item (`name`, `rel_dir` relative to search root, `is_dir`).
    /// Returns `None` if the candidate does not match.
    pub fn match_item(&self, name: &str, rel_dir: &str, is_dir: bool) -> Option<SearchMatch> {
        let ext = if is_dir {
            ""
        } else {
            name.rsplit_once('.')
                .map(|(_, e)| e)
                .unwrap_or("")
        };

        if !self.include_exts.is_empty() {
            if is_dir
                || !self
                    .include_exts
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(ext))
            {
                return None;
            }
        }
        if !self.exclude_exts.is_empty() && !is_dir {
            if self
                .exclude_exts
                .iter()
                .any(|e| e.eq_ignore_ascii_case(ext))
            {
                return None;
            }
        }

        match &self.mode {
            QueryMode::All => Some(SearchMatch {
                score: if is_dir { 10 } else { 0 },
                name_indices: Vec::new(),
                rel_dir_indices: Vec::new(),
            }),
            QueryMode::Regex(re) => {
                let m = re.find(name)?;
                let name_indices = byte_range_to_char_indices(name, m.start(), m.end());
                let score = 500 - (name.len().min(200) as i32) + if is_dir { 5 } else { 0 };
                Some(SearchMatch {
                    score,
                    name_indices,
                    rel_dir_indices: Vec::new(),
                })
            }
            QueryMode::Glob(pat) => {
                let name_lower = name.to_lowercase();
                if !glob_match(pat, &name_lower) {
                    return None;
                }
                let score = 500 - (name.len().min(200) as i32) + if is_dir { 5 } else { 0 };
                Some(SearchMatch {
                    score,
                    name_indices: Vec::new(),
                    rel_dir_indices: Vec::new(),
                })
            }
            QueryMode::Fuzzy { raw_lower, chars } => {
                // 1. Try matching directly against the filename first (always preferred).
                if let Some((score, name_indices)) = fuzzy_score(name, raw_lower, chars) {
                    // Slight preference for shallower items and shorter names.
                    let depth_penalty = (rel_dir.matches(['\\', '/']).count() as i32) * 3;
                    let dir_bonus = if is_dir { 4 } else { 0 };
                    return Some(SearchMatch {
                        score: score + 400 + dir_bonus - depth_penalty,
                        name_indices,
                        rel_dir_indices: Vec::new(),
                    });
                }

                // 2. Fall back to matching against `rel_dir\name` (e.g. `src\sculpt` or `ui panel`).
                if rel_dir.is_empty() {
                    return None;
                }
                let combined = format!("{rel_dir}\\{name}");
                let (score, combined_indices) = fuzzy_score(&combined, raw_lower, chars)?;
                let rel_char_len = rel_dir.chars().count();
                let sep_char_ix = rel_char_len;
                let mut rel_dir_indices = Vec::new();
                let mut name_indices = Vec::new();
                for ix in combined_indices {
                    if ix < sep_char_ix {
                        rel_dir_indices.push(ix);
                    } else if ix > sep_char_ix {
                        name_indices.push(ix - sep_char_ix - 1);
                    }
                }
                let depth_penalty = (rel_dir.matches(['\\', '/']).count() as i32) * 3;
                Some(SearchMatch {
                    score: score - 200 - depth_penalty,
                    name_indices,
                    rel_dir_indices,
                })
            }
        }
    }
}

/// Split `text` into alternating `(slice, is_highlighted)` runs based on sorted char indices.
pub fn highlight_runs(text: &str, match_indices: &[usize]) -> Vec<(String, bool)> {
    if text.is_empty() {
        return Vec::new();
    }
    if match_indices.is_empty() {
        return vec![(text.to_string(), false)];
    }

    let mut runs: Vec<(String, bool)> = Vec::new();
    let mut mi = 0usize;
    let mut current = String::new();
    let mut current_hi = false;
    let mut started = false;

    for (ci, ch) in text.chars().enumerate() {
        while mi < match_indices.len() && match_indices[mi] < ci {
            mi += 1;
        }
        let hi = mi < match_indices.len() && match_indices[mi] == ci;
        if !started {
            current_hi = hi;
            started = true;
            current.push(ch);
        } else if hi == current_hi {
            current.push(ch);
        } else {
            runs.push((std::mem::take(&mut current), current_hi));
            current_hi = hi;
            current.push(ch);
        }
    }
    if !current.is_empty() {
        runs.push((current, current_hi));
    }
    runs
}

fn byte_range_to_char_indices(text: &str, start_byte: usize, end_byte: usize) -> Vec<usize> {
    text.char_indices()
        .enumerate()
        .filter_map(|(ci, (bi, _))| (bi >= start_byte && bi < end_byte).then_some(ci))
        .collect()
}

/// Score a fuzzy/substring match of `query_chars` (lowercased) against `target`.
/// Returns `(score, matched_char_indices)`.
fn fuzzy_score(target: &str, query_lower: &str, query_chars: &[char]) -> Option<(i32, Vec<usize>)> {
    if query_chars.is_empty() {
        return Some((0, Vec::new()));
    }

    let orig_chars: Vec<char> = target.chars().collect();
    let lower_chars: Vec<char> = orig_chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();

    // Fast path: check contiguous substring match first so `sculpt` in `sculpt.h` or
    // `test_sculpt.cpp` always highlights the contiguous span rather than scattered letters.
    if let Some((start_ix, bonus)) = best_contiguous_match(&orig_chars, &lower_chars, query_chars) {
        let mut score = 400 + bonus;
        if lower_chars.len() == query_chars.len() {
            // Exact match (case-insensitive)
            score += 300;
        } else if start_ix == 0 {
            // Prefix match
            score += 140;
        }
        // Prefer shorter filenames on tie
        score -= (orig_chars.len().min(120) as i32) / 2;
        let indices: Vec<usize> = (start_ix..start_ix + query_chars.len()).collect();
        return Some((score, indices));
    }

    // Ignore spaces in multi-word fuzzy queries? Keep exact subsequence first.
    let q_nospace: Vec<char> = if query_lower.contains(' ') {
        query_chars.iter().copied().filter(|c| !c.is_whitespace()).collect()
    } else {
        query_chars.to_vec()
    };
    if q_nospace.is_empty() {
        return None;
    }

    // Greedy boundary-aware subsequence match.
    let mut indices = Vec::with_capacity(q_nospace.len());
    let mut ti = 0usize;
    let mut score = 100i32;
    let mut prev_ix: Option<usize> = None;

    for &qc in &q_nospace {
        let mut found = None;
        let mut best_pos = None;
        let mut best_pos_score = i32::MIN;

        // Look ahead for the best matching position (preferring consecutive or word boundary)
        // while ensuring the remaining query chars can still match.
        let mut search_ti = ti;
        while search_ti < lower_chars.len() {
            if lower_chars[search_ti] == qc {
                if found.is_none() {
                    found = Some(search_ti);
                }
                let mut pos_score = 0;
                if prev_ix == Some(search_ti.saturating_sub(1)) && search_ti > 0 {
                    pos_score += 24;
                }
                if is_word_boundary(&orig_chars, search_ti) {
                    pos_score += 18;
                }
                if pos_score > best_pos_score {
                    best_pos_score = pos_score;
                    best_pos = Some(search_ti);
                    if pos_score >= 24 {
                        break;
                    }
                }
            }
            search_ti += 1;
        }

        let chosen = match best_pos {
            Some(pos) => {
                // Verify remaining chars still exist after `pos`; otherwise fall back to earliest `found`.
                if has_subsequence(&lower_chars[pos + 1..], &q_nospace[indices.len() + 1..]) {
                    pos
                } else {
                    found?
                }
            }
            None => return None,
        };

        if let Some(prev) = prev_ix {
            if chosen == prev + 1 {
                score += 22;
            } else {
                score -= ((chosen - prev - 1).min(15) as i32) * 2;
            }
        } else if chosen == 0 {
            score += 20;
        }
        if is_word_boundary(&orig_chars, chosen) {
            score += 16;
        }

        indices.push(chosen);
        prev_ix = Some(chosen);
        ti = chosen + 1;
    }

    score -= (orig_chars.len().min(120) as i32) / 2;
    Some((score, indices))
}

fn best_contiguous_match(
    orig: &[char],
    lower: &[char],
    needle: &[char],
) -> Option<(usize, i32)> {
    let nlen = needle.len();
    if nlen == 0 || nlen > lower.len() {
        return None;
    }
    let mut best: Option<(usize, i32)> = None;
    for start in 0..=(lower.len() - nlen) {
        if lower[start..start + nlen] == *needle {
            let mut bonus = 0;
            if start == 0 {
                bonus += 40;
            } else if is_word_boundary(orig, start) {
                bonus += 25;
            }
            if start + nlen == lower.len() || is_word_boundary(orig, start + nlen) {
                bonus += 10;
            }
            if best.is_none_or(|(_, b)| bonus > b) {
                best = Some((start, bonus));
            }
        }
    }
    best
}

fn is_word_boundary(chars: &[char], ix: usize) -> bool {
    if ix == 0 {
        return true;
    }
    let prev = chars[ix - 1];
    let cur = chars[ix];
    matches!(prev, '_' | '-' | '.' | ' ' | '\\' | '/')
        || (prev.is_lowercase() && cur.is_uppercase())
}

fn has_subsequence(haystack: &[char], needle: &[char]) -> bool {
    let mut hi = 0;
    for &nc in needle {
        while hi < haystack.len() && haystack[hi] != nc {
            hi += 1;
        }
        if hi >= haystack.len() {
            return false;
        }
        hi += 1;
    }
    true
}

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

    #[test]
    fn ranks_exact_prefix_substring_and_fuzzy() {
        let q = SearchQuery::parse("sculpt");
        let exact = q.match_item("sculpt", "", true).unwrap();
        let prefix = q.match_item("sculpt.h", "engine\\core", false).unwrap();
        let substr = q.match_item("test_sculpt.cpp", "tests", false).unwrap();
        let fuzzy = q.match_item("s_c_u_l_p_t.txt", "", false).unwrap();
        let path_only = q.match_item("tooltip.tsx", "sculpt\\ui", false).unwrap();

        assert!(exact.score > prefix.score);
        assert!(prefix.score > substr.score);
        assert!(substr.score > fuzzy.score);
        assert!(fuzzy.score > path_only.score);
        assert_eq!(prefix.name_indices, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(substr.name_indices, vec![5, 6, 7, 8, 9, 10]);
        assert!(!path_only.rel_dir_indices.is_empty());
    }

    #[test]
    fn supports_ext_and_regex_queries() {
        let q = SearchQuery::parse("ext:rs,toml cargo");
        assert!(q.match_item("Cargo.toml", "", false).is_some());
        assert!(q.match_item("cargo.txt", "", false).is_none());

        let re_q = SearchQuery::parse("re:^test_.*\\.cpp$");
        let m = re_q.match_item("test_sculpt.cpp", "", false).unwrap();
        assert_eq!(m.name_indices.len(), "test_sculpt.cpp".len());
        assert!(re_q.match_item("sculpt.cpp", "", false).is_none());
    }

    #[test]
    fn highlight_runs_splits_matched_segments() {
        let runs = highlight_runs("test_sculpt.cpp", &[5, 6, 7, 8, 9, 10]);
        assert_eq!(
            runs,
            vec![
                ("test_".to_string(), false),
                ("sculpt".to_string(), true),
                (".cpp".to_string(), false),
            ]
        );
    }
}
