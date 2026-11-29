//! Which files under the chosen folders are indexed.
//!
//! Never indexed: hidden entries, `~/Library` and Rove's own data directory. Skipped by
//! default, unless the user ticks the folder itself: build and dependency folders, app
//! and library bundles, and anything a `.roveignore` file matches. Folders the user
//! leaves out in setup are skipped too. Git's ignore files are deliberately not read:
//! "not committed" is not the same as "not worth searching".

use ignore::{Match, gitignore::Gitignore};
use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Per-folder ignore file. Same syntax as `.gitignore`; each one applies to its own
/// folder and everything below it.
pub const IGNORE_FILE: &str = ".roveignore";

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

/// Build output and installed dependencies: large, generated, and rarely searched.
const BUILD: &[&str] = &[
    "node_modules",
    "bower_components",
    "target",
    "__pycache__",
    "venv",
    "Pods",
    "DerivedData",
];

/// Why a folder is skipped by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Build,
    Bundle,
    Ignored,
}

impl Skip {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Build => "build folder",
            Self::Bundle => "app bundle",
            Self::Ignored => ".roveignore",
        }
    }
}

pub fn hidden(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

/// Skips decided by the name alone.
pub fn skip_by_name(name: &OsStr) -> Option<Skip> {
    let name = name.to_string_lossy();
    if BUILD.contains(&name.as_ref()) {
        Some(Skip::Build)
    } else if BUNDLES.iter().any(|b| name.ends_with(b)) {
        Some(Skip::Bundle)
    } else {
        None
    }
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
    /// Never indexed, even when chosen (Rove's data directory).
    pub never: Vec<PathBuf>,
    /// Left out unless a chosen folder is inside (`~/Library`, the user's exclusions).
    pub excluded: Vec<PathBuf>,
}

impl Rules {
    /// Rules for indexing: user exclusions plus `~/Library`, and never the data directory.
    pub fn new(data: &Path, mut excluded: Vec<PathBuf>) -> Self {
        if let Some(home) = std::env::var_os("HOME") {
            excluded.push(PathBuf::from(home).join("Library"));
        }
        Self {
            never: vec![data.to_owned()],
            excluded,
        }
    }

    pub fn excludes(&self, path: &Path) -> bool {
        self.never
            .iter()
            .chain(&self.excluded)
            .any(|x| path.starts_with(x))
    }

    /// The rules for walking `root`: a chosen folder overrides exclusions around it.
    fn for_root(&self, root: &Path) -> Self {
        Self {
            never: self.never.clone(),
            excluded: self
                .excluded
                .iter()
                .filter(|x| !root.starts_with(x))
                .cloned()
                .collect(),
        }
    }
}

/// Walks `root` in a stable order, without following symlinks. `root` itself is
/// always walked, even if its name or a `.roveignore` would skip it.
pub fn walk(root: &Path, rules: &Rules) -> impl Iterator<Item = Item> + use<> {
    let rules = Arc::new(rules.for_root(root));
    let never = rules.never.iter().any(|x| root.starts_with(x));
    let root_owned = root.to_owned();
    ignore::WalkBuilder::new(root)
        .standard_filters(false)
        .parents(true)
        .add_custom_ignore_filename(IGNORE_FILE)
        .follow_links(false)
        .sort_by_file_path(Path::cmp)
        .filter_entry(move |e| {
            let name = e.file_name();
            !never
                && (e.path() == root_owned
                    || (!hidden(name) && skip_by_name(name).is_none() && !rules.excludes(e.path())))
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

/// Answers "would a `.roveignore` skip this folder?" for the setup tree, caching each
/// folder's ignore file. Matches what [`walk`] does.
#[derive(Default)]
pub struct IgnoreFiles {
    loaded: HashMap<PathBuf, Option<Gitignore>>,
}

impl IgnoreFiles {
    /// Why `dir` is skipped by default, if it is.
    pub fn skip(&mut self, dir: &Path) -> Option<Skip> {
        let name = dir.file_name()?;
        skip_by_name(name).or_else(|| self.ignored(dir).then_some(Skip::Ignored))
    }

    /// The nearest ignore file with an opinion decides, so a deeper `!pattern` can
    /// re-include what a higher one ignores.
    fn ignored(&mut self, dir: &Path) -> bool {
        for folder in dir.ancestors().skip(1) {
            let file = self
                .loaded
                .entry(folder.to_owned())
                .or_insert_with(|| load(folder));
            match file.as_ref().map(|f| f.matched(dir, true)) {
                Some(Match::Ignore(_)) => return true,
                Some(Match::Whitelist(_)) => return false,
                _ => {}
            }
        }
        false
    }
}

fn load(folder: &Path) -> Option<Gitignore> {
    let file = folder.join(IGNORE_FILE);
    file.is_file().then(|| Gitignore::new(&file).0)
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

    fn touch(root: &Path, files: &[&str]) {
        for f in files {
            let path = root.join(f);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "x").unwrap();
        }
    }

    #[test]
    fn skips_roveignored_hidden_build_bundles_and_exclusions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(
            root,
            &[
                "notes.md",
                "repo/src/main.rs",
                "repo/data/huge.csv",
                "repo/data/keep/report.md",
                "repo/build.log",
                ".secret/key",
                "node_modules/x.js",
                "Tool.app/Contents/Info.plist",
                "Private/diary.txt",
            ],
        );
        fs::write(root.join("repo/.roveignore"), "data/\n*.log\n").unwrap();
        let rules = Rules {
            excluded: vec![root.join("Private")],
            ..Rules::default()
        };
        assert_eq!(files(root, &rules), ["notes.md", "repo/src/main.rs"]);
    }

    #[test]
    fn git_ignore_files_do_not_hide_documents() {
        let dir = tempfile::tempdir().unwrap();
        touch(dir.path(), &["repo/notes/plan.md"]);
        fs::write(dir.path().join("repo/.gitignore"), "notes/\n").unwrap();
        assert_eq!(files(dir.path(), &Rules::default()), ["repo/notes/plan.md"]);
    }

    #[test]
    fn a_chosen_folder_is_walked_even_where_it_would_be_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(
            root,
            &[
                "Home/Rove/docs/a.md",
                "Home/app/target/out.txt",
                "Home/data/b.csv",
            ],
        );
        fs::write(root.join("Home/.roveignore"), "data/\n").unwrap();
        let rules = Rules {
            excluded: vec![root.join("Home/Rove")],
            ..Rules::default()
        };
        assert!(files(&root.join("Home"), &rules).is_empty());
        assert_eq!(files(&root.join("Home/Rove/docs"), &rules), ["a.md"]);
        assert_eq!(files(&root.join("Home/app/target"), &rules), ["out.txt"]);
        assert_eq!(files(&root.join("Home/data"), &rules), ["b.csv"]);

        let never = Rules {
            never: vec![root.join("Home")],
            ..Rules::default()
        };
        assert!(files(&root.join("Home/Rove/docs"), &never).is_empty());
    }

    #[test]
    fn the_tree_and_the_walk_agree_on_ignore_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in [
            "a/data",
            "a/data/keep",
            "a/b/data",
            "a/node_modules",
            "a/docs",
        ] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("a/.roveignore"), "data/\n").unwrap();
        fs::write(root.join("a/b/.roveignore"), "!data/\n").unwrap();
        let mut ignores = IgnoreFiles::default();
        assert_eq!(ignores.skip(&root.join("a/data")), Some(Skip::Ignored));
        assert_eq!(ignores.skip(&root.join("a/b/data")), None);
        assert_eq!(
            ignores.skip(&root.join("a/node_modules")),
            Some(Skip::Build)
        );
        assert_eq!(ignores.skip(&root.join("a/docs")), None);

        touch(root, &["a/data/x", "a/b/data/y", "a/docs/z"]);
        assert_eq!(
            files(&root.join("a"), &Rules::default()),
            ["b/data/y", "docs/z"]
        );
    }

    #[test]
    fn unreadable_folders_are_reported_not_dropped_silently() {
        use std::os::unix::fs::PermissionsExt;
        if crate::daemon::current_uid() == 0 {
            eprintln!("skipped: root reads folders with permissions 000, so none is unreadable");
            return;
        }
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
