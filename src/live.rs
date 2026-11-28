//! What is installed or open right now: applications, and the tabs of running browsers.
//!
//! These are matched by name like files but never indexed, and never go through the
//! daemon: it also answers the command line and agents, and which tabs are open is
//! nobody's business but the person at the keyboard. While the search screen is open, a
//! background thread refreshes them every few seconds.
//!
//! Tabs are read with Apple events, so macOS asks once per browser whether the terminal
//! may control it. A browser that says no, or doesn't answer in time, is skipped.

use crate::names::NameIndex;
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const APP_FOLDERS: [&str; 4] = [
    "/Applications",
    "/Applications/Utilities",
    "/System/Applications",
    "/System/Applications/Utilities",
];
const REFRESH: Duration = Duration::from_secs(3);
/// A browser busy with a modal dialog can hold an Apple event for minutes.
const APPLE_EVENT_TIMEOUT: Duration = Duration::from_secs(2);
/// At most this many apps and tabs above the files.
const SHOWN: usize = 5;

/// Browsers whose tabs can be listed and switched to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Browser {
    Safari,
    Chrome,
    Arc,
    Brave,
    Edge,
}

impl Browser {
    const ALL: [Self; 5] = [
        Self::Safari,
        Self::Chrome,
        Self::Arc,
        Self::Brave,
        Self::Edge,
    ];

    /// The application's name, as in its bundle and in Apple events.
    pub fn app(self) -> &'static str {
        match self {
            Self::Safari => "Safari",
            Self::Chrome => "Google Chrome",
            Self::Arc => "Arc",
            Self::Brave => "Brave Browser",
            Self::Edge => "Microsoft Edge",
        }
    }

    /// The browser called `app`, if it is one.
    pub fn from_app(app: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.app() == app)
    }

    /// The scripting property for a tab's title: Safari calls it `name`.
    fn title_property(self) -> &'static str {
        if self == Self::Safari {
            "name"
        } else {
            "title"
        }
    }
}

/// An app or a tab.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    App {
        path: PathBuf,
        running: bool,
    },
    Tab {
        browser: Browser,
        /// The browser's id for the window, stable while it is open.
        window: i64,
        /// 1-based position in the window.
        index: usize,
        title: String,
        url: String,
    },
}

impl Item {
    /// What the list shows in bold.
    pub fn title(&self) -> String {
        match self {
            Self::App { path, .. } => app_name(path),
            Self::Tab { title, url, .. } if title.trim().is_empty() => url.clone(),
            Self::Tab { title, .. } => title.clone(),
        }
    }

    /// The name matched against the query: an app's bundle path, or a tab's title and
    /// site, with separators the name matcher would read as folders or an extension
    /// turned into spaces.
    fn name(&self) -> PathBuf {
        match self {
            Self::App { path, .. } => path.clone(),
            Self::Tab { title, url, .. } => {
                PathBuf::from(format!("{title} {}", host(url)).replace(['/', '.'], " "))
            }
        }
    }

    /// Brings the app or tab to the front, launching the app if needed.
    pub fn activate(&self) -> Result<()> {
        match self {
            Self::App { path, .. } => {
                let status = Command::new("open").arg(path).status()?;
                ensure!(status.success(), "could not open {}", path.display());
                Ok(())
            }
            Self::Tab {
                browser,
                window,
                index,
                ..
            } => {
                let select = if *browser == Browser::Safari {
                    format!("w.currentTab = w.tabs[{}];", index - 1)
                } else {
                    format!("w.activeTabIndex = {index};")
                };
                let script = format!(
                    "const a = Application({app:?}); const w = a.windows.byId({window}); \
                     {select} w.index = 1; a.activate();",
                    app = browser.app()
                );
                jxa(&script).map(drop)
            }
        }
    }
}

/// An app's name without `.app`.
pub fn app_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.strip_suffix(".app").unwrap_or(&name).to_owned()
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.strip_prefix("www.").unwrap_or(host)
}

