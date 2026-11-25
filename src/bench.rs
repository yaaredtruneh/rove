use crate::{
    dot,
    model::{DIM, Model, REVISION},
};
use anyhow::{Result, ensure};
use serde_json::json;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    time::Instant,
};

pub fn percentile(values: &[f64], p: f64) -> f64 {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    v[((v.len() as f64 * p).ceil() as usize)
        .saturating_sub(1)
        .min(v.len() - 1)]
}
pub fn stats(v: &[f64]) -> serde_json::Value {
    json!({"p50_ms":percentile(v,0.50),"p95_ms":percentile(v,0.95),"p99_ms":percentile(v,0.99)})
}
pub fn elapsed(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.
}
pub fn generated(i: usize) -> String {
    let subjects = [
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
    let actions = [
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
        "Research record {i}: {}. This report {} for district {} in year {}. The sample includes {} observations from site {} and discusses uncertainty, limitations, and future work.",
        subjects[i % 16],
        actions[(i / 16) % 8],
        (i / 128) % 997,
        1980 + (i / 997) % 47,
        13 + i % 987,
        i * 7919 % 104729
    )
}
pub fn experiment(dir: &Path, n: usize, runs: usize, threads: usize) -> Result<()> {
    ensure!(
        (1..=100000).contains(&n) && runs >= 200,
        "chunks must be 1..100000 and runs >=200"
    );
    let start = Instant::now();
    let mut model = Model::load(&dir.join("model"), threads)?;
    let cold = elapsed(start);
    let cache = dir.join(format!(
        "experiment-{n}-{}.f32",
        blake3::hash(model.identity.as_bytes()).to_hex()
    ));
    let build = Instant::now();
    let mut vectors = Vec::with_capacity(n * DIM);
    if cache.exists() {
        let mut bytes = Vec::new();
        fs::File::open(&cache)?.read_to_end(&mut bytes)?;
        ensure!(bytes.len() == n * DIM * 4, "invalid experiment vector file");
        vectors.extend(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|x| f32::from_le_bytes(*x)),
        );
    } else {
        let mut f = std::io::BufWriter::new(fs::File::create(cache.with_extension("tmp"))?);
        for offset in (0..n).step_by(32) {
            let texts: Vec<_> = (offset..(offset + 32).min(n)).map(generated).collect();
            for v in model.documents(&texts)? {
                for x in &v {
                    f.write_all(&x.to_le_bytes())?;
                }
                vectors.extend(v);
            }
            if offset % 3200 == 0 {
                eprintln!("Embedded {offset}/{n}");
            }
        }
        f.flush()?;
        f.get_ref().sync_all()?;
        fs::rename(cache.with_extension("tmp"), &cache)?;
    }
    let preparation_ms = elapsed(build);
    let queries = [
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
    for q in &queries {
        model.query(q)?;
    }
    let (mut embedding, mut lookup, mut total) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..runs {
        let t = Instant::now();
        let e = Instant::now();
        let q = model.query(queries[i % queries.len()])?;
        embedding.push(elapsed(e));
        let l = Instant::now();
        let mut top: Vec<(usize, f32)> = Vec::with_capacity(11);
        for (id, v) in vectors.as_chunks::<DIM>().0.iter().enumerate() {
            let s = dot(&q, v);
            if top.len() < 10 || s > top.last().unwrap().1 {
                top.push((id, s));
                top.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
                top.truncate(10);
            }
        }
        std::hint::black_box(top);
        lookup.push(elapsed(l));
        total.push(elapsed(t));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"experiment":"direct real-model semantic baseline; generated corpus is performance-only", "model":"BAAI/bge-small-en-v1.5","revision":REVISION,"threads":threads,"runtime":"ONNX CPU","dimensions":DIM,"chunks":n,"runs":runs,"warmup":queries.len(),"result_cache":false,"cold_model_load_ms":cold,"vector_prepare_or_load_ms":preparation_ms,"vector_bytes":n*DIM*4,"embedding":stats(&embedding),"exact_lookup":stats(&lookup),"direct_total":stats(&total)})
        )?
    );
    Ok(())
}

