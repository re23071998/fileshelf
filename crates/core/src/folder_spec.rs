//! Parser and tree builder for advanced multi-folder creation syntax.
//!
//! Supported syntax (no prefix/suffix string concatenation):
//! - `\` or `/` separates nested folder levels (leading/trailing slashes are ignored).
//! - `|` separates top-level independent branches.
//! - `{a,b,c}` groups sibling subfolders; both `parent\{a,b}` and `parent{a,b}`
//!   create `a` and `b` inside `parent`, and groups can be nested arbitrarily.
//!
//! Example:
//! `folderA\folderAA\{subA,subB,subC}|folderB\folderBB\{subA\{subsubA1,subsubA2},subB,subC{subsubC1,subC2}}`

use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;

use crate::rename::{RenameError, validate_filename};

/// Safety cap on total expanded leaf folder paths to prevent combinatorial explosions.
pub const MAX_EXPANDED_FOLDERS: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderSpecError {
    Empty,
    EmptySegment,
    UnclosedBrace,
    UnexpectedClosingBrace,
    ExpectedSeparatorAfterBrace,
    EmptyBraceGroup,
    DotSegment(String),
    InvalidName { name: String, reason: RenameError },
    TooManyFolders { limit: usize },
}

impl fmt::Display for FolderSpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "Folder name cannot be empty."),
            Self::EmptySegment => write!(f, "Empty folder segment (check extra '|', ',', or slashes)."),
            Self::UnclosedBrace => write!(f, "Unclosed '{{' — add a matching '}}'."),
            Self::UnexpectedClosingBrace => write!(f, "Unexpected '}}' without a matching '{{'."),
            Self::ExpectedSeparatorAfterBrace => {
                write!(f, "Expected '\\', ',', '|', or '}}' after '}}' (suffixes are not allowed).")
            }
            Self::EmptyBraceGroup => write!(f, "Empty '{{}}' group — add at least one folder name."),
            Self::DotSegment(s) => write!(f, "Folder name '{s}' is not allowed."),
            Self::InvalidName { name, reason } => match reason {
                RenameError::Empty => write!(f, "Folder name cannot be empty."),
                RenameError::InvalidChars => {
                    write!(f, "'{name}' contains characters not allowed in Windows folder names.")
                }
                RenameError::TrailingDotSpace => {
                    write!(f, "'{name}' cannot end with a period or space.")
                }
                RenameError::Reserved => write!(f, "'{name}' is a reserved Windows device name."),
                RenameError::TooLong => write!(f, "'{name}' exceeds the 255-character name limit."),
                _ => write!(f, "Invalid folder name '{name}'."),
            },
            Self::TooManyFolders { limit } => {
                write!(f, "Too many folders (maximum {limit} paths per creation).")
            }
        }
    }
}

impl std::error::Error for FolderSpecError {}

/// Returns `true` if `input` uses advanced folder-structure syntax (`\`, `/`, `|`, `{`, `}`, or newlines).
pub fn is_folder_structure_spec(input: &str) -> bool {
    input
        .chars()
        .any(|c| matches!(c, '\\' | '/' | '|' | '{' | '}' | '\n' | '\r'))
}

/// A node in the merged folder preview tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderTreeNode {
    pub name: String,
    pub rel_path: PathBuf,
    pub children: Vec<FolderTreeNode>,
}

/// Parse an advanced folder spec into deduplicated relative leaf paths (in order).
pub fn parse_folder_spec(input: &str) -> Result<Vec<PathBuf>, FolderSpecError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(FolderSpecError::Empty);
    }

    let mut parser = Parser::new(trimmed);
    let branches = parser.parse_spec()?;
    if parser.peek().is_some() {
        return Err(FolderSpecError::UnexpectedClosingBrace);
    }

    let mut raw_paths: Vec<Vec<String>> = Vec::new();
    for branch in branches {
        expand_branch(&branch, &[], &mut raw_paths)?;
    }

    if raw_paths.is_empty() {
        return Err(FolderSpecError::Empty);
    }

    // Deduplicate case-insensitively (Windows filesystem semantics), preserving first-seen order.
    let mut seen = HashSet::with_capacity(raw_paths.len());
    let mut out = Vec::with_capacity(raw_paths.len());
    for segs in raw_paths {
        let key: String = segs
            .iter()
            .map(|s| s.to_lowercase())
            .collect::<Vec<_>>()
            .join("\\");
        if seen.insert(key) {
            let mut p = PathBuf::new();
            for s in segs {
                p.push(s);
            }
            out.push(p);
        }
    }

    Ok(out)
}

