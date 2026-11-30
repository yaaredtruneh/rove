//! The embedding model: BAAI bge-small-en-v1.5, run locally with ONNX Runtime.
//!
//! The model files are downloaded once from a pinned revision and verified against a
//! manifest of their BLAKE3 hashes; a load hashes them again whenever their size,
//! times or inode changed since the last check. The manifest's hash, together with
//! [`CONFIG`], is the model's identity: an index records the identity it was built
//! with, and refuses to mix vectors from another model or chunker.

use crate::chunk::Chunker;
use anyhow::{Context, Result, anyhow, ensure};
use fastembed::{
    AutoDevicePolicy, InitOptionsUserDefined, Pooling, TextEmbedding, TokenizerFiles,
    UserDefinedEmbeddingModel,
};
use std::{
    fmt::Write,
    fs,
    os::unix::fs::MetadataExt,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The Hugging Face commit the model files are downloaded from.
pub const REVISION: &str = "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a";
/// Dimensions of each vector.
pub const DIM: usize = 384;
/// Everything that changes vectors besides the files: model and revision, pooling,
/// normalization, dimension, and chunker version with its window and overlap.
pub const CONFIG: &str =
    "bge-small-en-v1.5:5c38ec7c405ec4b44b94cc5a9bb96e735b38267a:cls:l2:384:chunk-v1-300-40";
/// bge's instruction for queries; passages are embedded without it.
pub const QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";
/// Written next to the manifest once every file matched it.
const STAMP: &str = "verified";
/// File times come from a coarse clock, so a write right after a check can leave them
/// unchanged; files changed more recently than this are hashed on every load.
const SETTLED: Duration = Duration::from_secs(2);
const FILES: &[&str] = &[
    "onnx/model.onnx",
    "tokenizer.json",
    "config.json",
    "special_tokens_map.json",
    "tokenizer_config.json",
];

/// Downloads missing model files into `dir` (about 130 MB) and writes the manifest.
pub fn fetch(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir.join("onnx"))?;
    for file in FILES {
        let target = dir.join(file);
        if target.exists() {
            continue;
        }
        let url =
            format!("https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/{REVISION}/{file}");
        let temp = target.with_extension("download");
        eprintln!("Downloading {file} from pinned model {REVISION}");
        let status = Command::new("curl")
            .args([
                "--fail",
                "--location",
                "--retry",
                "3",
                "--proto",
                "=https",
                "--tlsv1.2",
                "--progress-bar",
                "--output",
            ])
            .arg(&temp)
            .arg(url)
            .status()?;
        ensure!(status.success(), "model download failed: {file}");
        fs::rename(temp, target)?;
    }
    // A content manifest is also the index compatibility identity. Offline load verifies it.
    let mut hashes = std::collections::BTreeMap::new();
    for file in FILES {
        hashes.insert(
            *file,
            blake3::hash(&fs::read(dir.join(file))?)
                .to_hex()
                .to_string(),
        );
    }
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec_pretty(&hashes)?,
    )?;
    Ok(())
}

/// A loaded, verified model.
pub struct Model {
    pub inner: TextEmbedding,
    /// Splits documents into passages with this model's tokenizer.
    pub chunker: Chunker,
    /// See the module docs.
    pub identity: String,
}

/// Embeds an index run's passages on worker threads, each with its own model, one
/// passage at a time: batching pads every passage to the longest, which costs more than
/// it saves. Workers start on first use, so a run with no changed files never loads the
/// model.
pub struct Lazy {
    dir: PathBuf,
    threads: usize,
    workers: usize,
    pub identity: String,
    pool: Option<Pool>,
    /// Files numbered so far; numbers never repeat, so a result left in the pool from
    /// an earlier run cannot be taken for a file of this one.
    files: u64,
}

/// A passage's number in the run, and its vector or why it has none.
pub type Embedded = (u64, Result<Vec<f32>>);

struct Pool {
    chunker: Chunker,
    jobs: mpsc::SyncSender<(u64, String)>,
    done: mpsc::Receiver<Embedded>,
}

impl Lazy {
    /// Reads only the manifest, which is enough to know the identity. Each worker's
    /// model runs on `threads` threads; there are as many workers as fit the cores,
    /// at most four, since each holds its own copy of the model (~200 MB).
    pub fn new(dir: &Path, threads: usize) -> Result<Self> {
        let cores = thread::available_parallelism().map_or(1, usize::from);
        Ok(Self {
            dir: dir.to_owned(),
            threads,
            workers: (cores / threads.max(1)).clamp(1, 4),
            identity: identity(dir)?,
            pool: None,
            files: 0,
        })
    }

