//! Past searches, walked with ↑/↓ on an empty query.

use std::path::PathBuf;

const HISTORY_LIMIT: usize = 500;

/// Past searches, oldest first, persisted one per line in the data directory.
#[derive(Default)]
pub(super) struct History {
    pub(super) entries: Vec<String>,
    path: Option<PathBuf>,
}

impl History {
    pub(super) fn load(path: PathBuf) -> Self {
        let entries = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_owned)
            .collect();
        Self {
            entries,
            path: Some(path),
        }
    }

    /// Remembers a search as the most recent entry, without duplicates.
    pub(super) fn record(&mut self, query: &str) {
        let query = query.trim();
        if query.is_empty() {
            return;
        }
        self.entries.retain(|e| e != query);
        self.entries.push(query.to_owned());
        let excess = self.entries.len().saturating_sub(HISTORY_LIMIT);
        self.entries.drain(..excess);
        if let Some(path) = &self.path {
            let _ = std::fs::write(path, self.entries.join("\n") + "\n");
        }
    }

    pub(super) fn older(&self, current: Option<usize>) -> Option<usize> {
        match current {
            None => self.entries.len().checked_sub(1),
            Some(i) => Some(i.saturating_sub(1)),
        }
    }

    /// The next newer entry, or None when stepping past the newest.
    pub(super) fn newer(&self, current: usize) -> Option<usize> {
        (current + 1 < self.entries.len()).then_some(current + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_dedupes_caps_and_walks() {
        let mut h = History::default();
        for q in ["lease", "  ", "cv", "lease"] {
            h.record(q);
        }
        assert_eq!(h.entries, ["cv", "lease"]);
        assert_eq!(h.older(None), Some(1));
        assert_eq!(h.older(Some(1)), Some(0));
        assert_eq!(h.older(Some(0)), Some(0));
        assert_eq!(h.newer(0), Some(1));
        assert_eq!(h.newer(1), None);
        for i in 0..HISTORY_LIMIT + 10 {
            h.record(&i.to_string());
        }
        assert_eq!(h.entries.len(), HISTORY_LIMIT);
        assert_eq!(h.entries.last().unwrap(), &(HISTORY_LIMIT + 9).to_string());
    }
}
