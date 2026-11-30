//! Indexing and search mechanics without the real model: extraction, chunking,
//! fusion, snapshots, and incremental index updates.

use rove::{
    extract::Extracted,
    fulltext::FullText,
    model::DIM,
    search::{self, Candidate, File, Mode, Passage, Request, Snapshot},
    store,
};
use std::path::{Path, PathBuf};

mod support;

fn tokenizer() -> tokenizers::Tokenizer {
    let model = tokenizers::models::wordlevel::WordLevel::builder()
        .vocab([("[UNK]".to_owned(), 0)].into_iter().collect())
        .unk_token("[UNK]".into())
        .build()
        .unwrap();
    let mut t = tokenizers::Tokenizer::new(model);
    t.with_pre_tokenizer(Some(tokenizers::pre_tokenizers::whitespace::Whitespace));
    t
}
fn file(id: i64, path: &str) -> File {
    File {
        id,
        path: PathBuf::from(path),
        ext: path.rsplit('.').next().unwrap().into(),
        size: 0,
        modified: 0,
        hash: String::new(),
        stale: false,
        pages: Vec::new(),
    }
}
fn snapshot() -> Snapshot {
    let files = vec![
        file(1, "/docs/a.pdf"),
        file(2, "/docs/b.txt"),
        file(3, "/other/c.pdf"),
    ];
    let passages = vec![
        Passage {
            file: 0,
            start: 0,
            end: 10,
            page: Some(1),
            page_end: Some(1),
        },
        Passage {
            file: 0,
            start: 10,
            end: 20,
            page: Some(1),
            page_end: Some(1),
        },
        Passage {
            file: 1,
            start: 0,
            end: 10,
            page: None,
            page_end: None,
        },
        Passage {
            file: 2,
            start: 0,
            end: 10,
            page: Some(1),
            page_end: Some(1),
        },
    ];
    let mut vectors = vec![0.; DIM * 4];
    vectors[0] = 0.9;
    vectors[DIM] = 1.;
    vectors[DIM * 2] = 0.8;
    vectors[DIM * 3] = 0.95;
    Snapshot::new(1, files, passages, vectors.into(), vec!["/".into()])
}
fn request() -> Request {
    Request {
        version: 1,
        query: "Atlantic".into(),
        mode: Mode::Hybrid,
        limit: 1,
        directory: Some("/docs".into()),
        file_type: Some("pdf".into()),
        partial: false,
    }
}
#[test]
fn filters_apply_before_top_k_in_every_branch() {
    let s = snapshot();
    let mut r = request();
    r.directory = Some("/other".into());
    let allowed = s.allowed(&r);
    assert_eq!(allowed, vec![false, false, true]);
    let mut q = vec![0.; DIM];
    q[0] = 1.;
    let semantic = search::semantic(&s, &q, &allowed, 1);
    assert_eq!(semantic.len(), 1);
    assert_eq!(semantic[0].file, 2);
    assert_eq!(semantic[0].passage, Some(3));
    assert_eq!(search::names(&s, "pdf", &allowed, 1)[0].file, 2);
    let temp = tempfile::tempdir().unwrap();
    let ft = FullText::open_or_create(temp.path()).unwrap();
    let body = "Atlantic convoys protect shipping.";
    ft.replace(&[(1, body), (2, body), (3, body)], "k").unwrap();
    let text = search::text(&ft, &s, "Atlantic", &allowed, 1).unwrap();
    assert_eq!(text.len(), 1);
    assert_eq!(text[0].file, 2);
}
#[test]
fn long_document_cannot_crowd_out_other_files() {
    let s = snapshot();
    let mut q = vec![0.; DIM];
    q[0] = 1.;
    let hits = search::semantic(&s, &q, &[true, true, true], 3);
    assert_eq!(
        hits.iter().map(|h| h.file).collect::<Vec<_>>(),
        vec![0, 2, 1]
    );
}
#[test]
fn fusion_deduplicates_each_branch_and_uses_stable_ties() {
    let c = |file, score| Candidate {
        file,
        score,
        passage: None,
    };
    let branches = vec![
        ("text", vec![c(1, 4.), c(1, 3.), c(0, 2.)]),
        ("name", vec![c(0, 100.), c(1, 90.)]),
    ];
    let r = search::fuse(&branches, 2, 10);
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].0.file, 0);
    assert_eq!(r[0].1, vec!["text", "name"]);
}
#[test]
fn literal_phrase_search_crosses_semantic_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let ft = FullText::open_or_create(dir.path()).unwrap();
    let s = snapshot();
    ft.replace(&[(1, "a distant river crossing near the village")], "k")
        .unwrap();
    let r = search::text(&ft, &s, "\"river crossing\"", &[true, false, false], 1).unwrap();
    assert_eq!(r.len(), 1);
    assert!(
        search::text(&ft, &s, "\"crossing river\"", &[true, false, false], 1)
            .unwrap()
            .is_empty()
    );
}
#[test]
fn invalid_requests_rejected_at_boundary() {
    let mut r = request();
    r.version = 2;
    assert!(r.validate().is_err());
    r.version = 1;
    r.limit = 0;
    assert!(r.validate().is_err());
    r.limit = 1;
    r.directory = Some("relative".into());
    assert!(r.validate().is_err());
    r.directory = None;
    r.file_type = Some("pdf OR 1=1".into());
    assert!(r.validate().is_err());
}
#[test]
fn paragraph_chunks_preserve_unicode_offsets_and_cover_every_token() {
    let t = tokenizer();
    let text = (0..1000)
        .map(|i| format!("café{i} "))
        .collect::<Vec<_>>()
        .concat();
    let e = Extracted {
        text: text.clone(),
        pages: vec![0, text.len() / 2],
    };
    let chunks = rove::chunk::Chunker::new(&t)
        .unwrap()
        .chunk(&e, "Notes")
        .unwrap();
    assert!(chunks.len() > 3);
    assert_eq!(chunks.first().unwrap().start, 0);
    assert_eq!(chunks.last().unwrap().end, text.trim_end().len());
    for pair in chunks.windows(2) {
        assert!(pair[1].start < pair[0].end);
        assert!(pair[1].end > pair[0].end);
    }
    for c in chunks {
        assert!(text.get(c.start..c.end).is_some());
        assert!(t.encode(c.embedding_text, false).unwrap().len() + 2 <= 512);
    }
}
#[test]
fn headings_split_unrelated_short_sections() {
    let t = tokenizer();
    let e = Extracted {
        text: "# Education\nPrinceton University computer science\n\n\
               # Experience\nMeta software engineer"
            .into(),
        pages: vec![],
    };
    let chunks = rove::chunk::Chunker::new(&t)
        .unwrap()
        .chunk(&e, "CV")
        .unwrap();
    assert_eq!(chunks.len(), 2);
    assert!(!e.text[chunks[0].start..chunks[0].end].contains("Meta"));
    assert!(e.text[chunks[1].start..chunks[1].end].contains("Meta"));
}
#[test]
fn docx_entities_paragraphs_and_tables_preserve_text() {
    let xml = concat!(
        r#"<w:document xmlns:w="x"><w:body>"#,
        "<w:p><w:r><w:t>Research &amp; development &#233;</w:t></w:r></w:p>",
        "<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Princeton</w:t></w:r></w:p></w:tc></w:tr></w:tbl>",
        "</w:body></w:document>",
    );
    let text = rove::extract::docx_text(xml).unwrap();
    assert!(text.contains("Research & development é\n\n"));
    assert!(text.contains("Princeton"));
    assert!(text.contains('\t'));
}

