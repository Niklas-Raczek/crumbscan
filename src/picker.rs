//! Chooses which pages are opened in the browser.

use crate::browser::Visit;
use crate::crawl::Page;
use std::collections::{BTreeMap, HashMap, HashSet};
use url::Url;

/// How many pages with the same layout `fast` checks.
const FAST_SAMPLES: usize = 3;

#[derive(Debug)]
pub(crate) struct Picker {
    fast: bool,
    done: HashSet<Url>,
    /// How often was a layout taken? Key: (path, fingerprint)
    seen: HashMap<(Option<String>, u64), usize>,
    fingerprints: HashSet<u64>,
}

impl Picker {
    pub(crate) fn new(fast: bool) -> Self {
        Self {
            fast,
            done: HashSet::new(),
            seen: HashMap::new(),
            fingerprints: HashSet::new(),
        }
    }

    /// Returns all pages that are new and need a browser visit of their own.
    pub(crate) fn pick(&mut self, pages: &BTreeMap<Url, Page>) -> Vec<Visit> {
        let mut batch = Vec::new();
        for (url, page) in pages {
            if !self.done.insert(url.clone()) {
                continue;
            }
            // Variants like ?sort=price need no visit of their own as long as they have the same
            // scripts and embedded content as the same page without parameters.
            let (path, limit) = if self.fast {
                (None, FAST_SAMPLES)
            } else {
                (Some(url.path().to_owned()), 1)
            };
            let count = self.seen.entry((path, page.fingerprint)).or_default();
            if *count < limit {
                *count += 1;
                batch.push(Visit {
                    url: url.clone(),
                    is_sample: self.fingerprints.insert(page.fingerprint),
                });
            }
        }
        batch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crawl::Source;
    use std::collections::BTreeSet;

    fn pages(list: &[(&str, u64)]) -> BTreeMap<Url, Page> {
        list.iter()
            .map(|(path, fingerprint)| {
                let url = Url::parse("https://a.test").unwrap().join(path).unwrap();
                let page = Page {
                    source: Source::Link,
                    found_on: None,
                    base: url.clone(),
                    refs: BTreeSet::new(),
                    fingerprint: *fingerprint,
                };
                (url, page)
            })
            .collect()
    }

    #[test]
    fn variants_are_scanned_only_if_they_differ() {
        let pages = pages(&[("/p?a=1", 1), ("/p?a=2", 1), ("/p?a=3", 2), ("/q", 1)]);
        let mut picker = Picker::new(false);
        let batch = picker.pick(&pages);
        assert_eq!(batch.len(), 3);
        assert_eq!(batch.iter().filter(|visit| visit.is_sample).count(), 2);
        assert!(picker.pick(&pages).is_empty(), "nothing is checked twice");
    }

    #[test]
    fn fast_mode_takes_three_samples() {
        let pages = pages(&[("/a", 1), ("/b", 1), ("/c", 1), ("/d", 1), ("/e", 2)]);
        assert_eq!(Picker::new(true).pick(&pages).len(), 4);
    }
}