/// Build a merged, insertion-ordered folder tree from expanded relative paths.
pub fn build_folder_tree(paths: &[PathBuf]) -> Vec<FolderTreeNode> {
    fn insert(nodes: &mut Vec<FolderTreeNode>, prefix: &PathBuf, comps: &[String]) {
        let Some((first, rest)) = comps.split_first() else {
            return;
        };
        let key = first.to_lowercase();
        let idx = if let Some(pos) = nodes.iter().position(|n| n.name.to_lowercase() == key) {
            pos
        } else {
            let mut rel_path = prefix.clone();
            rel_path.push(first);
            nodes.push(FolderTreeNode {
                name: first.clone(),
                rel_path,
                children: Vec::new(),
            });
            nodes.len() - 1
        };
        let next_prefix = nodes[idx].rel_path.clone();
        insert(&mut nodes[idx].children, &next_prefix, rest);
    }

    let mut roots = Vec::new();
    let empty = PathBuf::new();
    for p in paths {
        let comps: Vec<String> = p
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        insert(&mut roots, &empty, &comps);
    }
    roots
}

/// Count all distinct folders (parents + leaves) in a preview tree.
pub fn count_tree_folders(nodes: &[FolderTreeNode]) -> usize {
    nodes
        .iter()
        .map(|n| 1 + count_tree_folders(&n.children))
        .sum()
}

/// Format a merged folder tree back into concise advanced folder-spec syntax.
///
/// Multiple root folders are placed on separate lines so they paste cleanly into
/// the multi-line New Folder input and round-trip through [`parse_folder_spec`].
pub fn format_folder_tree_spec(nodes: &[FolderTreeNode]) -> String {
    fn fmt_node(node: &FolderTreeNode) -> String {
        match node.children.as_slice() {
            [] => node.name.clone(),
            [only] => format!("{}\\{}", node.name, fmt_node(only)),
            many => {
                let inner = many.iter().map(fmt_node).collect::<Vec<_>>().join(",");
                format!("{}\\{{{inner}}}", node.name)
            }
        }
    }

    nodes.iter().map(fmt_node).collect::<Vec<_>>().join("\n")
}

/// Rename a folder node in-place by its relative path, updating all descendant `rel_path`s.
pub fn rename_tree_node(
    nodes: &mut [FolderTreeNode],
    target_rel_path: &std::path::Path,
    new_name: &str,
) -> Result<(), FolderSpecError> {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return Err(FolderSpecError::Empty);
    }
    if trimmed == "." || trimmed == ".." {
        return Err(FolderSpecError::DotSegment(trimmed.to_string()));
    }
    if let Err(reason) = validate_filename(trimmed) {
        return Err(FolderSpecError::InvalidName {
            name: trimmed.to_string(),
            reason,
        });
    }

    fn rebuild_paths(node: &mut FolderTreeNode, parent: &std::path::Path) {
        node.rel_path = parent.join(&node.name);
        let cur = node.rel_path.clone();
        for child in &mut node.children {
            rebuild_paths(child, &cur);
        }
    }

    fn visit(
        nodes: &mut [FolderTreeNode],
        parent: &std::path::Path,
        target: &std::path::Path,
        new_name: &str,
    ) -> bool {
        for node in nodes {
            if node.rel_path == target {
                node.name = new_name.to_string();
                rebuild_paths(node, parent);
                return true;
            }
            let cur = node.rel_path.clone();
            if visit(&mut node.children, &cur, target, new_name) {
                return true;
            }
        }
        false
    }

    visit(nodes, std::path::Path::new(""), target_rel_path, trimmed);
    Ok(())
}