#[test]
fn corrupted_docx_xml_is_an_error_never_a_panic() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/documents");
    let xml = support::document_xml(&std::fs::read(fixtures.join("resume.docx")).unwrap());
    let mut errors = 0;
    for seed in 0..3000 {
        let corrupt = support::mutate(&xml, seed);
        let corrupt = String::from_utf8_lossy(&corrupt);
        let outcome = std::panic::catch_unwind(|| rove::extract::docx_text(&corrupt));
        let outcome = outcome.unwrap_or_else(|_| panic!("seed {seed} panicked"));
        errors += usize::from(outcome.is_err());
    }
    assert!(
        errors > 100,
        "the mutations should break most documents: {errors}"
    );
}

#[test]
fn invalid_vectors_and_incompatible_models_rejected() {
    assert!(store::decode_vector(&[0; 4]).is_err());
    let mut v = vec![0.; DIM];
    v[3] = f32::NAN;
    assert!(store::decode_vector(&store::vector_bytes(&v)).is_err());
    let dir = tempfile::tempdir().unwrap();
    let c = store::open(dir.path()).unwrap();
    store::set(&c, "model", "old").unwrap();
    assert!(Snapshot::load(&c, "new").is_err());
}
#[test]
fn unix_paths_round_trip_without_utf8() {
    use std::os::unix::ffi::OsStringExt;
    let p = PathBuf::from(std::ffi::OsString::from_vec(
        b"/docs/odd\xff\n.txt".to_vec(),
    ));
    assert_eq!(store::from_bytes(store::path_bytes(&p).to_vec()), p);
}
#[test]
fn corruption_and_size_limits_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.pdf");
    std::fs::write(&path, b"not a PDF").unwrap();
    assert!(rove::extract::extract(&path).is_err());
    let text = dir.path().join("huge.txt");
    let f = std::fs::File::create(&text).unwrap();
    f.set_len(rove::extract::MAX_INPUT + 1).unwrap();
    assert!(rove::extract::extract(&text).is_err());
}
#[test]
fn locks_are_exclusive_and_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.lock");
    let first = rove::daemon::FileLock::acquire(&path).unwrap();
    assert!(rove::daemon::FileLock::acquire(&path).is_err());
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    drop(first);
    assert!(rove::daemon::FileLock::acquire(&path).is_ok());
}
#[test]
fn schema_and_vector_storage_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let c = store::open(dir.path()).unwrap();
    assert_eq!(store::get(&c, "schema").unwrap().as_deref(), Some("1"));
    let v: Vec<_> = (0..DIM).map(|i| i as f32 / 384.).collect();
    assert_eq!(store::decode_vector(&store::vector_bytes(&v)).unwrap(), v);
    store::set(&c, "schema", "999").unwrap();
    assert!(store::open(dir.path()).is_err());
}
#[test]
fn empty_text_files_are_not_failures() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.txt");
    std::fs::write(&empty, "  \n").unwrap();
    assert!(
        rove::extract::extract(&empty)
            .unwrap()
            .text
            .trim()
            .is_empty()
    );
    let scanned = dir.path().join("scan.pdf");
    std::fs::write(&scanned, b"%PDF-1.7").unwrap();
    assert!(rove::extract::extract(&scanned).is_err());
}
#[test]
fn pdf_pages_and_docx_offsets_are_extractable() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/documents");
    let pdf = rove::extract::extract(&base.join("archive-017.pdf")).unwrap();
    assert_eq!(pdf.pages.len(), 2);
    assert!(pdf.text[pdf.pages[1]..].contains("Second World War"));
    let docx = rove::extract::extract(&base.join("resume.docx")).unwrap();
    assert!(docx.text.contains("Princeton University"));
    assert!(docx.text.contains("Meta"));
    assert!(docx.pages.is_empty());
}
#[test]
fn function_words_do_not_inject_unrelated_lexical_candidates() {
    let dir = tempfile::tempdir().unwrap();
    let ft = FullText::open_or_create(dir.path()).unwrap();
    let s = snapshot();
    ft.replace(
        &[(1, "this and that"), (2, "telescope observes stars")],
        "k",
    )
    .unwrap();
    let hits = search::text(&ft, &s, "and telescope", &[true, true, false], 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].file, 1);
    assert_eq!(
        search::text(&ft, &s, "\"this and that\"", &[true, true, false], 10).unwrap()[0].file,
        0
    );
}

