use anyhow::{Context, Result, ensure};
use fastembed::{
    AutoDevicePolicy, InitOptionsUserDefined, Pooling, TextEmbedding, TokenizerFiles,
    UserDefinedEmbeddingModel,
};
use std::{fs, path::Path, process::Command};

pub const REVISION: &str = "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a";
pub const DIM: usize = 384;
pub const CONFIG: &str =
    "bge-small-en-v1.5:5c38ec7c405ec4b44b94cc5a9bb96e735b38267a:cls:l2:384:chunk-v1-300-40";
pub const QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";
const FILES: &[&str] = &[
    "onnx/model.onnx",
    "tokenizer.json",
    "config.json",
    "special_tokens_map.json",
    "tokenizer_config.json",
];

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

pub struct Model {
    pub inner: TextEmbedding,
    pub identity: String,
}

/// Defers the ~0.5–3 s model load until something actually needs embedding,
/// so an index run with no changed files never pays it.
pub struct Lazy {
    dir: std::path::PathBuf,
    threads: usize,
    pub identity: String,
    model: Option<Model>,
}
impl Lazy {
    pub fn new(dir: &Path, threads: usize) -> Result<Self> {
        let manifest = fs::read(dir.join("manifest.json"))
            .context("model unavailable; run `rove model fetch` first")?;
        Ok(Self {
            dir: dir.to_owned(),
            threads,
            identity: identity(&manifest),
            model: None,
        })
    }
    pub fn get(&mut self) -> Result<&mut Model> {
        if self.model.is_none() {
            let model = Model::load(&self.dir, self.threads)?;
            ensure!(
                model.identity == self.identity,
                "model changed while loading"
            );
            self.model = Some(model);
        }
        Ok(self.model.as_mut().unwrap())
    }
}
fn identity(manifest: &[u8]) -> String {
    format!("{CONFIG}:{}", blake3::hash(manifest).to_hex())
}

impl Model {
    pub fn load(dir: &Path, threads: usize) -> Result<Self> {
        ensure!(threads > 0 && threads <= 32, "threads must be 1..32");
        tokenizers::utils::parallelism::set_parallelism(false);
        let manifest = fs::read(dir.join("manifest.json"))
            .context("model unavailable; run `rove model fetch` first")?;
        let hashes: std::collections::BTreeMap<String, String> = serde_json::from_slice(&manifest)?;
        for file in FILES {
            let expected = hashes.get(*file).context("incomplete model manifest")?;
            ensure!(
                *expected
                    == blake3::hash(&fs::read(dir.join(file))?)
                        .to_hex()
                        .to_string(),
                "model file changed: {file}; fetch a clean model directory"
            );
        }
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
            inner,
            identity: identity(&manifest),
        })
    }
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
