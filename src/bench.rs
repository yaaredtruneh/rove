//! Latency benchmarks on a generated corpus, and a quality check on the CC0 fixtures.
//!
//! The generated passages differ in topic, wording, site and year so vectors are
//! distinct, but they are performance inputs only: nothing here measures retrieval
//! quality on real files. For that, see [`crate::eval`] and `benchmarks/`.

use crate::{
    daemon, elapsed_ms,
    model::{DIM, Model, REVISION},
    search::{Engine, Mode, Request, Response, Snapshot, Timings},
    store,
    vector::dot,
};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Instant,
};

/// Topic queries, used both as warmups and measured searches.
const QUERIES: &[&str] = &[
    "ocean wildlife conservation",
    "housing affordability",
    "history of castles",
    "software testing",
    "medical treatment outcomes",
    "stars and planets",
    "safe food storage",
    "rising temperatures",
    "learning an instrument",
    "train service planning",
    "saving for old age",
    "watering crops",
    "employee legal agreements",
    "electric vehicle batteries",
    "building design",
    "learning French",
];

const MODES: [(&str, Mode); 4] = [
    ("name", Mode::Name),
    ("text", Mode::Text),
    ("semantic", Mode::Semantic),
    ("hybrid", Mode::Hybrid),
];

/// The value below which a fraction `p` of `values` falls (nearest rank).
pub fn percentile(values: &[f64], p: f64) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    v[((v.len() as f64 * p).ceil() as usize)
        .saturating_sub(1)
        .min(v.len() - 1)]
}

/// p50, p95 and p99 of a set of millisecond timings.
pub fn stats(v: &[f64]) -> Value {
    json!({
        "p50_ms": percentile(v, 0.50),
        "p95_ms": percentile(v, 0.95),
        "p99_ms": percentile(v, 0.99),
    })
}

/// The `i`th generated passage. Deterministic, and distinct for every `i`.
pub fn generated(i: usize) -> String {
    const SUBJECTS: [&str; 16] = [
        "marine biology",
        "housing policy",
        "medieval history",
        "software engineering",
        "clinical medicine",
        "astronomy",
        "food safety",
        "climate science",
        "music education",
        "railway transport",
        "retirement savings",
        "agricultural irrigation",
        "employment contracts",
        "battery chemistry",
        "urban architecture",
        "language learning",
    ];
    const ACTIONS: [&str; 8] = [
        "compares field observations",
        "summarizes experimental findings",
        "reviews annual costs",
        "explains the safety procedures",
        "evaluates competing proposals",
        "documents long-term outcomes",
        "examines historical evidence",
        "describes practical recommendations",
    ];
    format!(
        "Research record {i}: {}. This report {} for district {} in year {}. The sample \
         includes {} observations from site {} and discusses uncertainty, limitations, and \
         future work.",
        SUBJECTS[i % 16],
        ACTIONS[(i / 16) % 8],
        (i / 128) % 997,
        1980 + (i / 997) % 47,
        13 + i % 987,
        i * 7919 % 104_729
    )
}

fn vector_cache(dir: &Path, n: usize, model: &Model) -> PathBuf {
    let identity = blake3::hash(model.identity.as_bytes()).to_hex();
    dir.join(format!("experiment-{n}-{identity}.f32"))
}