#[test]
fn source_files_are_extracted_as_utf8_without_rewriting() {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("module.py", "def verify_certificate():\n    return True\n"),
        (
            "module.c",
            "/* certificate verification */\nint verify(void) { return 1; }\n",
        ),
        ("module.h", "int verify(void);\n"),
        (
            "guide.rst",
            "Certificates\n============\nVerify certificates before connecting.\n",
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        assert!(rove::extract::supported(&path));
        assert_eq!(rove::extract::extract(&path).unwrap().text, text);
    }
    let path = dir.path().join("invalid.py");
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    assert!(rove::extract::extract(&path).is_err());
}

#[test]
fn removing_a_folder_keeps_files_still_inside_another_chosen_folder() {
    let dir = tempfile::tempdir().unwrap();
    let c = store::open(dir.path()).unwrap();
    store::set(&c, "model", "test").unwrap();
    for root in ["/home/old", "/home/old/keep"] {
        c.execute("INSERT INTO roots VALUES(?1,0)", [root.as_bytes()])
            .unwrap();
    }
    for path in ["/home/old/a.txt", "/home/old/keep/b.txt", "/home/other.txt"] {
        c.execute(
            "INSERT INTO files(path, display_path, ext, hash, size, modified, body, pages)
             VALUES(?1, ?2, 'txt', 'h', 1, 1, '', '[]')",
            rusqlite::params![path.as_bytes(), path],
        )
        .unwrap();
    }
    drop(c);
    let removed =
        rove::ingest::remove_roots(dir.path(), &[PathBuf::from("/home/old")], "test").unwrap();
    assert_eq!(removed, 1);
    let c = store::read(dir.path()).unwrap();
    let left: Vec<String> = c
        .prepare("SELECT display_path FROM files ORDER BY path")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(left, ["/home/old/keep/b.txt", "/home/other.txt"]);
    let roots: i64 = c
        .query_row("SELECT count(*) FROM roots", [], |r| r.get(0))
        .unwrap();
    assert_eq!(roots, 1);
    assert_eq!(store::get(&c, "generation").unwrap().as_deref(), Some("1"));
}