    fn pool(&mut self) -> Result<&mut Pool> {
        if self.pool.is_none() {
            let pool = Pool::start(&self.dir, self.threads, self.workers, &self.identity)?;
            self.pool = Some(pool);
        }
        self.pool.as_mut().context("model not loaded")
    }

    /// The model's chunker, starting the workers on first use.
    pub fn chunker(&mut self) -> Result<&Chunker> {
        Ok(&self.pool()?.chunker)
    }

    /// A new number for a file whose passages are submitted.
    pub fn number_file(&mut self) -> u64 {
        self.files += 1;
        self.files
    }

    /// Queues a passage, waiting while the workers are busy.
    pub fn submit(&mut self, number: u64, text: String) -> Result<()> {
        let pool = self.pool()?;
        pool.jobs
            .send((number, text))
            .map_err(|_| anyhow::anyhow!("embedding workers stopped"))
    }

    /// A finished passage, waiting for one if `wait`.
    pub fn finished(&self, wait: bool) -> Result<Option<Embedded>> {
        let Some(pool) = &self.pool else {
            return Ok(None);
        };
        let stopped = || anyhow::anyhow!("embedding workers stopped");
        if wait {
            return pool.done.recv().map(Some).map_err(|_| stopped());
        }
        match pool.done.try_recv() {
            Ok(done) => Ok(Some(done)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(stopped()),
        }
    }
}

impl Pool {
    /// Loads a model per worker, in parallel, and fails if any load fails.
    fn start(dir: &Path, threads: usize, workers: usize, identity: &str) -> Result<Self> {
        let (jobs, queue) = mpsc::sync_channel::<(u64, String)>(workers * 4);
        let queue = Arc::new(Mutex::new(queue));
        let (finished, done) = mpsc::channel();
        let (ready, loaded) = mpsc::channel();
        for _ in 0..workers {
            let (queue, finished, ready) = (Arc::clone(&queue), finished.clone(), ready.clone());
            let dir = dir.to_owned();
            thread::spawn(move || {
                let mut model = match Model::load(&dir, threads) {
                    Ok(model) => model,
                    Err(e) => return drop(ready.send(Err(e))),
                };
                let _ = ready.send(Ok((model.chunker.clone(), model.identity.clone())));
                drop(ready);
                // Holding the lock while waiting hands each passage to one idle worker.
                while let Some((number, text)) = queue.lock().ok().and_then(|q| q.recv().ok()) {
                    // A panic must still answer, or the indexer waits for this passage forever.
                    let embedded = panic::catch_unwind(AssertUnwindSafe(|| {
                        model
                            .documents(&[text])?
                            .pop()
                            .context("the model returned no vector")
                    }));
                    let vector = embedded
                        .unwrap_or_else(|_| Err(anyhow!("the model crashed on this passage")));
                    if finished.send((number, vector)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(ready);
        let mut chunker = None;
        for worker in loaded {
            let (worker_chunker, worker_identity) = worker?;
            ensure!(worker_identity == identity, "model changed while loading");
            chunker.get_or_insert(worker_chunker);
        }
        Ok(Self {
            chunker: chunker.context("no embedding workers")?,
            jobs,
            done,
        })
    }
}

/// The identity of the model in `dir`, from its manifest alone.
pub fn identity(dir: &Path) -> Result<String> {
    let manifest = fs::read(dir.join("manifest.json"))
        .context("model unavailable; run `rove model fetch` first")?;
    Ok(manifest_identity(&manifest))
}
fn manifest_identity(manifest: &[u8]) -> String {
    format!("{CONFIG}:{}", blake3::hash(manifest).to_hex())
}

/// What a file's contents can't change without changing: any write updates the change
/// time, which no program can set back. `None` while a file changed too recently.
fn stamp(dir: &Path, files: &[&str], manifest: &[u8], now: SystemTime) -> Result<Option<String>> {
    let mut stamp = blake3::hash(manifest).to_hex().to_string();
    let settled = now.duration_since(UNIX_EPOCH)?.saturating_sub(SETTLED);
    for file in files {
        let m = fs::metadata(dir.join(file))?;
        let (Ok(secs), Ok(nanos)) = (m.ctime().try_into(), m.ctime_nsec().try_into()) else {
            return Ok(None);
        };
        if Duration::new(secs, nanos) >= settled {
            return Ok(None);
        }
        write!(
            stamp,
            "\n{file} {} {} {} {}.{} {}.{}",
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec()
        )?;
    }
    Ok(Some(stamp))
}

/// Checks `files` against the manifest's hashes, unless they are untouched since the
/// last check. The stamp is taken before hashing, so a write during the check still
/// forces the next one.
fn verify(dir: &Path, files: &[&str], manifest: &[u8], now: SystemTime) -> Result<()> {
    let stamp = stamp(dir, files, manifest, now)?;
    if let Some(stamp) = &stamp
        && fs::read_to_string(dir.join(STAMP)).is_ok_and(|s| s == *stamp)
    {
        return Ok(());
    }
    let hashes: std::collections::BTreeMap<String, String> = serde_json::from_slice(manifest)?;
    for file in files {
        let expected = hashes.get(*file).context("incomplete model manifest")?;
        ensure!(
            *expected
                == blake3::hash(&fs::read(dir.join(file))?)
                    .to_hex()
                    .to_string(),
            "model file changed: {file}; fetch a clean model directory"
        );
    }
    // A read-only model folder is verified on every load instead.
    if let Some(stamp) = stamp {
        let _ = fs::write(dir.join(STAMP), stamp);
    }
    Ok(())
}

impl Model {
    /// Loads the model from `dir` after checking every file against the manifest.
    /// `threads` is ONNX Runtime's intra-op thread count.
    pub fn load(dir: &Path, threads: usize) -> Result<Self> {
        ensure!(threads > 0 && threads <= 32, "threads must be 1..32");
        tokenizers::utils::parallelism::set_parallelism(false);
        let manifest = fs::read(dir.join("manifest.json"))
            .context("model unavailable; run `rove model fetch` first")?;
        verify(dir, FILES, &manifest, SystemTime::now())?;
        let files = TokenizerFiles {
            tokenizer_file: fs::read(dir.join("tokenizer.json"))?,
            config_file: fs::read(dir.join("config.json"))?,
            special_tokens_map_file: fs::read(dir.join("special_tokens_map.json"))?,
            tokenizer_config_file: fs::read(dir.join("tokenizer_config.json"))?,
        };
        let model = UserDefinedEmbeddingModel::new(fs::read(dir.join("onnx/model.onnx"))?, files)
            .with_pooling(Pooling::Cls);
        let inner = TextEmbedding::try_new_from_user_defined(
            model,
            InitOptionsUserDefined::new()
                .with_max_length(512)
                .with_intra_threads(threads)
                .with_auto_device(AutoDevicePolicy::PreferCPU),
        )?;
        Ok(Self {
            chunker: Chunker::new(&inner.tokenizer)?,
            inner,
            identity: manifest_identity(&manifest),
        })
    }

    /// Embeds passages in batches of 32, checking each vector is unit length.
    pub fn documents(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let vectors = self.inner.embed(texts, Some(32))?;
        ensure!(vectors.len() == texts.len(), "embedding count mismatch");
        for v in &vectors {
            ensure!(
                v.len() == DIM && v.iter().all(|x| x.is_finite()),
                "invalid model output"
            );
            let norm: f32 = v.iter().map(|x| x * x).sum();
            ensure!(
                (norm - 1.).abs() < 0.001,
                "model output is not L2-normalized"
            );
        }
        Ok(vectors)
    }

    /// Embeds a search query, with bge's query instruction.
    pub fn query(&mut self, query: &str) -> Result<Vec<f32>> {
        let text = format!("{QUERY_PREFIX}{query}");
        let tokens = self
            .inner
            .tokenizer
            .encode(text.as_str(), true)
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        ensure!(tokens.len() < 512, "query exceeds model token limit");
        Ok(self.documents(&[text])?.remove(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_folder() -> (tempfile::TempDir, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("weights"), "original").unwrap();
        let hash = blake3::hash(b"original").to_hex().to_string();
        let manifest = serde_json::to_vec(&serde_json::json!({ "weights": hash })).unwrap();
        (dir, manifest)
    }

    #[test]
    fn a_model_file_rewritten_right_after_its_check_is_still_caught() {
        let (dir, manifest) = model_folder();
        verify(dir.path(), &["weights"], &manifest, SystemTime::now()).unwrap();
        assert!(
            !dir.path().join(STAMP).exists(),
            "too recent to trust its times"
        );
        fs::write(dir.path().join("weights"), "tampered").unwrap();
        let error = verify(dir.path(), &["weights"], &manifest, SystemTime::now()).unwrap_err();
        assert!(error.to_string().contains("model file changed"), "{error}");
    }

    #[test]
    fn a_settled_model_is_hashed_once_and_a_replaced_file_is_caught() {
        let (dir, manifest) = model_folder();
        let later = SystemTime::now() + SETTLED * 2;
        verify(dir.path(), &["weights"], &manifest, later).unwrap();
        assert!(dir.path().join(STAMP).exists());
        verify(dir.path(), &["weights"], &manifest, later).unwrap();

        let replacement = dir.path().join("replacement");
        fs::write(&replacement, "tampered").unwrap();
        fs::rename(replacement, dir.path().join("weights")).unwrap();
        let error = verify(dir.path(), &["weights"], &manifest, later).unwrap_err();
        assert!(error.to_string().contains("model file changed"), "{error}");
    }
}