/// Vectors for the first `n` generated passages, embedded once and then read from a
/// cache file next to the index.
fn generated_vectors(dir: &Path, n: usize, model: &mut Model) -> Result<Vec<f32>> {
    let cache = vector_cache(dir, n, model);
    if let Ok(bytes) = fs::read(&cache) {
        ensure!(bytes.len() == n * DIM * 4, "invalid experiment vector file");
        let floats = bytes.as_chunks::<4>().0.iter();
        return Ok(floats.map(|x| f32::from_le_bytes(*x)).collect());
    }
    let mut vectors = Vec::with_capacity(n * DIM);
    let partial = cache.with_extension("tmp");
    let mut f = std::io::BufWriter::new(fs::File::create(&partial)?);
    for offset in (0..n).step_by(32) {
        let texts: Vec<_> = (offset..(offset + 32).min(n)).map(generated).collect();
        for x in model.documents(&texts)?.into_iter().flatten() {
            f.write_all(&x.to_le_bytes())?;
            vectors.push(x);
        }
        if offset % 3200 == 0 {
            eprintln!("Embedded {offset}/{n}");
        }
    }
    f.flush()?;
    f.get_ref().sync_all()?;
    fs::rename(partial, &cache)?;
    Ok(vectors)
}

/// The ten best vectors for `q` by exact scan, the way the first prototype searched.
fn top_ten(q: &[f32], vectors: &[f32]) -> Vec<(usize, f32)> {
    let mut top: Vec<(usize, f32)> = Vec::with_capacity(11);
    for (id, v) in vectors.as_chunks::<DIM>().0.iter().enumerate() {
        let s = dot(q, v);
        if top.len() < 10 || top.last().is_some_and(|last| s > last.1) {
            top.push((id, s));
            top.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            top.truncate(10);
        }
    }
    top
}

/// Query embedding plus exact scan over `n` generated passages, without the engine.
/// Prints JSON timings.
pub fn experiment(dir: &Path, n: usize, runs: usize, threads: usize) -> Result<()> {
    ensure!(
        (1..=100_000).contains(&n) && runs >= 200,
        "chunks must be 1..100000 and runs >=200"
    );
    let start = Instant::now();
    let mut model = Model::load(&dir.join("model"), threads)?;
    let cold = elapsed_ms(start);
    let build = Instant::now();
    let vectors = generated_vectors(dir, n, &mut model)?;
    let preparation_ms = elapsed_ms(build);
    for q in QUERIES {
        model.query(q)?;
    }
    let (mut embedding, mut lookup, mut total) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..runs {
        let t = Instant::now();
        let q = model.query(QUERIES[i % QUERIES.len()])?;
        embedding.push(elapsed_ms(t));
        let l = Instant::now();
        std::hint::black_box(top_ten(&q, &vectors));
        lookup.push(elapsed_ms(l));
        total.push(elapsed_ms(t));
    }
    print_json(&json!({
        "experiment": "direct real-model semantic baseline; generated corpus is performance-only",
        "model": "BAAI/bge-small-en-v1.5", "revision": REVISION, "threads": threads,
        "runtime": "ONNX CPU", "dimensions": DIM, "chunks": n, "runs": runs,
        "warmup": QUERIES.len(), "result_cache": false, "cold_model_load_ms": cold,
        "vector_prepare_or_load_ms": preparation_ms, "vector_bytes": n * DIM * 4,
        "embedding": stats(&embedding), "exact_lookup": stats(&lookup),
        "direct_total": stats(&total),
    }))
}

/// Replaces the index in `dir` with `n` generated passages, one file each, using the
/// vectors cached by [`experiment`]. Refuses to touch an index of real files.
pub fn prepare_engine(dir: &Path, n: usize, threads: usize) -> Result<()> {
    ensure!((1..=100_000).contains(&n), "chunks must be 1..100000");
    let model = Model::load(&dir.join("model"), threads)?;
    let bytes = fs::read(vector_cache(dir, n, &model)).with_context(|| {
        format!("run `rove bench --chunks {n}` first to precompute passage vectors")
    })?;
    ensure!(bytes.len() == n * DIM * 4, "invalid vector cache");
    let mut conn = store::open(dir)?;
    let count: i64 = conn.query_row("SELECT count(*) FROM files", [], |r| r.get(0))?;
    ensure!(
        count == 0 || store::get(&conn, "benchmark")?.as_deref() == Some("generated-v1"),
        "refusing to overwrite a non-benchmark index; use an isolated --data-dir"
    );
    let tx = conn.transaction()?;
    tx.execute_batch(
        "DELETE FROM chunks; DELETE FROM files; DELETE FROM fts;
         DELETE FROM roots; DELETE FROM failures;",
    )?;
    write_generated(&tx, n, &bytes)?;
    store::set(&tx, "model", &model.identity)?;
    store::set(&tx, "benchmark", "generated-v1")?;
    let generation = store::generation(&tx)? + 1;
    store::set(&tx, "generation", &generation.to_string())?;
    tx.commit()?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); BEGIN")?;
    let snapshot = Snapshot::load(&conn, &model.identity)?;
    ensure!(
        snapshot.passages.len() == n,
        "benchmark chunk count mismatch"
    );
    conn.execute_batch("COMMIT")?;
    eprintln!("Prepared persistent performance-only index: {n} distinct passages/files");
    Ok(())
}