/// A model folder whose weights are a pipe: loading blocks until something opens it for
/// writing, then fails the hash check. Returns the pipe.
fn model_that_loads_until_released(dir: &Path) -> PathBuf {
    let model = dir.join("model");
    std::fs::create_dir_all(model.join("onnx")).unwrap();
    let files = [
        "onnx/model.onnx",
        "tokenizer.json",
        "config.json",
        "special_tokens_map.json",
        "tokenizer_config.json",
    ];
    for file in &files[1..] {
        std::fs::write(model.join(file), "").unwrap();
    }
    let weights = model.join(files[0]);
    let made = std::process::Command::new("mkfifo")
        .arg(&weights)
        .status()
        .unwrap();
    assert!(made.success());
    let manifest: std::collections::BTreeMap<_, _> = files.iter().map(|f| (*f, "0")).collect();
    std::fs::write(
        model.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    weights
}

#[test]
fn names_and_text_answer_while_the_model_loads_and_a_failed_load_is_retried() {
    let dir = tempfile::tempdir().unwrap();
    let weights = model_that_loads_until_released(dir.path());
    let c = store::open(dir.path()).unwrap();
    let identity = rove::model::identity(&dir.path().join("model")).unwrap();
    store::set(&c, "model", &identity).unwrap();
    c.execute(
        "INSERT INTO files(path, display_path, ext, hash, size, modified, body, pages)
         VALUES(?1, ?2, 'txt', 'h', 1, 1, 'rent is due monthly', '[]')",
        rusqlite::params![b"/home/lease.txt", "/home/lease.txt"],
    )
    .unwrap();
    drop(c);

    let mut engine = search::Engine::start(dir.path(), 1).unwrap();
    let mut req = request();
    (req.query, req.directory, req.file_type, req.partial) = ("lease".into(), None, None, true);
    let response = engine.search(&req).unwrap();
    assert!(response.semantic_pending);
    assert_eq!(response.results[0].path, PathBuf::from("/home/lease.txt"));
    req.mode = Mode::Text;
    req.query = "monthly rent".into();
    let response = engine.search(&req).unwrap();
    assert!(!response.semantic_pending);
    assert_eq!(response.results.len(), 1);

    let release = || {
        std::fs::OpenOptions::new()
            .write(true)
            .open(&weights)
            .unwrap();
    };
    release();
    req.mode = Mode::Hybrid;
    req.partial = false;
    let error = engine.search(&req).unwrap_err().to_string();
    assert!(error.contains("cannot load the model"), "{error}");
    req.partial = true;
    assert!(
        engine.search(&req).unwrap().semantic_pending,
        "loading again"
    );
    release();
}

#[test]
fn equal_text_scores_rank_by_file_whatever_order_files_were_indexed() {
    let s = snapshot();
    for order in [[1, 2, 3], [3, 2, 1]] {
        let dir = tempfile::tempdir().unwrap();
        let ft = FullText::open_or_create(dir.path()).unwrap();
        let docs: Vec<(i64, &str)> = order.iter().map(|&id| (id, "telescope")).collect();
        ft.replace(&docs, "k").unwrap();
        let hits = search::text(&ft, &s, "telescope", &[true; 3], 1).unwrap();
        assert_eq!(hits[0].file, 0, "indexed in order {order:?}");
    }
}

#[test]
fn every_name_is_published_before_any_contents_and_placeholders_are_never_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("notes.txt"), "the lease ends in May").unwrap();
    std::fs::write(home.path().join("photo.jpg"), [0xff, 0xd8]).unwrap();
    // A manifest without model files: the identity is known, preparing contents fails.
    std::fs::create_dir_all(dir.path().join("model")).unwrap();
    std::fs::write(dir.path().join("model/manifest.json"), "{}").unwrap();
    let mut model = rove::model::Lazy::new(&dir.path().join("model"), 1).unwrap();
    let hashes = |dir: &Path| -> Vec<(String, String)> {
        let c = store::read(dir).unwrap();
        let mut s = c
            .prepare("SELECT display_path, hash FROM files ORDER BY path")
            .unwrap();
        let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(|r| {
            let (path, hash): (String, String) = r.unwrap();
            (path.rsplit('/').next().unwrap().to_owned(), hash)
        })
        .collect()
    };
    let mut named = Vec::new();
    let roots = [home.path().to_owned()];
    let report = rove::ingest::index(dir.path(), &roots, &mut model, &mut |s| {
        if s.named && named.is_empty() {
            named = hashes(dir.path());
        }
    })
    .unwrap();
    assert_eq!(named[0], ("notes.txt".into(), rove::ingest::PENDING.into()));
    assert_eq!(named[1].0, "photo.jpg");
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);

    let c = store::open(dir.path()).unwrap();
    c.execute("DELETE FROM failures", []).unwrap();
    c.execute("UPDATE files SET hash=?1", [rove::ingest::PENDING])
        .unwrap();
    drop(c);
    let report = rove::ingest::index(dir.path(), &roots, &mut model, &mut |_| {}).unwrap();
    assert_eq!(
        report.failures.len(),
        1,
        "the placeholder was prepared again"
    );
}

