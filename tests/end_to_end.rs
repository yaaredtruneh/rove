//! The `rove` binary end to end: CLI flags, the daemon over its socket, and
//! incremental re-indexing. The full lifecycle test needs a real model and is opt-in.

use rove::{
    daemon,
    search::{Hit, Mode, Request, Response},
};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant, SystemTime},
};

fn command(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rove"))
        .arg("--data-dir")
        .arg(dir)
        .arg("--threads")
        .arg("1")
        .args(args)
        .output()
        .unwrap()
}

fn success(out: Output) -> Output {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn request(q: &str, mode: Mode, limit: usize) -> Request {
    Request {
        version: 1,
        query: q.into(),
        mode,
        limit,
        directory: None,
        file_type: None,
    }
}

fn query(dir: &Path, q: &str, mode: Mode) -> Response {
    daemon::query(dir, &request(q, mode, 10)).unwrap()
}

fn find<'a>(response: &'a Response, file: &str) -> Option<&'a Hit> {
    response.results.iter().find(|h| h.path.ends_with(file))
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(dir: &Path) -> Daemon {
    let child = Command::new(env!("CARGO_BIN_EXE_rove"))
        .arg("--data-dir")
        .arg(dir)
        .args(["--threads", "1", "daemon"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let daemon = Daemon(child);
    let start = Instant::now();
    while daemon::query(dir, &request("Princeton", Mode::Text, 3)).is_err() {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "daemon did not start"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
    daemon
}

fn model_files(dir: &Path) {
    let source = std::env::var_os("ROVE_TEST_MODEL")
        .expect("set ROVE_TEST_MODEL to a prepared model directory; no downloads happen in tests");
    let source = Path::new(&source);
    fs::create_dir_all(dir.join("model/onnx")).unwrap();
    for file in [
        "onnx/model.onnx",
        "tokenizer.json",
        "tokenizer_config.json",
        "special_tokens_map.json",
        "config.json",
        "manifest.json",
    ] {
        fs::hard_link(source.join(file), dir.join("model").join(file)).unwrap();
    }
}

#[test]
fn output_flags_and_missing_index_fail_clearly() {
    let dir = tempfile::tempdir().unwrap();
    let out = command(dir.path(), &["--json", "--print0", "hello"]);
    assert!(!out.status.success());
    let out = command(dir.path(), &["hello"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("nothing indexed yet"));
    let out = command(dir.path(), &[]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("nothing indexed yet"));
    // A bad root is rejected before the first-run model download.
    let out = command(dir.path(), &["index", "/missing-root"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot access root"));
    assert!(!dir.path().join("model").exists());
    let out = command(dir.path(), &["stop"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not running"));
}

/// A data folder with the model, and a documents folder holding a PDF, a DOCX, a long
/// text file, a name with a newline, an unsupported type, and a symlink pointing out.
struct Fixture {
    _dir: tempfile::TempDir,
    data: PathBuf,
    root: PathBuf,
    unusual: PathBuf,
    raw: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        fs::create_dir(&data).unwrap();
        model_files(&data);
        let root = dir.path().join("documents");
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let outside = dir.path().join("outside.txt");
        fs::write(&outside, "SECRET OUTSIDE SYMLINK").unwrap();
        symlink(&outside, root.join("escape.txt")).unwrap();
        let unusual = root.join("odd\nname.txt");
        fs::write(&unusual, "Princeton graduate and Meta engineer").unwrap();
        let raw = root.join("raw-é.xlsx");
        fs::write(&raw, b"unsupported spreadsheet").unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/documents");
        fs::copy(fixtures.join("archive-017.pdf"), root.join("archive.pdf")).unwrap();
        fs::copy(fixtures.join("resume.docx"), root.join("resume.docx")).unwrap();
        let filler = "Log entry: routine equipment inspection completed without incident.\n\n";
        let long = format!(
            "{}Project Zephyr protects endangered birds by connecting isolated forest habitats \
             through wildlife corridors.",
            filler.repeat(200)
        );
        fs::write(root.join("long.txt"), long).unwrap();
        Self {
            _dir: dir,
            data,
            root,
            unusual,
            raw,
        }
    }

    fn root(&self) -> &str {
        self.root.to_str().unwrap()
    }

    /// Runs `rove index` and returns its JSON report.
    fn index(&self) -> Value {
        let out = success(command(&self.data, &["index", self.root()]));
        serde_json::from_slice(&out.stderr).unwrap()
    }

    fn cli_json(&self, args: &[&str]) -> Value {
        serde_json::from_slice(&success(command(&self.data, args)).stdout).unwrap()
    }
}

#[test]
#[ignore = "requires explicitly prepared local model; set ROVE_TEST_MODEL"]
fn real_model_cli_ipc_and_incremental_lifecycle() {
    let f = Fixture::new();
    f.index();
    let _daemon = start(&f.data);
    let generation = documents_are_found_with_pages_and_excerpts(&f);
    cli_output_is_exact(&f);
    excerpts_come_from_deep_in_long_files(&f);
    unchanged_and_touched_files_are_not_reprocessed(&f);
    renames_edits_deletions_and_additions_are_picked_up(&f, generation);
    failed_files_keep_their_last_good_results(&f);
    daemon_survives_bad_requests(&f);
}

fn documents_are_found_with_pages_and_excerpts(f: &Fixture) -> u64 {
    let response = query(&f.data, "essay about world war ii", Mode::Semantic);
    let pdf = find(&response, "archive.pdf").unwrap();
    assert!(pdf.excerpt.as_ref().unwrap().contains("Second World War"));
    assert_eq!(pdf.page, Some(1));
    assert_eq!(pdf.page_end, Some(2));
    let docx = query(&f.data, "Princeton", Mode::Text);
    let docx = find(&docx, "resume.docx").unwrap();
    assert!(docx.page.is_none());
    assert!(docx.excerpt.as_ref().unwrap().contains("Princeton"));
    let escaped = query(&f.data, "SECRET OUTSIDE SYMLINK", Mode::Text);
    assert!(escaped.results.is_empty());
    response.generation
}

fn cli_output_is_exact(f: &Fixture) {
    for (file, query) in [(&f.unusual, "odd"), (&f.raw, "raw")] {
        let nul = success(command(&f.data, &["--mode", "name", "--print0", query]));
        let mut expected = rove::store::path_bytes(file).to_vec();
        expected.push(0);
        assert_eq!(nul.stdout, expected);
    }
    let value = f.cli_json(&["--mode", "name", "--json", "raw"]);
    let path = value["results"][0]["path"].as_str().unwrap();
    assert!(path.ends_with("raw-é.xlsx"));
    let filtered = f.cli_json(&["--json", "--type", "docx", "--in", f.root(), "Princeton"]);
    assert_eq!(filtered["results"].as_array().unwrap().len(), 1);
}

fn excerpts_come_from_deep_in_long_files(f: &Fixture) {
    let text = query(&f.data, "Zephyr", Mode::Text);
    let late = find(&text, "long.txt").unwrap();
    assert!(late.start_byte.unwrap() > 5000);
    assert!(late.excerpt.as_ref().unwrap().contains("Zephyr"));
    let semantic = query(
        &f.data,
        "protecting birds with forest corridors",
        Mode::Semantic,
    );
    let late = find(&semantic, "long.txt").unwrap();
    assert!(late.start_byte.unwrap() > 5000);
    let excerpt = late.excerpt.as_ref().unwrap();
    assert!(excerpt.contains("wildlife corridors"));
}

fn unchanged_and_touched_files_are_not_reprocessed(f: &Fixture) {
    let unchanged = f.index();
    assert_eq!(unchanged["updated"], 0);
    // A new modification time with identical bytes is recorded, not re-extracted.
    let long = fs::File::options()
        .write(true)
        .open(f.root.join("long.txt"))
        .unwrap();
    long.set_modified(SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    let touched = f.index();
    assert_eq!(touched["updated"], 0);
    assert_eq!(touched["unchanged"], unchanged["unchanged"]);
    assert_eq!(f.cli_json(&["status"])["files"], 5);
}

fn renames_edits_deletions_and_additions_are_picked_up(f: &Fixture, generation: u64) {
    let renamed = f.root.join("renamed.txt");
    fs::rename(&f.unusual, &renamed).unwrap();
    fs::write(&renamed, "new distinctive platypus observation").unwrap();
    fs::remove_file(&f.raw).unwrap();
    let added = "# Added\nNewly indexed narwhal research";
    fs::write(f.root.join("added.md"), added).unwrap();
    f.index();
    let response = query(&f.data, "platypus", Mode::Text);
    assert!(response.generation > generation);
    assert!(find(&response, "renamed.txt").is_some());
    assert!(query(&f.data, "odd", Mode::Name).results.is_empty());
    assert!(query(&f.data, "raw", Mode::Name).results.is_empty());
    assert!(find(&query(&f.data, "narwhal", Mode::Text), "added.md").is_some());
}

fn failed_files_keep_their_last_good_results(f: &Fixture) {
    fs::write(f.root.join("archive.pdf"), b"corrupt PDF").unwrap();
    fs::write(f.root.join("new-corrupt.pdf"), b"also corrupt").unwrap();
    let failed = command(&f.data, &["index", f.root()]);
    assert!(
        failed.status.success(),
        "unreadable files are reported, not an error"
    );
    let report: Value = serde_json::from_slice(&failed.stderr).unwrap();
    assert_eq!(report["failures"].as_array().map(Vec::len), Some(2));
    let old = query(&f.data, "Second World War", Mode::Text);
    assert!(find(&old, "archive.pdf").is_some_and(|h| h.stale));
    let new = query(&f.data, "new-corrupt", Mode::Name);
    assert!(new.results.iter().any(|h| h.stale));
    let conn = rove::store::read(&f.data).unwrap();
    let orphans: i64 = conn
        .query_row(
            "SELECT count(*) FROM chunks LEFT JOIN files ON chunks.file_id = files.id
             WHERE files.id IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(orphans, 0);
    let mode = fs::metadata(&f.data).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

fn daemon_survives_bad_requests(f: &Fixture) {
    for bytes in [b"{\"version\":2}\n".to_vec(), vec![b'x'; 9000]] {
        let socket = daemon::socket_path(&f.data).unwrap();
        let mut stream = UnixStream::connect(socket).unwrap();
        stream.write_all(&bytes).unwrap();
        let mut output = String::new();
        stream.read_to_string(&mut output).unwrap();
        assert!(output.contains("error"));
    }
    assert!(!query(&f.data, "Princeton", Mode::Text).results.is_empty());
}