fn write_generated(tx: &rusqlite::Transaction, n: usize, vectors: &[u8]) -> Result<()> {
    let mut file = tx.prepare(
        "INSERT INTO files(id, path, display_path, ext, hash, size, modified, body, pages)
         VALUES(?1, ?2, ?3, 'txt', ?4, ?5, 0, ?6, '[]')",
    )?;
    let mut chunk =
        tx.prepare("INSERT INTO chunks(file_id, start, end, vector) VALUES(?1, 0, ?2, ?3)")?;
    for (i, vector) in vectors
        .as_chunks::<{ DIM * 4 }>()
        .0
        .iter()
        .take(n)
        .enumerate()
    {
        let id = i as i64 + 1;
        let body = generated(i);
        let path = format!("/synthetic-performance-corpus/research-{i:06}.txt");
        let hash = blake3::hash(body.as_bytes()).to_hex().to_string();
        let size = body.len() as i64;
        file.execute(params![id, path.as_bytes(), path, hash, size, body])?;
        chunk.execute(params![id, size, vector])?;
    }
    Ok(())
}

/// Top-3 hit counts per mode on the 24 authored fixtures in `tests/fixtures`, which
/// must be what `dir` indexes.
pub fn quality_engine(dir: &Path, threads: usize) -> Result<()> {
    let labels: Vec<Value> = serde_json::from_str(include_str!("../tests/fixtures/queries.json"))?;
    let mut engine = Engine::load(dir, threads)?;
    let mut rows = Vec::new();
    let mut counts = BTreeMap::new();
    for (name, mode) in MODES {
        let mut hits = 0;
        for label in &labels {
            let query = label["query"].as_str().context("label without a query")?;
            let response = engine.search(&request(query.into(), mode, 3))?;
            let top: Vec<_> = response
                .results
                .iter()
                .map(|h| crate::ui::file_name(&h.path))
                .collect();
            let hit = label["expected"]
                .as_str()
                .map(|expected| top.iter().any(|p| p == expected));
            hits += usize::from(hit == Some(true));
            let excerpts: Vec<_> = response.results.iter().map(|h| &h.excerpt).collect();
            rows.push(json!({
                "mode": name, "label": label, "top3": top, "hit": hit, "excerpts": excerpts,
            }));
        }
        counts.insert(name, hits);
    }
    print_json(&json!({
        "corpus": "24 short authored fixtures; not a real-user corpus",
        "positive_queries": 30, "unrelated_queries": 4, "top3_hits": counts,
        "unrelated_policy": "No calibrated abstention; semantic mode returns nearest \
                             neighbors even for unrelated queries. See rows.",
        "rows": rows,
    }))
}