pub fn quality_direct(dir: &Path, threads: usize) -> Result<()> {
    let docs: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../tests/fixtures/corpus.json"))?;
    let labels: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../tests/fixtures/queries.json"))?;
    let mut model = Model::load(&dir.join("model"), threads)?;
    let text: Vec<String> = docs
        .iter()
        .map(|x| x["text"].as_str().unwrap().to_owned())
        .collect();
    let vectors = model.documents(&text)?;
    let mut rows = Vec::new();
    let (mut semantic_hits, mut keyword_hits) = (0, 0);
    for label in labels {
        let query = label["query"].as_str().unwrap();
        let q = model.query(query)?;
        let mut semantic: Vec<_> = vectors
            .iter()
            .enumerate()
            .map(|(i, v)| (i, dot(v, &q)))
            .collect();
        semantic.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let terms: Vec<_> = query
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let mut keyword: Vec<_> = text
            .iter()
            .enumerate()
            .map(|(i, t)| {
                (
                    i,
                    terms
                        .iter()
                        .filter(|term| t.to_lowercase().contains(term.as_str()))
                        .count(),
                )
            })
            .filter(|(_, n)| *n > 0)
            .collect();
        keyword.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let sem: Vec<_> = semantic
            .iter()
            .take(3)
            .map(|(i, _)| docs[*i]["path"].clone())
            .collect();
        let key: Vec<_> = keyword
            .iter()
            .take(3)
            .map(|(i, _)| docs[*i]["path"].clone())
            .collect();
        if !label["expected"].is_null() {
            semantic_hits += usize::from(sem.contains(&label["expected"]));
            keyword_hits += usize::from(key.contains(&label["expected"]));
        }
        rows.push(json!({"label":label,"semantic_top3":sem,"simple_keyword_top3":key}));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"stage":"initial direct model evaluation; simple token-overlap baseline, not final FTS/hybrid evaluation","positive_queries":30,"unrelated_queries":4,"semantic_top3_hits":semantic_hits,"simple_keyword_top3_hits":keyword_hits,"rows":rows})
        )?
    );
    Ok(())
}

