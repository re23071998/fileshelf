use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::LPARAM;
use windows::Win32::Globalization::{LCMAP_SORTKEY, LCMapStringEx, NORM_IGNORECASE};
use windows::core::PCWSTR;

fn sort_key_for_char(c: char) -> Rc<[u8]> {
    thread_local! {
        static CACHE: RefCell<HashMap<char, Rc<[u8]>>> = RefCell::new(HashMap::new());
    }

    CACHE.with(|cache| {
        if let Some(existing) = cache.borrow().get(&c) {
            return Rc::clone(existing);
        }

        let mut utf16 = [0u16; 2];
        let encoded = c.encode_utf16(&mut utf16);
        let mut out_words = [0u16; 32];

        // Passing NULL for lplocalename selects LOCALE_NAME_USER_DEFAULT.
        let bytes_written = unsafe {
            LCMapStringEx(
                PCWSTR::null(),
                LCMAP_SORTKEY | NORM_IGNORECASE.0,
                encoded,
                Some(&mut out_words),
                None,
                None,
                LPARAM(0),
            )
        };

        let key: Rc<[u8]> = if bytes_written > 0 {
            let n = (bytes_written as usize).min(out_words.len() * 2);
            let raw = unsafe { std::slice::from_raw_parts(out_words.as_ptr() as *const u8, n) };
            Rc::from(raw)
        } else {
            Rc::from(c.to_string().as_bytes())
        };

        let mut map = cache.borrow_mut();
        if map.len() >= 4096 {
            map.clear();
        }
        map.insert(c, Rc::clone(&key));
        key
    })
}

/// Compare two non-ASCII characters using Windows' user-locale NLS sort keys.
pub fn compare_chars(a: char, b: char) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    sort_key_for_char(a).cmp(&sort_key_for_char(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nls_collator_is_consistent_and_case_insensitive() {
        assert_eq!(compare_chars('ä', 'Ä'), Ordering::Equal);
        assert_eq!(compare_chars('ü', 'Ü'), Ordering::Equal);
        let ord = compare_chars('ä', 'ö');
        assert_eq!(compare_chars('ö', 'ä'), ord.reverse());
    }
}
