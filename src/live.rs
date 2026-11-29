//! What is installed or open right now: applications, and the tabs of running browsers.
//!
//! These are matched by name like files but never indexed, and never go through the
//! daemon: it also answers the command line and agents, and which tabs are open is
//! nobody's business but the person at the keyboard. While the search screen is open, a
//! background thread refreshes them every few seconds.
//!
//! Tabs are read with Apple events, so macOS asks once per browser whether the terminal
//! may control it. Until that is answered, and whenever a browser says no or is too busy
//! to answer, its tabs are left out and [`Live::access`] says why. `ROVE_NO_TABS=1`
//! skips tabs entirely, so automated runs never send Apple events.

use crate::names::NameIndex;
use anyhow::{Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    fmt, fs,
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
/// The first event to a browser waits while macOS asks the person for permission.
const PERMISSION_TIMEOUT: Duration = Duration::from_secs(120);
/// At most this many apps and tabs above the files.
const SHOWN: usize = 5;

/// Browsers whose tabs can be listed and switched to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

/// Why a running browser's tabs are missing.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// The person said no, now or before; only System Settings can change that.
    Denied,
    /// No answer in time: macOS may still be asking, or the browser is busy.
    NoAnswer,
    Failed(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied => f.write_str("not allowed to control it"),
            Self::NoAnswer => f.write_str("no answer to the Apple event"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Refusal {}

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
                Ok(jxa(&script, APPLE_EVENT_TIMEOUT).map(drop)?)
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
    refused: HashMap<Browser, Refusal>,
}

impl Live {
    pub fn new(items: Vec<Item>) -> Self {
        let names: Vec<PathBuf> = items.iter().map(Item::name).collect();
        let names = NameIndex::from_paths(names.iter().map(PathBuf::as_path), &[]);
        Self {
            items,
            names,
            refused: HashMap::new(),
        }
    }

    /// Records why some running browsers' tabs are missing.
    #[must_use]
    pub fn refused(mut self, refused: HashMap<Browser, Refusal>) -> Self {
        self.refused = refused;
        self
    }

    /// Why `browser`'s tabs are missing, if it is running and they are.
    pub fn refusal(&self, browser: Browser) -> Option<&Refusal> {
        self.refused.get(&browser)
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
///
/// Apps are sent before the first tabs, which can wait minutes on a permission prompt.
/// Every browser is asked again on every refresh: a "no" costs nothing to repeat, and
/// the person may have changed their mind in System Settings.
///
/// Apps and tabs are macOS only: elsewhere nothing ever arrives.
pub fn spawn() -> mpsc::Receiver<Live> {
    let (tx, rx) = mpsc::channel();
    if !cfg!(target_os = "macos") {
        return rx;
    }
    thread::spawn(move || {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let read_tabs = std::env::var_os("ROVE_NO_TABS").is_none();
        let mut answered = HashSet::new();
        loop {
            let running = running_apps();
            let apps = apps(home.as_deref(), &running);
            let browsers = if read_tabs { running } else { HashSet::new() };
            if answered.is_empty() {
                let waiting = Browser::ALL
                    .into_iter()
                    .filter(|b| browsers.contains(b.app()))
                    .map(|b| (b, Refusal::NoAnswer))
                    .collect();
                if tx.send(Live::new(apps.clone()).refused(waiting)).is_err() {
                    break;
                }
            }
            let (tabs, refused) = all_tabs(&browsers, &mut answered);
            let live = Live::new(apps.into_iter().chain(tabs).collect()).refused(refused);
            if tx.send(live).is_err() {
                break;
            }
            thread::sleep(REFRESH);
        }
    });
    rx
}

fn apps(home: Option<&Path>, running: &HashSet<String>) -> Vec<Item> {
    installed_apps(home)
        .into_iter()
        .map(|path| {
            let running = running.contains(&app_name(&path));
            Item::App { path, running }
        })
        .collect()
}

/// The tabs of every running browser, read in parallel so one busy browser doesn't hold
/// up the rest, and why any are missing. `answered` holds the browsers that have
/// answered before, so they are past the permission prompt and get the short timeout.
fn all_tabs(
    running: &HashSet<String>,
    answered: &mut HashSet<Browser>,
) -> (Vec<Item>, HashMap<Browser, Refusal>) {
    let results: Vec<_> = thread::scope(|scope| {
        let readers: Vec<_> = Browser::ALL
            .into_iter()
            .filter(|b| running.contains(b.app()))
            .map(|b| {
                let timeout = if answered.contains(&b) {
                    APPLE_EVENT_TIMEOUT
                } else {
                    PERMISSION_TIMEOUT
                };
                (b, scope.spawn(move || tabs(b, timeout)))
            })
            .collect();
        readers
            .into_iter()
            .map(|(b, reader)| (b, reader.join().unwrap_or(Err(Refusal::NoAnswer))))
            .collect()
    });
    let (mut tabs, mut refused) = (Vec::new(), HashMap::new());
    for (browser, result) in results {
        match result {
            Ok(found) => {
                answered.insert(browser);
                tabs.extend(found);
            }
            Err(why) => {
                if why == Refusal::Denied {
                    answered.insert(browser);
                }
                refused.insert(browser, why);
            }
        }
    }
    (tabs, refused)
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

fn tabs(browser: Browser, timeout: Duration) -> Result<Vec<Item>, Refusal> {
    let script = format!(
        "const w = Application({:?}).windows; JSON.stringify([w.id(), w.tabs.{}(), w.tabs.url()])",
        browser.app(),
        browser.title_property()
    );
    parse_tabs(browser, &jxa(&script, timeout)?).map_err(|e| Refusal::Failed(e.to_string()))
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

/// Runs JavaScript for Automation and returns what it printed. Output is read after
/// exit, which is fine for the few kilobytes these scripts print.
fn jxa(script: &str, timeout: Duration) -> Result<String, Refusal> {
    let failed = |e: std::io::Error| Refusal::Failed(e.to_string());
    let mut child = Command::new("osascript")
        .args(["-l", "JavaScript", "-e", script])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let started = Instant::now();
    loop {
        if child.try_wait().map_err(failed)?.is_some() {
            break;
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Refusal::NoAnswer);
        }
        thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().map_err(failed)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(refusal(&String::from_utf8_lossy(&out.stderr)))
    }
}

/// Reads osascript's error. -1743 is errAEEventNotPermitted: the person said no.
fn refusal(stderr: &str) -> Refusal {
    if stderr.contains("-1743") {
        Refusal::Denied
    } else {
        let why = stderr.trim().rsplit("Error: ").next().unwrap_or_default();
        Refusal::Failed(why.trim().to_owned())
    }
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
    fn osascript_errors_say_why() {
        let denied = "execution error: Error: Error: Not authorized to send Apple events \
                      to Google Chrome. (-1743)";
        assert_eq!(refusal(denied), Refusal::Denied);
        assert_eq!(
            refusal("execution error: Error: Error: Application isn't running. (-600)\n"),
            Refusal::Failed("Application isn't running. (-600)".into())
        );
    }

    #[test]
    fn hosts_drop_scheme_path_and_www() {
        assert_eq!(host("https://www.github.com/me?q=1"), "github.com");
        assert_eq!(host("about:blank"), "about:blank");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn installed_apps_are_found_here() {
        let apps = installed_apps(None);
        assert!(
            apps.iter()
                .any(|p| app_name(p) == "Safari" || app_name(p) == "Calculator")
        );
    }
}
