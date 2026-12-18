use std::cmp::Ordering;
use std::sync::OnceLock;

use crate::{FileEntry, SortField, SortOrder};

static CHAR_COLLATOR: OnceLock<fn(char, char) -> Ordering> = OnceLock::new();

/// Install a platform character collator (e.g. Windows NLS `LCMapStringEx`) for
/// ordering non-ASCII characters among themselves.
pub fn set_char_collator(collate: fn(char, char) -> Ordering) {
    let _ = CHAR_COLLATOR.set(collate);
}

/// Windows Explorer–style logical comparison: case-insensitive, digit runs compared
/// numerically ("file2" < "file10"), allocation-free on the ASCII fast path.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        return natural_ascii(a.as_bytes(), b.as_bytes()).then_with(|| a.cmp(b));
    }

    let mut ai = a.char_indices().peekable();
    let mut bi = b.char_indices().peekable();

    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some((ap, ac)), Some((bp, bc))) => {
                if ac.is_ascii_digit() && bc.is_ascii_digit() {
                    let a_end = take_digits(a, &mut ai, ap);
                    let b_end = take_digits(b, &mut bi, bp);
                    let ord = cmp_digits(&a.as_bytes()[ap..a_end], &b.as_bytes()[bp..b_end]);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    continue;
                }
                ai.next();
                bi.next();
                let ord = cmp_chars_ci(ac, bc);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

fn take_digits(s: &str, iter: &mut std::iter::Peekable<std::str::CharIndices<'_>>, start: usize) -> usize {
    let mut end = start;
    while let Some(&(pos, ch)) = iter.peek() {
        if !ch.is_ascii_digit() {
            break;
        }
        iter.next();
        end = pos + ch.len_utf8();
    }
    let _ = s;
    end
}

fn natural_ascii(a: &[u8], b: &[u8]) -> Ordering {
    let mut i = 0;
    let mut j = 0;
    while i < a.len() && j < b.len() {
        let ca = a[i];
        let cb = b[j];
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let a_start = i;
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            let b_start = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let ord = cmp_digits(&a[a_start..i], &b[b_start..j]);
            if ord != Ordering::Equal {
                return ord;
            }
            continue;
        }
        let ord = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
        if ord != Ordering::Equal {
            return ord;
        }
        i += 1;
        j += 1;
    }
    a.len().cmp(&b.len())
}

/// Compare two ASCII digit runs numerically without integer overflow.
fn cmp_digits(x: &[u8], y: &[u8]) -> Ordering {
    let x_trim = strip_leading_zeros(x);
    let y_trim = strip_leading_zeros(y);
    x_trim
        .len()
        .cmp(&y_trim.len())
        .then_with(|| x_trim.cmp(y_trim))
        // Tie-break equal numeric values by shorter raw run (Explorer puts "2" before "02").
        .then_with(|| x.len().cmp(&y.len()))
}

fn strip_leading_zeros(bytes: &[u8]) -> &[u8] {
    let first_nonzero = bytes.iter().position(|&b| b != b'0').unwrap_or(bytes.len());
    &bytes[first_nonzero..]
}

fn cmp_chars_ci(a: char, b: char) -> Ordering {
    // Total-order guard: ASCII always orders before non-ASCII; platform collator is
    // invoked only when both characters are non-ASCII so sort_unstable_by never sees cycles.
    match (a.is_ascii(), b.is_ascii()) {
        (true, true) => return a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()),
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        (false, false) => {
            if let Some(collate) = CHAR_COLLATOR.get() {
                return collate(a, b);
            }
        }
    }
    let mut la = a.to_lowercase();
    let mut lb = b.to_lowercase();
    loop {
        match (la.next(), lb.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) => {
                let ord = ca.cmp(&cb);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Sort entries in place with folders first and natural name tie-breaking.
pub fn sort_entries(entries: &mut [FileEntry], field: SortField, order: SortOrder) {
    entries.sort_unstable_by(|a, b| {
        let dir_ord = b.is_dir().cmp(&a.is_dir());
        if dir_ord != Ordering::Equal {
            return dir_ord;
        }
        let primary = match field {
            SortField::Name => natural_cmp(a.shown_name(), b.shown_name()),
            SortField::Modified => a.modified_ms().cmp(&b.modified_ms()),
            SortField::Created => a.created_ms().cmp(&b.created_ms()),
            SortField::Type => a
                .extension()
                .unwrap_or("")
                .cmp(b.extension().unwrap_or("")),
            SortField::Size => a
                .size_bytes_value()
                .unwrap_or(0)
                .cmp(&b.size_bytes_value().unwrap_or(0)),
        };
        let directed = match order {
            SortOrder::Asc => primary,
            SortOrder::Desc => primary.reverse(),
        };
        directed.then_with(|| natural_cmp(a.shown_name(), b.shown_name()))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EntryKind;
    use std::path::PathBuf;

    #[test]
    fn natural_cmp_orders_numbers_logically() {
        assert_eq!(natural_cmp("file2.txt", "file10.txt"), Ordering::Less);
        assert_eq!(natural_cmp("Item 100", "item 20"), Ordering::Greater);
        assert_eq!(natural_cmp("a2", "a02"), Ordering::Less);
        assert_eq!(
            natural_cmp("99999999999999999999999", "100000000000000000000000"),
            Ordering::Less
        );
    }

    #[test]
    fn natural_cmp_handles_unicode() {
        assert_eq!(natural_cmp("über2", "Über10"), Ordering::Less);
    }

    #[test]
    fn sort_entries_puts_folders_first() {
        let mut entries = vec![
            FileEntry::new("b2.txt", PathBuf::from(r"C:\b2.txt"), EntryKind::File),
            FileEntry::new("z-folder", PathBuf::from(r"C:\z-folder"), EntryKind::Directory),
            FileEntry::new("b10.txt", PathBuf::from(r"C:\b10.txt"), EntryKind::File),
            FileEntry::new("a-folder", PathBuf::from(r"C:\a-folder"), EntryKind::Directory),
        ];
        sort_entries(&mut entries, SortField::Name, SortOrder::Asc);
        let names: Vec<&str> = entries.iter().map(FileEntry::name).collect();
        assert_eq!(names, vec!["a-folder", "z-folder", "b2.txt", "b10.txt"]);
    }
}
