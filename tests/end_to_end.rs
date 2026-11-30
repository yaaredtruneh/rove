//! The `rove` binary end to end: CLI flags, the daemon over its socket, and
//! incremental re-indexing. The full lifecycle test needs a real model and is opt-in.

use rove::{
    daemon,
    search::{Hit, Mode, Request, Response},
};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant, SystemTime},
};

mod support;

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
        partial: false,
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
    corrupted_documents_never_break_indexing(&f);
    daemon_serves_many_clients_during_a_reindex(&f);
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

/// Seeded corruptions of the PDF and DOCX fixtures, including DOCX files whose archive
/// is intact but whose XML is not. Extraction runs in a child process, so a parser that
/// panics or hangs costs that one file, never the run.
fn corrupted_documents_never_break_indexing(f: &Fixture) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/documents");
    let pdf = fs::read(fixtures.join("archive-017.pdf")).unwrap();
    let docx = fs::read(fixtures.join("resume.docx")).unwrap();
    let xml = support::document_xml(&docx);
    let corrupt = f.root.join("corrupt");
    fs::create_dir(&corrupt).unwrap();
    let seeds = 0..20;
    for seed in seeds.clone() {
        let write = |name: String, bytes: Vec<u8>| fs::write(corrupt.join(name), bytes).unwrap();
        write(format!("pdf-{seed}.pdf"), support::mutate(&pdf, seed));
        write(format!("zip-{seed}.docx"), support::mutate(&docx, seed));
        let xml = support::mutate(&xml, seed);
        write(format!("xml-{seed}.docx"), support::docx_with(&docx, &xml));
    }
    f.index();
    let conn = rove::store::read(&f.data).unwrap();
    let prefix = rove::store::path_bytes(&corrupt).to_vec();
    let indexed = conn
        .prepare("SELECT path FROM files")
        .unwrap()
        .query_map([], |r| r.get::<_, Vec<u8>>(0))
        .unwrap()
        .filter(|p| p.as_ref().unwrap().starts_with(&prefix))
        .count();
    assert_eq!(
        indexed,
        seeds.count() * 3,
        "every corrupt file is found by name"
    );
    assert!(!query(&f.data, "Princeton", Mode::Text).results.is_empty());
}

/// Eight clients search in every mode while the index is rebuilt underneath them; each
/// gets an answer every time, and never an older generation than it already saw.
fn daemon_serves_many_clients_during_a_reindex(f: &Fixture) {
    let before = query(&f.data, "Princeton", Mode::Text).generation;
    let done = AtomicBool::new(false);
    let queries = ["Princeton", "world war", "birds forest", "resume", "Zephyr"];
    let modes = [Mode::Hybrid, Mode::Name, Mode::Text, Mode::Semantic];
    thread::scope(|scope| {
        let clients: Vec<_> = (0..8)
            .map(|client| {
                let done = &done;
                scope.spawn(move || {
                    let mut seen = 0;
                    let mut answered = 0;
                    while answered < 10 || !done.load(Ordering::Relaxed) {
                        let i = client + answered;
                        let q = request(queries[i % queries.len()], modes[i % modes.len()], 10);
                        let response = daemon::query(&f.data, &q).unwrap();
                        assert!(response.generation >= seen, "went back a generation");
                        seen = response.generation;
                        answered += 1;
                    }
                    answered
                })
            })
            .collect();
        fs::write(
            f.root.join("concurrent.txt"),
            "Written while eight clients search",
        )
        .unwrap();
        f.index();
        done.store(true, Ordering::Relaxed);
        for client in clients {
            assert!(client.join().unwrap() >= 10);
        }
    });
    let after = query(&f.data, "eight clients", Mode::Text);
    assert!(after.generation > before);
    assert!(find(&after, "concurrent.txt").is_some());
}

/// Killing `rove index` at any moment leaves the last published index whole and
/// searchable, and the next run ends exactly where an uninterrupted one does.
#[test]
#[ignore = "requires explicitly prepared local model; set ROVE_TEST_MODEL"]
fn real_model_killed_indexing_keeps_the_index_whole_and_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("notes");
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let data = |name: &str| {
        let data = dir.path().join(name);
        fs::create_dir(&data).unwrap();
        model_files(&data);
        data
    };
    let (killed, fresh) = (data("killed"), data("fresh"));
    let index = |data: &Path| success(command(data, &["index", root.to_str().unwrap()]));
    fs::write(
        root.join("anchor.txt"),
        "Kestrel migration notes from the coast",
    )
    .unwrap();
    index(&killed);
    let topics = [
        "harbor tides",
        "orchard pruning",
        "violin repair",
        "glacier survey",
    ];
    for i in 0..150 {
        let topic = topics[i % topics.len()];
        let body = format!("Note {i} about {topic}. ").repeat(40);
        fs::write(root.join(format!("note-{i:03}.txt")), body).unwrap();
    }
    for delay in [200, 500, 900] {
        let mut run = Command::new(env!("CARGO_BIN_EXE_rove"))
            .arg("--data-dir")
            .arg(&killed)
            .args(["--threads", "1", "index"])
            .arg(&root)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        thread::sleep(Duration::from_millis(delay));
        assert!(
            run.try_wait().unwrap().is_none(),
            "finished before {delay} ms"
        );
        run.kill().unwrap();
        run.wait().unwrap();
        let out = success(command(&killed, &["--mode", "text", "Kestrel"]));
        assert!(String::from_utf8_lossy(&out.stdout).contains("anchor.txt"));
    }
    index(&killed);
    index(&fresh);
    assert_eq!(contents(&killed), contents(&fresh));
    success(command(&fresh, &["stop"]));
    daemon_exits_when_its_data_directory_is_deleted(&killed);
}

/// A daemon left behind by a deleted temporary data directory must not live forever.
fn daemon_exits_when_its_data_directory_is_deleted(data: &Path) {
    let socket = daemon::socket_path(data).unwrap();
    assert!(socket.exists(), "a search started the daemon");
    fs::remove_dir_all(data).unwrap();
    let deleted = Instant::now();
    while socket.exists() {
        assert!(
            deleted.elapsed() < Duration::from_secs(15),
            "daemon outlived its data"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// Every passage of the index: file, content hash, byte range and vector.
fn contents(data: &Path) -> Vec<(Vec<u8>, String, i64, i64, String)> {
    let conn = rove::store::read(data).unwrap();
    conn.prepare(
        "SELECT f.path, f.hash, c.start, c.end, hex(c.vector) FROM chunks c
         JOIN files f ON c.file_id = f.id ORDER BY f.path, c.start",
    )
    .unwrap()
    .query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn daemon_survives_bad_requests(f: &Fixture) {
    for bytes in [b"{\"version\":2}\n".to_vec(), vec![b'x'; 9000]] {
        let socket = daemon::socket_path(&f.data).unwrap();
        let mut stream = UnixStream::connect(socket).unwrap();
        stream.write_all(&bytes).unwrap();
        // One line, as clients read it: on Linux the daemon closing with an oversized
        // request unread resets the connection after its reply, instead of ending it.
        let mut output = String::new();
        BufReader::new(stream).read_line(&mut output).unwrap();
        assert!(output.contains("error"));
    }
    assert!(!query(&f.data, "Princeton", Mode::Text).results.is_empty());
}