/// Per-stage latency of every mode on the index in `dir`: in process, and with `ipc`
/// also through the daemon's socket and as a separate `rove` process per query.
pub fn engine_bench(dir: &Path, runs: usize, threads: usize, ipc: bool) -> Result<()> {
    ensure!(runs >= 200, "at least 200 measured queries required");
    let load = Instant::now();
    let mut engine = Engine::load(dir, threads)?;
    let cold = elapsed_ms(load);
    let files = engine.snapshot.files.len();
    let chunks = engine.snapshot.passages.len();
    let transports: &[&str] = if ipc {
        &["direct", "socket", "cli-process"]
    } else {
        &["direct"]
    };
    let mut reports = Vec::new();
    for (name, mode) in MODES {
        for &transport in transports {
            let mut measure = |request: &Request| match transport {
                "direct" => engine.search(request),
                "socket" => daemon::query(dir, request),
                _ => cli_search(dir, name, &request.query),
            };
            let (observed, measured) = measure_runs(runs, files, mode, &mut measure)?;
            reports.push(report(name, transport, &observed, &measured));
        }
    }
    let disk = fs::metadata(dir.join("index.sqlite3"))?.len();
    print_json(&json!({
        "model": "BAAI/bge-small-en-v1.5", "revision": REVISION,
        "runtime": "ONNX Runtime CPU", "threads": threads, "files": files, "chunks": chunks,
        "dimensions": DIM, "runs_per_mode_transport": runs,
        "warmups_per_mode_transport": QUERIES.len(), "result_cache": false,
        "index_mode": "exact float32 scan", "cold_engine_load_ms": cold, "index_bytes": disk,
        "harness_max_rss_bytes_macos": max_rss(), "reports": reports,
    }))
}

/// Runs warmups then `runs` measured searches; every seventh is a filename query.
fn measure_runs(
    runs: usize,
    files: usize,
    mode: Mode,
    search: &mut impl FnMut(&Request) -> Result<Response>,
) -> Result<(Vec<f64>, Vec<Response>)> {
    let (mut observed, mut measured) = (Vec::new(), Vec::new());
    for i in 0..runs + QUERIES.len() {
        let query = if i % 7 == 0 {
            format!("research-{:06}", (i * 7919) % files.max(1))
        } else {
            QUERIES[i % QUERIES.len()].to_owned()
        };
        let t = Instant::now();
        let response = search(&request(query, mode, 10))?;
        if i >= QUERIES.len() {
            observed.push(elapsed_ms(t));
            measured.push(response);
        }
    }
    Ok((observed, measured))
}

fn report(mode: &str, transport: &str, observed: &[f64], measured: &[Response]) -> Value {
    let stage =
        |f: fn(&Timings) -> f64| stats(&measured.iter().map(|r| f(&r.timings)).collect::<Vec<_>>());
    json!({
        "mode": mode, "transport": transport, "observed": stats(observed),
        "name": stage(|t| t.name_ms), "text": stage(|t| t.text_ms),
        "embedding": stage(|t| t.embedding_ms), "vector": stage(|t| t.vector_ms),
        "merge": stage(|t| t.merge_ms), "engine": stage(|t| t.engine_total_ms),
    })
}

fn request(query: String, mode: Mode, limit: usize) -> Request {
    Request {
        version: 1,
        query,
        mode,
        limit,
        directory: None,
        file_type: None,
    }
}

fn cli_search(dir: &Path, mode: &str, query: &str) -> Result<Response> {
    let out = Command::new(std::env::current_exe()?)
        .arg("--data-dir")
        .arg(dir)
        .args(["--json", "--mode", mode, query])
        .output()?;
    ensure!(
        out.status.success(),
        "CLI query failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Peak resident memory of this process, in bytes on macOS.
fn max_rss() -> Option<i64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage writes a complete rusage into the pointer when it returns 0,
    // and only then is the value read.
    #[allow(unsafe_code, reason = "getrusage is a libc call")]
    unsafe {
        (libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) == 0)
            .then(|| usage.assume_init().ru_maxrss)
    }
}

#[allow(
    clippy::print_stdout,
    reason = "the benchmark report is the command's output"
)]
fn print_json(value: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}
