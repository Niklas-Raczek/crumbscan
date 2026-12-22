//! Remembers when which row of the report changed last. This way a viewer first gets
//! everything and after that only what is new since their last state.

use std::collections::{BTreeMap, HashMap};

/// A row of the report, by its ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Key {
    Host(usize),
    Resource(usize),
    Cookie(usize),
    Storage(usize),
    ApiCall(usize),
    Page(usize),
    Event(u64),
}

#[derive(Debug, Default)]
pub(super) struct Journal {
    revision: u64,
    latest: HashMap<Key, u64>,
    /// Every row is in here exactly once, with its latest change.
    order: BTreeMap<u64, Key>,
}

impl Journal {
    pub(super) fn touch(&mut self, key: Key) {
        self.revision += 1;
        if let Some(old) = self.latest.insert(key, self.revision) {
            self.order.remove(&old);
        }
        self.order.insert(self.revision, key);
    }

    pub(super) fn forget(&mut self, key: Key) {
        if let Some(old) = self.latest.remove(&key) {
            self.order.remove(&old);
        }
    }

    pub(super) fn revision(&self) -> u64 {
        self.revision
    }

    /// Everything that changed after the state `revision`, oldest first.
    pub(super) fn since(&self, revision: u64) -> impl Iterator<Item = Key> {
        self.order
            .range(revision.saturating_add(1)..)
            .map(|(_, key)| *key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewers_get_only_what_is_new_to_them() {
        let (a, b, c) = (Key::Host(1), Key::Host(2), Key::Page(1));
        let mut journal = Journal::default();
        journal.touch(a);
        journal.touch(b);
        let seen = journal.revision();
        journal.touch(a);
        journal.touch(c);
        journal.touch(a);
        let keys = |since| journal.since(since).collect::<Vec<_>>();
        assert_eq!(keys(seen), [c, a]);
        assert_eq!(keys(0), [b, c, a]);
        assert_eq!(keys(journal.revision()).len(), 0);
        assert_eq!(keys(u64::MAX).len(), 0);
    }
}