pub const QUERIES: &[&str] = &[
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
pub fn prepare_engine(dir: &Path, n: usize, threads: usize) -> Result<()> {
    use crate::{search::Snapshot, store};
    use rusqlite::params;
    ensure!((1..=100000).contains(&n), "chunks must be 1..100000");
    let model = Model::load(&dir.join("model"), threads)?;
    let cache = dir.join(format!(
        "experiment-{n}-{}.f32",
        blake3::hash(model.identity.as_bytes()).to_hex()
    ));
    let bytes = fs::read(cache).map_err(|e| {
        anyhow::anyhow!("run `rove bench --chunks {n}` first to precompute passage vectors: {e}")
    })?;
    ensure!(bytes.len() == n * DIM * 4, "invalid vector cache");
    let mut conn = store::open(dir)?;
    let count: i64 = conn.query_row("SELECT count(*) FROM files", [], |r| r.get(0))?;
    ensure!(
        count == 0 || store::get(&conn, "benchmark")?.as_deref() == Some("generated-v1"),
        "refusing to overwrite a non-benchmark index; use an isolated --data-dir"
    );
    let tx = conn.transaction()?;
    tx.execute_batch("DELETE FROM chunks; DELETE FROM files; DELETE FROM fts; DELETE FROM roots; DELETE FROM failures;")?;
    {
        let mut file=tx.prepare("INSERT INTO files(id,path,display_path,ext,hash,size,modified,body,pages) VALUES(?1,?2,?3,'txt',?4,?5,0,?6,'[]')")?;
        let mut chunk =
            tx.prepare("INSERT INTO chunks(file_id,start,end,vector) VALUES(?1,0,?2,?3)")?;
        let mut fts = tx.prepare("INSERT INTO fts(rowid,body) VALUES(?1,?2)")?;
        for i in 0..n {
            let id = (i + 1) as i64;
            let body = generated(i);
            let path = format!("/synthetic-performance-corpus/research-{i:06}.txt");
            file.execute(params![
                id,
                path.as_bytes(),
                path,
                blake3::hash(body.as_bytes()).to_hex().to_string(),
                body.len() as i64,
                body
            ])?;
            chunk.execute(params![
                id,
                body.len() as i64,
                &bytes[i * DIM * 4..(i + 1) * DIM * 4]
            ])?;
            fts.execute(params![id, body])?;
        }
    }
    store::set(&tx, "model", &model.identity)?;
    store::set(&tx, "benchmark", "generated-v1")?;
    let generation = store::get(&tx, "generation")?.unwrap().parse::<u64>()? + 1;
    store::set(&tx, "generation", &generation.to_string())?;
    tx.commit()?;
    conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    conn.execute_batch("BEGIN")?;
    let snapshot = Snapshot::load(&conn, &model.identity)?;
    ensure!(
        snapshot.passages.len() == n,
        "benchmark chunk count mismatch"
    );
    conn.execute_batch("COMMIT")?;
    eprintln!("Prepared persistent performance-only index: {n} distinct passages/files");
    Ok(())
}
pub fn quality_engine(dir: &Path, threads: usize) -> Result<()> {
    use crate::search::{Engine, Mode, Request};
    let labels: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../tests/fixtures/queries.json"))?;
    let mut engine = Engine::load(dir, threads)?;
    let mut rows = Vec::new();
    let mut counts = std::collections::BTreeMap::new();
    for (name, mode) in [
        ("name", Mode::Name),
        ("text", Mode::Text),
        ("semantic", Mode::Semantic),
        ("hybrid", Mode::Hybrid),
    ] {
        let mut hits = 0;
        for label in &labels {
            let response = engine.search(&Request {
                version: 1,
                query: label["query"].as_str().unwrap().into(),
                mode,
                limit: 3,
                directory: None,
                file_type: None,
            })?;
            let top: Vec<_> = response
                .results
                .iter()
                .map(|h| h.path.file_name().unwrap().to_string_lossy().to_string())
                .collect();
            let expected = label["expected"].as_str();
            let hit = expected.map(|expected| top.iter().any(|p| p == expected));
            if hit == Some(true) {
                hits += 1;
            }
            rows.push(json!({"mode":name,"label":label,"top3":top,"hit":hit,"excerpts":response.results.iter().map(|h|&h.excerpt).collect::<Vec<_>>()}));
        }
        counts.insert(name, hits);
    }
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"corpus":"24 short authored fixtures; not a real-user corpus","positive_queries":30,"unrelated_queries":4,"top3_hits":counts,"unrelated_policy":"No calibrated abstention; semantic mode returns nearest neighbors even for unrelated queries. See rows.","rows":rows})
        )?
    );
    Ok(())
}
pub fn engine_bench(dir: &Path, runs: usize, threads: usize, ipc: bool) -> Result<()> {
    use crate::{
        daemon,
        search::{Engine, Mode, Request, Response},
    };
    ensure!(runs >= 200, "at least 200 measured queries required");
    let load = Instant::now();
    let mut engine = Engine::load(dir, threads)?;
    let cold = elapsed(load);
    let files = engine.snapshot.files.len();
    let chunks = engine.snapshot.passages.len();
    let mut reports = Vec::new();
    for (name, mode) in [
        ("name", Mode::Name),
        ("text", Mode::Text),
        ("semantic", Mode::Semantic),
        ("hybrid", Mode::Hybrid),
    ] {
        for transport in if ipc {
            vec!["direct", "socket", "cli-process"]
        } else {
            vec!["direct"]
        } {
            let mut measured: Vec<Response> = Vec::new();
            let mut observed = Vec::new();
            for i in 0..(runs + QUERIES.len()) {
                let query = if i % 7 == 0 {
                    format!("research-{:06}", (i * 7919) % files.max(1))
                } else {
                    QUERIES[i % QUERIES.len()].to_owned()
                };
                let request = Request {
                    version: 1,
                    query,
                    mode,
                    limit: 10,
                    directory: None,
                    file_type: None,
                };
                let t = Instant::now();
                let response = match transport {
                    "direct" => engine.search(&request)?,
                    "socket" => daemon::query(dir, &request)?,
                    _ => {
                        let out = std::process::Command::new(std::env::current_exe()?)
                            .arg("--data-dir")
                            .arg(dir)
                            .arg("--json")
                            .arg("--mode")
                            .arg(name)
                            .arg(&request.query)
                            .output()?;
                        ensure!(
                            out.status.success(),
                            "CLI query failed: {}",
                            String::from_utf8_lossy(&out.stderr)
                        );
                        serde_json::from_slice(&out.stdout)?
                    }
                };
                if i >= QUERIES.len() {
                    observed.push(elapsed(t));
                    measured.push(response);
                }
            }
            let stage = |f: fn(&crate::search::Timings) -> f64| {
                stats(&measured.iter().map(|r| f(&r.timings)).collect::<Vec<_>>())
            };
            reports.push(json!({"mode":name,"transport":transport,"observed":stats(&observed),"name":stage(|t|t.name_ms),"text":stage(|t|t.text_ms),"embedding":stage(|t|t.embedding_ms),"vector":stage(|t|t.vector_ms),"merge":stage(|t|t.merge_ms),"engine":stage(|t|t.engine_total_ms)}));
        }
    }
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    let rss = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) == 0 {
            Some(usage.assume_init().ru_maxrss)
        } else {
            None
        }
    };
    let disk = fs::metadata(dir.join("index.sqlite3"))?.len();
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"model":"BAAI/bge-small-en-v1.5","revision":REVISION,"runtime":"ONNX Runtime CPU","threads":threads,"files":files,"chunks":chunks,"dimensions":DIM,"runs_per_mode_transport":runs,"warmups_per_mode_transport":QUERIES.len(),"result_cache":false,"index_mode":"exact float32 scan","cold_engine_load_ms":cold,"index_bytes":disk,"harness_max_rss_bytes_macos":rss,"reports":reports})
        )?
    );
    Ok(())
}