/// One refresh's apps and tabs, ready to match.
pub struct Live {
    items: Vec<Item>,
    names: NameIndex,
}

impl Live {
    pub fn new(items: Vec<Item>) -> Self {
        let names: Vec<PathBuf> = items.iter().map(Item::name).collect();
        let names = NameIndex::from_paths(names.iter().map(PathBuf::as_path), &[]);
        Self { items, names }
    }

    /// The best matches for `query`, apps before tabs when equally good.
    pub fn search(&self, query: &str) -> Vec<Item> {
        let allowed = vec![true; self.items.len()];
        let mut found = self.names.search(query, &allowed, SHOWN * 4);
        let is_tab = |i: usize| matches!(self.items[i], Item::Tab { .. });
        found.sort_by(|a, b| b.1.total_cmp(&a.1).then(is_tab(a.0).cmp(&is_tab(b.0))));
        found
            .into_iter()
            .take(SHOWN)
            .map(|(i, _)| self.items[i].clone())
            .collect()
    }

    /// The open tabs of `browser`, in window and tab order.
    pub fn tabs(&self, browser: Browser) -> impl Iterator<Item = &Item> {
        self.items
            .iter()
            .filter(move |i| matches!(i, Item::Tab { browser: b, .. } if *b == browser))
    }
}

/// Starts refreshing in the background; each refresh arrives on the channel. The
/// thread stops when the receiver is dropped.
pub fn spawn() -> mpsc::Receiver<Live> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut refused = HashSet::new();
        loop {
            let live = Live::new(collect(home.as_deref(), &mut refused));
            if tx.send(live).is_err() {
                break;
            }
            thread::sleep(REFRESH);
        }
    });
    rx
}

/// Installed apps, then the tabs of running browsers that haven't refused.
fn collect(home: Option<&Path>, refused: &mut HashSet<&'static str>) -> Vec<Item> {
    let running = running_apps();
    let mut items: Vec<Item> = installed_apps(home)
        .into_iter()
        .map(|path| {
            let running = running.contains(&app_name(&path));
            Item::App { path, running }
        })
        .collect();
    for browser in Browser::ALL {
        if running.contains(browser.app()) && !refused.contains(browser.app()) {
            match tabs(browser) {
                Ok(tabs) => items.extend(tabs),
                Err(_) => {
                    refused.insert(browser.app());
                }
            }
        }
    }
    items
}

/// `.app` bundles in the usual folders; the first folder wins for duplicate names.
fn installed_apps(home: Option<&Path>) -> Vec<PathBuf> {
    let user = home.map(|h| h.join("Applications"));
    let folders = APP_FOLDERS.iter().map(PathBuf::from).chain(user);
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for folder in folders {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        let mut found: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "app"))
            .collect();
        found.sort();
        apps.extend(found.into_iter().filter(|p| seen.insert(app_name(p))));
    }
    apps
}

