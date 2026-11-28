//! Counting files per folder in the background, so the tree can show sizes without
//! making the user wait.

use crate::{
    ui::thousands,
    walk::{self, Rules},
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

/// A count stops after this long and shows "N+ files"; a folder with hundreds of
/// thousands of files is big enough to know about without an exact number.
const BUDGET: Duration = Duration::from_secs(3);
const WORKERS: usize = 2;

/// Counts files the indexer would visit, giving up after `budget`.
/// Returns (count, complete).
fn count_files(root: &Path, rules: &Rules, budget: Duration) -> (usize, bool) {
    let start = Instant::now();
    let mut count = 0;
    for item in walk::walk(root, rules) {
        if matches!(item, walk::Item::File(_)) {
            count += 1;
            if count % 256 == 0 && start.elapsed() > budget {
                return (count, false);
            }
        }
    }
    (count, true)
}

/// Background threads counting files for folders as they come into view.
pub(super) struct Counter {
    queue: mpsc::Sender<PathBuf>,
    results: mpsc::Receiver<(PathBuf, usize, bool)>,
    requested: HashSet<PathBuf>,
    /// Finished counts: (files, complete).
    pub counts: HashMap<PathBuf, (usize, bool)>,
}

impl Counter {
    pub(super) fn new(rules: &Rules) -> Self {
        let (queue, jobs) = mpsc::channel::<PathBuf>();
        let (done, results) = mpsc::channel();
        let jobs = Arc::new(Mutex::new(jobs));
        for _ in 0..WORKERS {
            let (jobs, done, rules) = (jobs.clone(), done.clone(), rules.clone());
            thread::spawn(move || {
                // Exits when the counter (and with it the queue) is dropped.
                while let Some(path) = jobs.lock().ok().and_then(|j| j.recv().ok()) {
                    let (n, complete) = count_files(&path, &rules, BUDGET);
                    if done.send((path, n, complete)).is_err() {
                        return;
                    }
                }
            });
        }
        Self {
            queue,
            results,
            requested: HashSet::new(),
            counts: HashMap::new(),
        }
    }

    /// Queues `path` for counting, once.
    pub(super) fn request(&mut self, path: &Path) {
        if self.requested.insert(path.to_owned()) {
            let _ = self.queue.send(path.to_owned());
        }
    }

    /// Collects counts that finished since the last call.
    pub(super) fn receive(&mut self) {
        while let Ok((path, n, complete)) = self.results.try_recv() {
            self.counts.insert(path, (n, complete));
        }
    }

    /// The count only if it finished.
    pub(super) fn complete(&self, path: &Path) -> Option<usize> {
        self.counts.get(path).filter(|c| c.1).map(|c| c.0)
    }

    /// "…" while counting, "1,234 files", or "1,234+ files" if it gave up.
    pub(super) fn label(&self, path: &Path) -> String {
        match self.counts.get(path) {
            None => "…".to_owned(),
            Some((n, true)) => format!("{} files", thousands(*n)),
            Some((n, false)) => format!("{}+ files", thousands(*n)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_what_the_indexer_would_walk() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["a.md", "b/c.md", "node_modules/x.js", ".hidden"] {
            let path = dir.path().join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        assert_eq!(
            count_files(dir.path(), &Rules::default(), BUDGET),
            (2, true)
        );

        let mut counter = Counter::new(&Rules::default());
        assert_eq!(counter.label(dir.path()), "…");
        counter.request(dir.path());
        let deadline = Instant::now() + Duration::from_secs(5);
        while counter.complete(dir.path()).is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
            counter.receive();
        }
        assert_eq!(counter.label(dir.path()), "2 files");
    }
}
