use rove::{
    daemon,
    search::{Mode, Request, Response},
};
use std::{
    fs,
    path::Path,
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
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
fn query(dir: &Path, q: &str, mode: Mode) -> Response {
    daemon::query(
        dir,
        &Request {
            version: 1,
            query: q.into(),
            mode,
            limit: 10,
            directory: None,
            file_type: None,
        },
    )
    .unwrap()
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
    loop {
        let req = Request {
            version: 1,
            query: "Princeton".into(),
            mode: Mode::Text,
            limit: 3,
            directory: None,
            file_type: None,
        };
        if daemon::query(dir, &req).is_ok() {
            break;
        }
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
#[test]
#[ignore = "requires explicitly prepared local model; set ROVE_TEST_MODEL"]
fn real_model_cli_ipc_and_incremental_lifecycle() {
    use std::os::unix::fs::{PermissionsExt, symlink};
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
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/documents");
    fs::copy(fixture.join("archive-017.pdf"), root.join("archive.pdf")).unwrap();
    fs::copy(fixture.join("resume.docx"), root.join("resume.docx")).unwrap();
    let long = format!(
        "{}Project Zephyr protects endangered birds by connecting isolated forest habitats through wildlife corridors.",
        "Log entry: routine equipment inspection completed without incident.\n\n".repeat(200)
    );
    fs::write(root.join("long.txt"), long).unwrap();
    success(command(&data, &["index", root.to_str().unwrap()]));
    let _daemon = start(&data);
    let response = query(&data, "essay about world war ii", Mode::Semantic);
    let pdf = response
        .results
        .iter()
        .find(|h| h.path.ends_with("archive.pdf"))
        .unwrap();
    assert!(pdf.excerpt.as_ref().unwrap().contains("Second World War"));
    assert_eq!(pdf.page, Some(1));
    assert_eq!(pdf.page_end, Some(2));
    let response = query(&data, "Princeton", Mode::Text);
    assert!(
        response
            .results
            .iter()
            .any(|h| h.path.ends_with("resume.docx")
                && h.page.is_none()
                && h.excerpt.as_ref().unwrap().contains("Princeton"))
    );
    assert!(
        query(&data, "SECRET OUTSIDE SYMLINK", Mode::Text)
            .results
            .is_empty()
    );
    let nul = success(command(&data, &["--mode", "name", "--print0", "odd"]));
    let mut expected = rove::store::path_bytes(&unusual).to_vec();
    expected.push(0);
    assert_eq!(nul.stdout, expected);
    let nul = success(command(&data, &["--mode", "name", "--print0", "raw"]));
    let mut expected = rove::store::path_bytes(&raw).to_vec();
    expected.push(0);
    assert_eq!(nul.stdout, expected);
    let json = success(command(&data, &["--mode", "name", "--json", "raw"]));
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert!(
        value["results"][0]["path"]
            .as_str()
            .unwrap()
            .ends_with("raw-é.xlsx")
    );
    let filtered = success(command(
        &data,
        &[
            "--json",
            "--type",
            "docx",
            "--in",
            root.to_str().unwrap(),
            "Princeton",
        ],
    ));
    let value: serde_json::Value = serde_json::from_slice(&filtered.stdout).unwrap();
    assert_eq!(value["results"].as_array().unwrap().len(), 1);
    let late = query(&data, "Zephyr", Mode::Text);
    let late = late
        .results
        .iter()
        .find(|h| h.path.ends_with("long.txt"))
        .unwrap();
    assert!(late.start_byte.unwrap() > 5000);
    assert!(late.excerpt.as_ref().unwrap().contains("Zephyr"));
    let semantic = query(
        &data,
        "protecting birds with forest corridors",
        Mode::Semantic,
    );
    let late = semantic
        .results
        .iter()
        .find(|h| h.path.ends_with("long.txt"))
        .unwrap();
    assert!(late.start_byte.unwrap() > 5000);
    assert!(
        late.excerpt
            .as_ref()
            .unwrap()
            .contains("wildlife corridors")
    );
    let indexed_generation = response.generation;
    let report = |out: &std::process::Output| -> serde_json::Value {
        serde_json::from_slice(&out.stderr).unwrap()
    };
    let unchanged = report(&success(command(&data, &["index", root.to_str().unwrap()])));
    assert_eq!(unchanged["updated"], 0);
    // A new modification time with identical bytes is recorded, not re-extracted.
    let long = fs::File::options()
        .write(true)
        .open(root.join("long.txt"))
        .unwrap();
    long.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
        .unwrap();
    let touched = report(&success(command(&data, &["index", root.to_str().unwrap()])));
    assert_eq!(touched["updated"], 0);
    assert_eq!(touched["unchanged"], unchanged["unchanged"]);
    let status = success(command(&data, &["status"]));
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["files"], 5);
    fs::rename(&unusual, root.join("renamed.txt")).unwrap();
    fs::write(
        root.join("renamed.txt"),
        "new distinctive platypus observation",
    )
    .unwrap();
    fs::remove_file(&raw).unwrap();
    fs::write(
        root.join("added.md"),
        "# Added\nNewly indexed narwhal research",
    )
    .unwrap();
    success(command(&data, &["index", root.to_str().unwrap()]));
    let response = query(&data, "platypus", Mode::Text);
    assert!(response.generation > indexed_generation);
    assert!(
        response
            .results
            .iter()
            .any(|h| h.path.ends_with("renamed.txt"))
    );
    assert!(query(&data, "odd", Mode::Name).results.is_empty());
    assert!(query(&data, "raw", Mode::Name).results.is_empty());
    assert!(
        query(&data, "narwhal", Mode::Text)
            .results
            .iter()
            .any(|h| h.path.ends_with("added.md"))
    );
    fs::write(root.join("archive.pdf"), b"corrupt PDF").unwrap();
    fs::write(root.join("new-corrupt.pdf"), b"also corrupt").unwrap();
    let failed = command(&data, &["index", root.to_str().unwrap()]);
    assert!(!failed.status.success());
    let response = query(&data, "Second World War", Mode::Text);
    assert!(
        response
            .results
            .iter()
            .any(|h| h.path.ends_with("archive.pdf") && h.stale)
    );
    assert!(
        query(&data, "new-corrupt", Mode::Name)
            .results
            .iter()
            .any(|h| h.stale)
    );
    let conn = rove::store::read(&data).unwrap();
    let orphans:i64=conn.query_row("SELECT count(*) FROM chunks LEFT JOIN files ON chunks.file_id=files.id WHERE files.id IS NULL",[],|r|r.get(0)).unwrap();
    assert_eq!(orphans, 0);
    assert_eq!(
        fs::metadata(&data).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // Invalid protocol and oversized requests cannot kill the service.
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
    };
    for bytes in [b"{\"version\":2}\n".to_vec(), vec![b'x'; 9000]] {
        let mut stream = UnixStream::connect(daemon::socket_path(&data).unwrap()).unwrap();
        stream.write_all(&bytes).unwrap();
        let mut output = String::new();
        stream.read_to_string(&mut output).unwrap();
        assert!(output.contains("error"));
    }
    assert!(!query(&data, "Princeton", Mode::Text).results.is_empty());
}