/// Names of running app bundles, read from the process list.
fn running_apps() -> HashSet<String> {
    let Ok(out) = Command::new("ps").args(["-axo", "comm="]).output() else {
        return HashSet::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(bundle_of_executable)
        .collect()
}

/// `/Applications/Safari.app/Contents/MacOS/Safari` → `Safari`.
fn bundle_of_executable(line: &str) -> Option<String> {
    let bundle = &line[..line.find(".app/Contents/MacOS/")?];
    Some(bundle.rsplit('/').next().unwrap_or(bundle).to_owned())
}

fn tabs(browser: Browser) -> Result<Vec<Item>> {
    let script = format!(
        "const w = Application({:?}).windows; JSON.stringify([w.id(), w.tabs.{}(), w.tabs.url()])",
        browser.app(),
        browser.title_property()
    );
    parse_tabs(browser, &jxa(&script)?)
}

type TabLists = (Vec<i64>, Vec<Vec<Option<String>>>, Vec<Vec<Option<String>>>);

fn parse_tabs(browser: Browser, json: &str) -> Result<Vec<Item>> {
    let (windows, titles, urls): TabLists = serde_json::from_str(json)?;
    ensure!(
        windows.len() == titles.len() && windows.len() == urls.len(),
        "inconsistent tab lists"
    );
    let mut items = Vec::new();
    for ((window, titles), urls) in windows.into_iter().zip(titles).zip(urls) {
        for (i, (title, url)) in titles.into_iter().zip(urls).enumerate() {
            items.push(Item::Tab {
                browser,
                window,
                index: i + 1,
                title: title.unwrap_or_default(),
                url: url.unwrap_or_default(),
            });
        }
    }
    Ok(items)
}

/// Runs JavaScript for Automation and returns what it printed.
fn jxa(script: &str) -> Result<String> {
    let mut child = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", script])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > APPLE_EVENT_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("no answer to the Apple event");
        }
        thread::sleep(Duration::from_millis(10));
    };
    ensure!(status.success(), "Apple event refused or failed");
    let mut out = String::new();
    child
        .stdout
        .take()
        .context("no output")?
        .read_to_string(&mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(path: &str) -> Item {
        Item::App {
            path: path.into(),
            running: false,
        }
    }

    fn tab(title: &str, url: &str) -> Item {
        Item::Tab {
            browser: Browser::Chrome,
            window: 7,
            index: 1,
            title: title.into(),
            url: url.into(),
        }
    }

    #[test]
    fn apps_match_by_prefix_initials_and_typos() {
        let live = Live::new(vec![
            app("/Applications/Safari.app"),
            app("/Applications/Visual Studio Code.app"),
            app("/System/Applications/System Settings.app"),
            tab("Pull requests", "https://github.com/me/rove/pulls"),
        ]);
        let titles = |q: &str| -> Vec<String> { live.search(q).iter().map(Item::title).collect() };
        assert_eq!(titles("saf"), ["Safari"]);
        assert_eq!(titles("vsc"), ["Visual Studio Code"]);
        assert_eq!(titles("settngs"), ["System Settings"]);
        assert_eq!(titles("github"), ["Pull requests"]);
        assert_eq!(titles("pull req"), ["Pull requests"]);
        assert!(titles("spreadsheet").is_empty());
    }

    #[test]
    fn executables_name_their_bundles() {
        let name = bundle_of_executable;
        assert_eq!(
            name("/Applications/Safari.app/Contents/MacOS/Safari").as_deref(),
            Some("Safari")
        );
        assert_eq!(
            name("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome").as_deref(),
            Some("Google Chrome")
        );
        assert_eq!(name("/usr/sbin/cfprefsd"), None);
    }

    #[test]
    fn tab_lists_parse_per_window_with_missing_titles() {
        let json = concat!(
            r#"[[11, 12], [["Inbox", null], ["Docs"]], "#,
            r#"[["https://mail.example.com", "about:blank"], ["https://docs.rs/x"]]]"#,
        );
        let tabs = parse_tabs(Browser::Safari, json).unwrap();
        assert_eq!(tabs.len(), 3);
        assert_eq!(tabs[1].title(), "about:blank");
        match &tabs[2] {
            Item::Tab { window, index, .. } => assert_eq!((*window, *index), (12, 1)),
            Item::App { .. } => panic!("expected a tab"),
        }
        assert!(parse_tabs(Browser::Safari, "[[1], [], []]").is_err());
    }

    #[test]
    fn hosts_drop_scheme_path_and_www() {
        assert_eq!(host("https://www.github.com/me?q=1"), "github.com");
        assert_eq!(host("about:blank"), "about:blank");
    }

    #[test]
    fn installed_apps_are_found_here() {
        let apps = installed_apps(None);
        assert!(
            apps.iter()
                .any(|p| app_name(p) == "Safari" || app_name(p) == "Calculator")
        );
    }
}
