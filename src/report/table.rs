//! Two small containers that keep even the report of a huge website small.

use serde::{Serialize, Serializer};
use std::collections::HashMap;
use std::hash::Hash;

/// Protects the memory against websites that invent new names endlessly.
const MAX_ROWS: usize = 50_000;

/// Rows with a unique key. The position of a row is its ID and never changes.
#[derive(Debug)]
pub(super) struct Table<K, V> {
    ids: HashMap<K, usize>,
    rows: Vec<V>,
    is_truncated: bool,
}

impl<K, V> Default for Table<K, V> {
    fn default() -> Self {
        Self {
            ids: HashMap::new(),
            rows: Vec::new(),
            is_truncated: false,
        }
    }
}

impl<K: Eq + Hash, V> Table<K, V> {
    /// Returns the row with this key and creates it if necessary. `None`: the table is full.
    pub(super) fn entry(&mut self, key: K, new: impl FnOnce() -> V) -> Option<(usize, &mut V)> {
        let next = self.rows.len();
        let id = if let Some(id) = self.ids.get(&key) {
            *id
        } else if next < MAX_ROWS {
            self.ids.insert(key, next);
            self.rows.push(new());
            next
        } else {
            self.is_truncated = true;
            return None;
        };
        Some((id, self.rows.get_mut(id)?))
    }

    pub(super) fn find(&self, key: &K) -> Option<&V> {
        self.rows.get(*self.ids.get(key)?)
    }

    pub(super) fn contains(&self, key: &K) -> bool {
        self.ids.contains_key(key)
    }
}

impl<K, V> Table<K, V> {
    pub(super) fn get(&self, id: usize) -> Option<&V> {
        self.rows.get(id)
    }

    pub(super) fn get_mut(&mut self, id: usize) -> Option<&mut V> {
        self.rows.get_mut(id)
    }

    pub(super) fn rows(&self) -> &[V] {
        &self.rows
    }

    pub(super) fn rows_mut(&mut self) -> &mut [V] {
        &mut self.rows
    }

    /// Did something not fit in?
    pub(super) fn is_truncated(&self) -> bool {
        self.is_truncated
    }
}

/// A set of pages, with one bit per page ID.
#[derive(Debug, Clone, Default)]
pub(super) struct PageSet(Vec<u64>);

impl PageSet {
    pub(super) fn insert(&mut self, page: usize) {
        let block = page / 64;
        if self.0.len() <= block {
            self.0.resize(block + 1, 0);
        }
        if let Some(bits) = self.0.get_mut(block) {
            *bits |= 1 << (page % 64);
        }
    }

    pub(super) fn len(&self) -> usize {
        self.0.iter().map(|bits| bits.count_ones() as usize).sum()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = usize> {
        self.0.iter().enumerate().flat_map(|(block, bits)| {
            (0..64)
                .filter(move |bit| bits & (1 << bit) != 0)
                .map(move |bit| block * 64 + bit)
        })
    }
}

impl Serialize for PageSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_sets_remember_exactly_what_was_added() {
        let mut pages = PageSet::default();
        for page in [130, 0, 63, 64, 130] {
            pages.insert(page);
        }
        assert_eq!(pages.len(), 4);
        assert_eq!(serde_json::to_string(&pages).unwrap(), "[0,63,64,130]");
    }

    #[test]
    fn a_full_table_says_so() {
        let mut table = Table::default();
        for key in 0..MAX_ROWS {
            assert_eq!(table.entry(key, || key).unwrap().0, key);
        }
        assert!(!table.is_truncated());
        assert!(table.entry(MAX_ROWS, || 0).is_none());
        assert!(table.entry(5, || 0).is_some());
        assert!(table.is_truncated());
    }
}