#[test]
fn a_document_not_read_yet_is_found_by_name_as_stale_from_the_indexers_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("lease notes.txt"), "the lease ends in May").unwrap();
    std::fs::create_dir_all(dir.path().join("model")).unwrap();
    std::fs::write(dir.path().join("model/manifest.json"), "{}").unwrap();
    let mut model = rove::model::Lazy::new(&dir.path().join("model"), 1).unwrap();
    let identity = model.identity.clone();
    let written = |dir: &Path| {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(dir.join("snapshot.bin")).unwrap();
        (meta.ino(), meta.mtime_nsec())
    };
    let mut found = None;
    let roots = [home.path().to_owned()];
    rove::ingest::index(dir.path(), &roots, &mut model, &mut |s| {
        if s.named && found.is_none() {
            let before = written(dir.path());
            let c = store::read(dir.path()).unwrap();
            let s = Snapshot::open(dir.path(), &c, &identity).unwrap();
            assert_eq!(
                written(dir.path()),
                before,
                "the daemon rebuilt the snapshot"
            );
            let hits = search::names(&s, "lease", &[true], 10);
            found = Some(hits.first().map(|h| s.files[h.file].stale));
        }
    })
    .unwrap();
    assert_eq!(found, Some(Some(true)));
    let before = written(dir.path());
    Snapshot::open(dir.path(), &store::read(dir.path()).unwrap(), &identity).unwrap();
    assert_eq!(
        written(dir.path()),
        before,
        "the last snapshot is current too"
    );
}
