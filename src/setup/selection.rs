//! Which folders the tree says to search.
//!
//! A selection is a set of ticked roots and a set of excluded folders. Whether a folder
//! is searched is decided by its nearest ancestor (or itself) that is ticked, excluded,
//! or skipped by default. Keeping only the decisions, not one flag per folder, is what
//! lets a single tick cover a whole home folder.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Selection {
    pub roots: BTreeSet<PathBuf>,
    pub excludes: BTreeSet<PathBuf>,
    /// Skipped by default (build folders, bundles, `.roveignore`); ticking one makes it
    /// a root of its own.
    pub blocked: BTreeSet<PathBuf>,
}

impl Selection {
    /// The decision that applies to `path`: searched, not searched, or no opinion.
    fn nearest(&self, path: &Path) -> Option<bool> {
        path.ancestors().find_map(|a| {
            if self.roots.contains(a) {
                Some(true)
            } else if self.excludes.contains(a) || self.blocked.contains(a) {
                Some(false)
            } else {
                None
            }
        })
    }

    pub(super) fn included(&self, path: &Path) -> bool {
        self.nearest(path) == Some(true)
    }

    /// Searched, but with something excluded inside (or the reverse).
    pub(super) fn partial(&self, path: &Path) -> bool {
        let inside = |set: &BTreeSet<PathBuf>| set.iter().any(|p| p != path && p.starts_with(path));
        if self.included(path) {
            inside(&self.excludes)
        } else {
            inside(&self.roots)
        }
    }

    /// Flips `path`; choices made inside it are superseded.
    pub(super) fn toggle(&mut self, path: &Path) {
        if self.included(path) {
            if !self.roots.remove(path) {
                self.excludes.insert(path.to_owned());
            }
        } else if !self.excludes.remove(path) {
            self.roots.insert(path.to_owned());
        }
        self.roots.retain(|p| p == path || !p.starts_with(path));
        self.excludes.retain(|p| p == path || !p.starts_with(path));
        self.normalize();
    }

    /// Drops choices that repeat what their parent already decides. A ticked folder
    /// that is skipped by default stays: its tick is the override.
    fn normalize(&mut self) {
        let parent = |s: &Self, p: &Path| p.parent().and_then(|q| s.nearest(q));
        for x in self.excludes.clone() {
            if parent(self, &x) != Some(true) {
                self.excludes.remove(&x);
            }
        }
        for r in self.roots.clone() {
            if parent(self, &r) == Some(true) && !self.blocked.contains(&r) {
                self.roots.remove(&r);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn unticking_inside_a_ticked_folder_excludes_it_and_ticking_again_restores_it() {
        let mut s = Selection::default();
        s.toggle(&p("/h/Home"));
        s.toggle(&p("/h/Home/Rove"));
        assert!(s.included(&p("/h/Home/Notes/a")));
        assert!(!s.included(&p("/h/Home/Rove/src")));
        assert!(s.partial(&p("/h/Home")));
        assert_eq!(s.excludes, [p("/h/Home/Rove")].into());

        s.toggle(&p("/h/Home/Rove"));
        assert!(s.included(&p("/h/Home/Rove/src")));
        assert!(s.excludes.is_empty());
    }

    #[test]
    fn ticking_a_parent_supersedes_choices_inside_it() {
        let mut s = Selection::default();
        s.toggle(&p("/h/Home/A"));
        s.toggle(&p("/h/Home/B"));
        s.toggle(&p("/h/Home"));
        assert_eq!(s.roots, [p("/h/Home")].into());
        // Unticking the root drops its exclusions with it.
        s.toggle(&p("/h/Home/A"));
        s.toggle(&p("/h/Home"));
        assert_eq!(s, Selection::default());
    }

    #[test]
    fn a_folder_inside_an_excluded_one_can_be_ticked() {
        let mut s = Selection::default();
        s.toggle(&p("/h/Home"));
        s.toggle(&p("/h/Home/Rove"));
        s.toggle(&p("/h/Home/Rove/docs"));
        assert!(s.included(&p("/h/Home/Rove/docs/x")));
        assert!(!s.included(&p("/h/Home/Rove/src")));
    }

    #[test]
    fn a_skipped_folder_is_out_until_ticked_and_its_tick_survives() {
        let mut s = Selection {
            blocked: [p("/h/Code/node_modules")].into(),
            ..Selection::default()
        };
        s.toggle(&p("/h/Code"));
        assert!(!s.included(&p("/h/Code/node_modules/x")));
        s.toggle(&p("/h/Code/node_modules"));
        s.toggle(&p("/h/Code/src"));
        assert!(s.included(&p("/h/Code/node_modules/x")));
        assert_eq!(s.roots, [p("/h/Code"), p("/h/Code/node_modules")].into());
    }
}