/// Token classification for syntax-highlighting a folder structure spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderTokenKind {
    Name,
    Separator,
    Branch,
    Newline,
    Comma,
    Brace { depth: usize },
    UnmatchedBrace,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderToken {
    pub text: String,
    pub kind: FolderTokenKind,
}

/// Tokenize a folder spec for live syntax coloring (rainbow nested braces, separators,
/// branch pipes, newlines, and unmatched/invalid highlights).
pub fn tokenize_folder_spec(input: &str) -> Vec<FolderToken> {
    let mut tokens: Vec<FolderToken> = Vec::new();
    let mut brace_stack: Vec<usize> = Vec::new();
    let mut buf = String::new();
    let mut buf_kind: Option<FolderTokenKind> = None;

    let flush = |buf: &mut String,
                 buf_kind: &mut Option<FolderTokenKind>,
                 out: &mut Vec<FolderToken>| {
        if let Some(kind) = buf_kind.take() {
            if !buf.is_empty() {
                out.push(FolderToken {
                    text: std::mem::take(buf),
                    kind,
                });
            }
        }
    };

    for c in input.chars() {
        match c {
            '\r' => {}
            '\n' => {
                flush(&mut buf, &mut buf_kind, &mut tokens);
                tokens.push(FolderToken {
                    text: "\n".to_string(),
                    kind: FolderTokenKind::Newline,
                });
            }
            '\\' | '/' => {
                flush(&mut buf, &mut buf_kind, &mut tokens);
                tokens.push(FolderToken {
                    text: c.to_string(),
                    kind: FolderTokenKind::Separator,
                });
            }
            '|' => {
                flush(&mut buf, &mut buf_kind, &mut tokens);
                tokens.push(FolderToken {
                    text: "|".to_string(),
                    kind: if brace_stack.is_empty() {
                        FolderTokenKind::Branch
                    } else {
                        FolderTokenKind::Invalid
                    },
                });
            }
            ',' if !brace_stack.is_empty() => {
                flush(&mut buf, &mut buf_kind, &mut tokens);
                tokens.push(FolderToken {
                    text: ",".to_string(),
                    kind: FolderTokenKind::Comma,
                });
            }
            '{' => {
                flush(&mut buf, &mut buf_kind, &mut tokens);
                let depth = brace_stack.len();
                let idx = tokens.len();
                brace_stack.push(idx);
                tokens.push(FolderToken {
                    text: "{".to_string(),
                    kind: FolderTokenKind::Brace { depth },
                });
            }
            '}' => {
                flush(&mut buf, &mut buf_kind, &mut tokens);
                let kind = if brace_stack.pop().is_some() {
                    FolderTokenKind::Brace {
                        depth: brace_stack.len(),
                    }
                } else {
                    FolderTokenKind::UnmatchedBrace
                };
                tokens.push(FolderToken {
                    text: "}".to_string(),
                    kind,
                });
            }
            '<' | '>' | ':' | '"' | '?' | '*' => {
                if buf_kind != Some(FolderTokenKind::Invalid) {
                    flush(&mut buf, &mut buf_kind, &mut tokens);
                    buf_kind = Some(FolderTokenKind::Invalid);
                }
                buf.push(c);
            }
            _ => {
                if buf_kind != Some(FolderTokenKind::Name) {
                    flush(&mut buf, &mut buf_kind, &mut tokens);
                    buf_kind = Some(FolderTokenKind::Name);
                }
                buf.push(c);
            }
        }
    }
    flush(&mut buf, &mut buf_kind, &mut tokens);

    // Any unclosed `{` remaining on the stack becomes UnmatchedBrace.
    for open_idx in brace_stack {
        if let Some(tok) = tokens.get_mut(open_idx) {
            tok.kind = FolderTokenKind::UnmatchedBrace;
        }
    }

    tokens
}

