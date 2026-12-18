use std::collections::HashMap;

pub const DEFAULT_BUDGET_BYTES: usize = 64 * 1024 * 1024;
const NOMINAL_ENTRY_BYTES: usize = 16 * 1024;

/// Tracks approximate byte usage and recency of cached icons/thumbnails,
/// returning least-recently-used keys to evict when the budget is exceeded.
#[derive(Debug)]
pub struct ThumbLru {
    budget_bytes: usize,
    total_bytes: usize,
    clock: u64,
    entries: HashMap<String, (usize, u64)>,
}

impl ThumbLru {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes: budget_bytes.max(1024 * 1024),
            total_bytes: 0,
            clock: 0,
            entries: HashMap::new(),
        }
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn touch(&mut self, key: &str) {
        if let Some((_, stamp)) = self.entries.get_mut(key) {
            self.clock += 1;
            *stamp = self.clock;
        }
    }

    /// Record `key` with `raw_bytes` and return any evicted keys needed to bring
    /// usage down to 90% of the budget.
    pub fn insert(&mut self, key: String, raw_bytes: usize) -> Vec<String> {
        let weight = raw_bytes.max(NOMINAL_ENTRY_BYTES);
        self.clock += 1;
        let stamp = self.clock;

        if let Some((old_weight, old_stamp)) = self.entries.get_mut(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(*old_weight) + weight;
            *old_weight = weight;
            *old_stamp = stamp;
        } else {
            self.total_bytes += weight;
            self.entries.insert(key, (weight, stamp));
        }

        if self.total_bytes <= self.budget_bytes {
            return Vec::new();
        }

        let target = (self.budget_bytes * 9) / 10;
        let mut by_age: Vec<(u64, String, usize)> = self
            .entries
            .iter()
            .map(|(k, &(w, s))| (s, k.clone(), w))
            .collect();
        by_age.sort_unstable_by_key(|(stamp, _, _)| *stamp);

        let mut evicted = Vec::new();
        for (_, k, w) in by_age {
            if self.total_bytes <= target {
                break;
            }
            if self.entries.remove(&k).is_some() {
                self.total_bytes = self.total_bytes.saturating_sub(w);
                evicted.push(k);
            }
        }
        evicted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_oldest_entries_when_over_budget() {
        let mut lru = ThumbLru::new(1024 * 1024); // 1 MB
        assert!(lru.insert("a".into(), 400 * 1024).is_empty());
        assert!(lru.insert("b".into(), 400 * 1024).is_empty());
        lru.touch("a"); // "b" is now oldest
        let evicted = lru.insert("c".into(), 400 * 1024);
        assert_eq!(evicted, vec!["b".to_string()]);
        assert!(lru.total_bytes() <= 1024 * 1024);
    }
}
