//! Which files under the chosen folders are indexed.
//!
//! Skipped: hidden entries, anything a `.gitignore` (or `.ignore`, or the global git
//! excludes file) ignores, dependency and build folders, app and library bundles,
//! `~/Library`, Rove's own data directory, and folders the user excluded in setup.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Bundles are folders that macOS presents as single files; their contents are
/// implementation details, not documents.
const BUNDLES: &[&str] = &[
    ".app",
    ".bundle",
    ".framework",
    ".photoslibrary",
    ".musiclibrary",
    ".tvlibrary",
    ".xcarchive",
];

/// Folder names that are never indexed, wherever they appear.
pub fn skipped(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.starts_with('.')
        || matches!(name.as_ref(), "node_modules" | "target" | "__pycache__")
        || BUNDLES.iter().any(|b| name.ends_with(b))
}

/// One step of a walk.
#[derive(Debug, PartialEq)]
pub enum Item {
    File(PathBuf),
    /// A folder that could not be read. Its previously indexed files must be kept,
    /// not treated as deleted.
    Unreadable(PathBuf, String),
}

#[derive(Clone, Debug, Default)]
pub struct Rules {
    /// Never descended into (the data directory, `~/Library`, user exclusions).
    pub excluded: Vec<PathBuf>,
}

impl Rules {
    /// Rules for indexing: user exclusions plus the data directory and `~/Library`.
    pub fn new(data: &Path, mut excluded: Vec<PathBuf>) -> Self {
        excluded.push(data.to_owned());
        if let Some(home) = std::env::var_os("HOME") {
            excluded.push(PathBuf::from(home).join("Library"));
        }
        Self { excluded }
    }
    pub fn excludes(&self, path: &Path) -> bool {
        self.excluded.iter().any(|x| path.starts_with(x))
    }
}

/// Walks `root` in a stable order, without following symlinks.
pub fn walk(root: &Path, rules: &Rules) -> impl Iterator<Item = Item> {
    let rules = Arc::new(rules.clone());
    let root_owned = root.to_owned();
    ignore::WalkBuilder::new(root)
        .standard_filters(true)
        .require_git(false)
        .follow_links(false)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(move |e| {
            e.path() == root_owned || (!skipped(e.file_name()) && !rules.excludes(e.path()))
        })
        .build()
        .filter_map(|entry| match entry {
            Ok(e) if e.file_type().is_some_and(|t| t.is_file()) => Some(Item::File(e.into_path())),
            Ok(_) => None,
            Err(e) => error_path(&e).map(|p| Item::Unreadable(p, e.to_string())),
        })
}

/// The folder an error is about. Errors without a path (such as a malformed line in
/// an ignore file) do not affect which files exist and are dropped.
fn error_path(e: &ignore::Error) -> Option<PathBuf> {
    match e {
        ignore::Error::WithPath { path, .. } => Some(path.clone()),
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
            error_path(err)
        }
        ignore::Error::Loop { child, .. } => Some(child.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn files(root: &Path, rules: &Rules) -> Vec<String> {
        walk(root, rules)
            .filter_map(|i| match i {
                Item::File(p) => Some(p.strip_prefix(root).unwrap().display().to_string()),
                Item::Unreadable(..) => None,
            })
            .collect()
    }

    #[test]
    fn skips_ignored_hidden_bundles_and_exclusions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for f in [
            "notes.md",
            "repo/.gitignore",
            "repo/src/main.rs",
            "repo/data/huge.csv",
            "repo/build.log",
            ".secret/key",
            "node_modules/x.js",
            "Tool.app/Contents/Info.plist",
            "Private/diary.txt",
        ] {
            let path = root.join(f);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "x").unwrap();
        }
        fs::write(root.join("repo/.gitignore"), "data/\n*.log\n").unwrap();
        let rules = Rules {
            excluded: vec![root.join("Private")],
        };
        assert_eq!(files(root, &rules), ["notes.md", "repo/src/main.rs"]);
    }

    #[test]
    fn unreadable_folders_are_reported_not_dropped_silently() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("a.txt"), "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let items: Vec<Item> = walk(dir.path(), &Rules::default()).collect();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            matches!(&items[..], [Item::Unreadable(p, _)] if *p == locked),
            "{items:?}"
        );
    }
}