/// Auto-complete `{` -> `{}` (cursor inside), skip over an existing `}` when overtyping,
/// and delete the matching `}` when backspacing the `{` of an empty `{}` pair.
///
/// Returns `Some((updated_text, cursor_byte_offset))` when an adjustment should be applied.
pub fn apply_brace_autocomplete(prev: &str, cur: &str) -> Option<(String, usize)> {
    let prev_b = prev.as_bytes();
    let cur_b = cur.as_bytes();

    // Common prefix up to the first differing byte (clamped to char boundary).
    let mut prefix = 0;
    let min_len = prev_b.len().min(cur_b.len());
    while prefix < min_len && prev_b[prefix] == cur_b[prefix] {
        prefix += 1;
    }
    while prefix > 0 && (!prev.is_char_boundary(prefix) || !cur.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    // Common suffix after the differing region.
    let mut suffix = 0;
    while suffix < (min_len - prefix)
        && prev_b[prev_b.len() - 1 - suffix] == cur_b[cur_b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    // Single-byte insertion.
    if cur_b.len() == prev_b.len() + 1 && prefix + suffix == prev_b.len() {
        let idx = prefix;
        match cur_b[idx] {
            b'{' => {
                let mut next = String::with_capacity(cur.len() + 1);
                next.push_str(&cur[..idx + 1]);
                next.push('}');
                next.push_str(&cur[idx + 1..]);
                return Some((next, idx + 1));
            }
            b'}' => {
                let adjacent_close = cur_b.get(idx + 1) == Some(&b'}')
                    || (idx > 0 && cur_b[idx - 1] == b'}');
                if adjacent_close {
                    let opens = prev_b.iter().filter(|&&b| b == b'{').count();
                    let closes = prev_b.iter().filter(|&&b| b == b'}').count();
                    if opens <= closes {
                        let cursor = if cur_b.get(idx + 1) == Some(&b'}') {
                            idx + 1
                        } else {
                            idx
                        };
                        return Some((prev.to_string(), cursor));
                    }
                }
            }
            _ => {}
        }
    }

    // Single-byte deletion of `{` immediately before `}`.
    if prev_b.len() == cur_b.len() + 1 && prefix + suffix == cur_b.len() {
        let idx = prefix;
        if prev_b[idx] == b'{' && cur_b.get(idx) == Some(&b'}') {
            let mut next = String::with_capacity(cur.len() - 1);
            next.push_str(&cur[..idx]);
            next.push_str(&cur[idx + 1..]);
            return Some((next, idx));
        }
    }

    None
}

// ---------------------------------------------------------------------------
// Recursive-descent AST & parser
// ---------------------------------------------------------------------------

enum Segment {
    Name(String),
    Group(Vec<Branch>),
}

type Branch = Vec<Segment>;

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn skip_inline_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() && c != '\n' && c != '\r' {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn skip_ws_for(&mut self, in_brace: bool) {
        if in_brace {
            self.skip_ws();
        } else {
            self.skip_inline_ws();
        }
    }

    fn skip_seps(&mut self) {
        while let Some(c) = self.peek() {
            if c == '\\' || c == '/' {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn parse_spec(&mut self) -> Result<Vec<Branch>, FolderSpecError> {
        let mut branches = Vec::new();
        loop {
            self.skip_ws();
            if self.peek().is_none() {
                break;
            }
            let branch = self.parse_branch(false)?;
            branches.push(branch);
            self.skip_inline_ws();
            match self.peek() {
                Some('|') => {
                    self.bump();
                    self.skip_ws();
                    if self.peek().is_none() {
                        return Err(FolderSpecError::EmptySegment);
                    }
                }
                Some('\n') | Some('\r') => {
                    self.skip_ws();
                    if self.peek().is_none() {
                        break;
                    }
                }
                Some('}') => return Err(FolderSpecError::UnexpectedClosingBrace),
                Some(_) => return Err(FolderSpecError::ExpectedSeparatorAfterBrace),
                None => break,
            }
        }
        Ok(branches)
    }

    fn parse_branch(&mut self, in_brace: bool) -> Result<Branch, FolderSpecError> {
        self.skip_ws_for(in_brace);
        // Strip optional leading slashes so `\folderA\folderB` stays relative to the current dir.
        self.skip_seps();
        self.skip_ws_for(in_brace);

        let mut segs: Branch = Vec::new();

        loop {
            match self.peek() {
                None => break,
                Some('|') | Some('\n') | Some('\r') if !in_brace => break,
                Some(',') | Some('}') if in_brace => break,
                Some('}') => return Err(FolderSpecError::UnexpectedClosingBrace),
                Some('{') => {
                    let group = self.parse_group()?;
                    segs.push(Segment::Group(group));
                    self.skip_ws_for(in_brace);
                    match self.peek() {
                        Some('\\') | Some('/') => {
                            self.skip_seps();
                            self.skip_ws_for(in_brace);
                        }
                        None => break,
                        Some('|') | Some('\n') | Some('\r') if !in_brace => break,
                        Some(',') | Some('}') if in_brace => break,
                        Some('}') => return Err(FolderSpecError::UnexpectedClosingBrace),
                        // Disallow suffix concatenation directly after `}` (e.g. `{a,b}suffix`).
                        Some(_) => return Err(FolderSpecError::ExpectedSeparatorAfterBrace),
                    }
                }
                Some('\\') | Some('/') => {
                    self.skip_seps();
                    self.skip_ws_for(in_brace);
                }
                Some(_) => {
                    let name = self.parse_name(in_brace)?;
                    segs.push(Segment::Name(name));
                    self.skip_ws_for(in_brace);
                    match self.peek() {
                        Some('\\') | Some('/') => {
                            self.skip_seps();
                            self.skip_ws_for(in_brace);
                        }
                        // Allow `subC{a,b}` as shorthand for `subC\{a,b}` (no string concatenation).
                        Some('{') => {}
                        None => break,
                        Some('|') | Some('\n') | Some('\r') if !in_brace => break,
                        Some(',') | Some('}') if in_brace => break,
                        Some('}') => return Err(FolderSpecError::UnexpectedClosingBrace),
                        Some(_) => {}
                    }
                }
            }
        }

        if segs.is_empty() {
            return Err(FolderSpecError::EmptySegment);
        }

        Ok(segs)
    }

    fn parse_group(&mut self) -> Result<Vec<Branch>, FolderSpecError> {
        debug_assert_eq!(self.peek(), Some('{'));
        self.bump(); // consume '{'
        self.skip_ws();

        if self.peek() == Some('}') {
            return Err(FolderSpecError::EmptyBraceGroup);
        }

        let mut branches = Vec::new();
        loop {
            self.skip_ws();
            let branch = self.parse_branch(true)?;
            branches.push(branch);
            self.skip_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {
                    self.bump();
                    break;
                }
                None => return Err(FolderSpecError::UnclosedBrace),
                Some(_) => return Err(FolderSpecError::ExpectedSeparatorAfterBrace),
            }
        }

        Ok(branches)
    }

    fn parse_name(&mut self, in_brace: bool) -> Result<String, FolderSpecError> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            let stop = matches!(c, '\\' | '/' | '{' | '}' | '\n' | '\r')
                || (!in_brace && c == '|')
                || (in_brace && c == ',');
            if stop {
                break;
            }
            self.bump();
        }
        let raw = self.src[start..self.pos].trim();
        if raw.is_empty() {
            return Err(FolderSpecError::EmptySegment);
        }
        if raw == "." || raw == ".." {
            return Err(FolderSpecError::DotSegment(raw.to_string()));
        }
        if let Err(reason) = validate_filename(raw) {
            return Err(FolderSpecError::InvalidName {
                name: raw.to_string(),
                reason,
            });
        }
        Ok(raw.to_string())
    }
}

fn expand_branch(
    branch: &[Segment],
    prefix: &[String],
    out: &mut Vec<Vec<String>>,
) -> Result<(), FolderSpecError> {
    let Some((first, rest)) = branch.split_first() else {
        if out.len() >= MAX_EXPANDED_FOLDERS {
            return Err(FolderSpecError::TooManyFolders {
                limit: MAX_EXPANDED_FOLDERS,
            });
        }
        out.push(prefix.to_vec());
        return Ok(());
    };

    match first {
        Segment::Name(name) => {
            let mut next = prefix.to_vec();
            next.push(name.clone());
            expand_branch(rest, &next, out)
        }
        Segment::Group(group_branches) => {
            for gb in group_branches {
                let mut combined_targets = Vec::new();
                expand_branch(gb, prefix, &mut combined_targets)?;
                for target in combined_targets {
                    expand_branch(rest, &target, out)?;
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_strings(paths: Vec<PathBuf>) -> Vec<String> {
        paths
            .into_iter()
            .map(|p| p.to_string_lossy().replace('/', "\\"))
            .collect()
    }

    #[test]
    fn user_example_expands_cleanly_without_prefix_concat() {
        let spec = r"folderA\folderAA\{subA,subB,subC}|folderB\folderBB\{subA\{subsubA1,subsubA2,subsubA3},subB,subC{subsubC1,subC2,subC3}}";
        let paths = to_strings(parse_folder_spec(spec).unwrap());
        assert_eq!(
            paths,
            vec![
                r"folderA\folderAA\subA",
                r"folderA\folderAA\subB",
                r"folderA\folderAA\subC",
                r"folderB\folderBB\subA\subsubA1",
                r"folderB\folderBB\subA\subsubA2",
                r"folderB\folderBB\subA\subsubA3",
                r"folderB\folderBB\subB",
                r"folderB\folderBB\subC\subsubC1",
                r"folderB\folderBB\subC\subC2",
                r"folderB\folderBB\subC\subC3",
            ]
        );

        let tree = build_folder_tree(&parse_folder_spec(spec).unwrap());
        assert_eq!(tree.len(), 2);
        assert_eq!(count_tree_folders(&tree), 16);
    }

    #[test]
    fn leading_and_trailing_slashes_are_relative() {
        let paths = to_strings(parse_folder_spec(r"\a\b\c\").unwrap());
        assert_eq!(paths, vec![r"a\b\c"]);
    }

    #[test]
    fn group_followed_by_subfolder_expands() {
        let paths = to_strings(parse_folder_spec(r"src\{core,ui}\tests").unwrap());
        assert_eq!(paths, vec![r"src\core\tests", r"src\ui\tests"]);
    }

    #[test]
    fn trims_spaces_around_delimiters_but_keeps_internal_spaces() {
        let paths = to_strings(parse_folder_spec(r"My Project \ { My Docs , My Photos }").unwrap());
        assert_eq!(
            paths,
            vec![r"My Project\My Docs", r"My Project\My Photos"]
        );
    }

    #[test]
    fn rejects_suffix_after_closing_brace() {
        assert_eq!(
            parse_folder_spec(r"sub{a,b}suffix"),
            Err(FolderSpecError::ExpectedSeparatorAfterBrace)
        );
    }

    #[test]
    fn rejects_unbalanced_and_empty_braces() {
        assert_eq!(parse_folder_spec(r"a\{b,c"), Err(FolderSpecError::UnclosedBrace));
        assert_eq!(
            parse_folder_spec(r"a\b}"),
            Err(FolderSpecError::UnexpectedClosingBrace)
        );
        assert_eq!(parse_folder_spec(r"a\{}"), Err(FolderSpecError::EmptyBraceGroup));
    }

    #[test]
    fn rejects_dot_and_invalid_windows_names() {
        assert!(matches!(
            parse_folder_spec(r"a\..\b"),
            Err(FolderSpecError::DotSegment(_))
        ));
        assert!(matches!(
            parse_folder_spec(r"a\CON\b"),
            Err(FolderSpecError::InvalidName {
                reason: RenameError::Reserved,
                ..
            })
        ));
        assert!(matches!(
            parse_folder_spec(r"a\foo?bar"),
            Err(FolderSpecError::InvalidName {
                reason: RenameError::InvalidChars,
                ..
            })
        ));
    }

    #[test]
    fn deduplicates_case_insensitively() {
        let paths = to_strings(parse_folder_spec(r"Docs\Sub|docs\sub").unwrap());
        assert_eq!(paths, vec![r"Docs\Sub"]);
    }

    #[test]
    fn enforces_max_folder_limit() {
        let group = (0..10).map(|i| format!("d{i}")).collect::<Vec<_>>().join(",");
        let spec = format!("{{{group}}}\\{{{group}}}\\{{{group}}}");
        assert_eq!(
            parse_folder_spec(&spec),
            Err(FolderSpecError::TooManyFolders {
                limit: MAX_EXPANDED_FOLDERS
            })
        );
    }

    #[test]
    fn brace_autocomplete_inserts_skips_and_deletes_pairs() {
        // Typing `{` inserts `}` and places cursor inside.
        assert_eq!(
            apply_brace_autocomplete(r"src\", r"src\{"),
            Some((r"src\{}".to_string(), 5))
        );
        // Nested `{` inside existing `{}`.
        assert_eq!(
            apply_brace_autocomplete(r"src\{a}", r"src\{a{}"),
            Some((r"src\{a{}}".to_string(), 7))
        );
        // Overtyping `}` skips over the existing closing brace.
        assert_eq!(
            apply_brace_autocomplete(r"src\{a}", r"src\{a}}"),
            Some((r"src\{a}".to_string(), 7))
        );
        // Backspacing `{` in `{}` removes the matching `}`.
        assert_eq!(
            apply_brace_autocomplete(r"src\{}", r"src\}"),
            Some((r"src\".to_string(), 4))
        );
        // Normal typing does nothing.
        assert_eq!(apply_brace_autocomplete(r"src\{}", r"src\{a}"), None);
    }

    #[test]
    fn tokenizer_marks_rainbow_depths_and_unmatched_braces() {
        let toks = tokenize_folder_spec(r"a\{b{c}}|d");
        let kinds: Vec<FolderTokenKind> = toks.iter().map(|t| t.kind).collect();
        assert_eq!(
            kinds,
            vec![
                FolderTokenKind::Name,
                FolderTokenKind::Separator,
                FolderTokenKind::Brace { depth: 0 },
                FolderTokenKind::Name,
                FolderTokenKind::Brace { depth: 1 },
                FolderTokenKind::Name,
                FolderTokenKind::Brace { depth: 1 },
                FolderTokenKind::Brace { depth: 0 },
                FolderTokenKind::Branch,
                FolderTokenKind::Name,
            ]
        );

        let unmatched = tokenize_folder_spec(r"a\{b");
        assert!(
            unmatched
                .iter()
                .any(|t| t.text == "{" && t.kind == FolderTokenKind::UnmatchedBrace)
        );
    }

    #[test]
    fn newlines_act_as_top_level_branch_separators() {
        let spec = "folderA\\{sub1, sub2}\nfolderB\\{\n  subA,\n  subB\n}\n";
        let paths = to_strings(parse_folder_spec(spec).unwrap());
        assert_eq!(
            paths,
            vec![
                r"folderA\sub1",
                r"folderA\sub2",
                r"folderB\subA",
                r"folderB\subB",
            ]
        );
    }

    #[test]
    fn format_folder_tree_spec_round_trips() {
        let spec = r"folderA\folderAA\{subA,subB}|folderB\{sub1\{deep1,deep2},sub2}";
        let paths = parse_folder_spec(spec).unwrap();
        let tree = build_folder_tree(&paths);
        let formatted = format_folder_tree_spec(&tree);
        assert_eq!(
            formatted,
            "folderA\\folderAA\\{subA,subB}\nfolderB\\{sub1\\{deep1,deep2},sub2}"
        );
        assert_eq!(parse_folder_spec(&formatted).unwrap(), paths);
    }

    #[test]
    fn rename_tree_node_updates_node_and_descendants() {
        let paths = parse_folder_spec(r"src\{core\model,ui}").unwrap();
        let mut tree = build_folder_tree(&paths);
        rename_tree_node(&mut tree, std::path::Path::new(r"src\core"), "engine").unwrap();
        assert_eq!(format_folder_tree_spec(&tree), r"src\{engine\model,ui}");
        assert_eq!(tree[0].children[0].children[0].rel_path, PathBuf::from(r"src\engine\model"));
    }
}
