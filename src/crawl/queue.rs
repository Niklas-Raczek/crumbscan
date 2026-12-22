//! The queue of addresses that have not been visited yet.

use super::Source;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use url::Url;

/// We remember no more addresses than this. Protects against endlessly generated links.
const MAX_KNOWN: usize = 500_000;

/// The order of the fields is the order of processing: new addresses first, then those with
/// few parameters, then taking turns between the sections of the website. That way all kinds
/// of pages are covered even if a limit applies.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Job {
    /// The website has refused this address before.
    pub(super) is_second_try: bool,
    params: usize,
    /// The position of this address within its section
    rank: usize,
    sequence: usize,
    pub(super) url: Url,
    pub(super) source: Source,
    pub(super) found_on: Option<Url>,
}

#[derive(Debug)]
pub(super) struct Queue {
    // BinaryHeap returns the largest element first, `Reverse` turns that around.
    jobs: BinaryHeap<Reverse<Job>>,
    known: HashSet<Url>,
    /// Addresses per section, which is the first part of the path (/product/...)
    sections: HashMap<String, usize>,
    /// How many variants (?page=2&sort=...) of a path have been taken?
    variants: HashMap<String, usize>,
    max_variants: usize,
    pub(super) skipped_variants: usize,
}

impl Queue {
    pub(super) fn new(max_variants: usize) -> Self {
        Self {
            jobs: BinaryHeap::new(),
            known: HashSet::new(),
            sections: HashMap::new(),
            variants: HashMap::new(),
            max_variants,
            skipped_variants: 0,
        }
    }

    /// Remembers the address. `false` if it was known already.
    pub(super) fn remember(&mut self, url: &Url) -> bool {
        self.known.len() < MAX_KNOWN && self.known.insert(url.clone())
    }

    pub(super) fn push(&mut self, url: Url, source: Source, found_on: Option<Url>) {
        let section = url.path().split('/').nth(1).unwrap_or_default();
        let count = self.sections.entry(section.to_owned()).or_default();
        let rank = *count;
        *count += 1;
        self.jobs.push(Reverse(Job {
            is_second_try: false,
            params: url.query_pairs().count(),
            rank,
            sequence: self.known.len(),
            url,
            source,
            found_on,
        }));
    }

    /// Puts a refused address at the very end, once.
    pub(super) fn postpone(&mut self, job: Job) {
        if !job.is_second_try {
            self.jobs.push(Reverse(Job {
                is_second_try: true,
                ..job
            }));
        }
    }

    pub(super) fn pop(&mut self) -> Option<Job> {
        while let Some(Reverse(job)) = self.jobs.pop() {
            // Filters and sort orders result in endless combinations.
            if job.url.query().is_some() && !job.is_second_try {
                let count = self.variants.entry(job.url.path().to_owned()).or_default();
                if *count >= self.max_variants {
                    self.skipped_variants += 1;
                    continue;
                }
                *count += 1;
            }
            return Some(job);
        }
        None
    }

    pub(super) fn len(&self) -> usize {
        self.jobs.len()
    }

    /// How many known addresses were never requested? Guessed ones may not even exist.
    pub(super) fn count_untried(&self) -> usize {
        let jobs = self.jobs.iter();
        jobs.filter(|Reverse(job)| !job.is_second_try && job.source != Source::Guess)
            .count()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.jobs.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(queue: &mut Queue, path: &str) {
        let url = Url::parse("https://a.test").unwrap().join(path).unwrap();
        if queue.remember(&url) {
            queue.push(url, Source::Link, None);
        }
    }

    #[test]
    fn few_parameters_first_and_variants_limited() {
        let mut queue = Queue::new(2);
        for path in ["/p?a=1&b=1", "/p?a=1", "/p?a=2", "/x", "/x"] {
            push(&mut queue, path);
        }
        let order: Vec<String> = std::iter::from_fn(|| queue.pop())
            .map(|job| job.url.to_string())
            .collect();
        assert_eq!(
            order,
            [
                "https://a.test/x",
                "https://a.test/p?a=1",
                "https://a.test/p?a=2"
            ]
        );
        assert_eq!(queue.skipped_variants, 1);
    }

    #[test]
    fn refused_addresses_get_one_more_try_at_the_end() {
        let mut queue = Queue::new(9);
        for path in ["/a", "/b?x=1"] {
            push(&mut queue, path);
        }
        let refused = queue.pop().unwrap();
        queue.postpone(refused);
        assert_eq!((queue.len(), queue.count_untried()), (2, 1));
        assert_eq!(queue.pop().unwrap().url.path(), "/b");
        let again = queue.pop().unwrap();
        assert_eq!(again.url.path(), "/a");
        queue.postpone(again);
        assert!(queue.is_empty());
    }

    #[test]
    fn sections_take_turns() {
        let mut queue = Queue::new(9);
        for path in ["/jobs/1", "/jobs/2", "/jobs/3", "/shoes/1", "/shoes/2"] {
            push(&mut queue, path);
        }
        let order: Vec<String> = std::iter::from_fn(|| queue.pop())
            .map(|job| job.url.path().to_owned())
            .collect();
        assert_eq!(
            order,
            ["/jobs/1", "/shoes/1", "/jobs/2", "/shoes/2", "/jobs/3"]
        );
    }
}
