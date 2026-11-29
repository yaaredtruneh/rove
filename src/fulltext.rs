//! BM25 full-text index (Tantivy), derived from the bodies in SQLite.
//!
//! Like `snapshot.bin`, the index records the key of the generation it reflects (as
//! its commit payload). `rove index` applies each change set incrementally; a reader
//! that finds a different key rebuilds from SQLite, unless another process holds the
//! writer, in which case it keeps serving the current contents and checks again later.
use crate::{search::is_stopword, snapshot::Snapshot};
use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use std::{
    cmp::Reverse,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tantivy::{
    DocAddress, DocId, Index, IndexReader, IndexWriter, ReloadPolicy, Score, SegmentReader,
    TantivyDocument, Term,
    collector::{FilterCollector, TopDocs},
    directory::MmapDirectory,
    query::{BooleanQuery, Occur, PhraseQuery, Query, TermQuery},
    schema::{FAST, Field, INDEXED, IndexRecordOption, Schema, TextFieldIndexing, TextOptions},
    tokenizer::{
        AsciiFoldingFilter, Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer,
        TextAnalyzer,
    },
};

const FORMAT: &str = "text-v2";
const TOKENIZER: &str = "rove";
const WRITER_MEMORY: usize = 64 * 1024 * 1024;

/// A BM25 score with the file id that breaks ties, and where the document is.
type Ranked = ((Score, Reverse<Option<u64>>), DocAddress);

pub struct FullText {
    index: Index,
    reader: IndexReader,
    id: Field,
    body: Field,
}
fn schema() -> (Schema, Field, Field) {
    let mut b = Schema::builder();
    let id = b.add_u64_field("id", INDEXED | FAST);
    let body = b.add_text_field(
        "body",
        TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(TOKENIZER)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        ),
    );
    (b.build(), id, body)
}
/// Case- and accent-insensitive English stems ("Stopped" and "stops" → "stop").
fn analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(64))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .filter(Stemmer::new(Language::English))
        .build()
}
thread_local! {
    static ANALYZER: std::cell::RefCell<TextAnalyzer> = std::cell::RefCell::new(analyzer());
}
/// Index terms of `text` with byte offsets, exactly as the full-text index sees them.
pub fn analyze(text: &str) -> Vec<(usize, usize, String)> {
    ANALYZER.with_borrow_mut(|a| {
        let mut out = Vec::new();
        let mut stream = a.token_stream(text);
        while let Some(t) = stream.next() {
            out.push((t.offset_from, t.offset_to, t.text.clone()));
        }
        out
    })
}
/// Query terms: stopwords are dropped (unless quoted) before stemming.
pub fn query_terms(query: &str, phrase: bool) -> Vec<String> {
    crate::names::words(query)
        .filter(|&(a, b)| phrase || !is_stopword(&query[a..b]))
        .flat_map(|(a, b)| analyze(&query[a..b]))
        .map(|t| t.2)
        .collect()
}
pub fn payload(key: &str) -> String {
    format!("{FORMAT}|{key}")
}
impl FullText {
    pub fn open_or_create(dir: &Path) -> Result<Self> {
        let path = dir.join("text");
        std::fs::create_dir_all(&path)?;
        let (schema, id, body) = schema();
        let index = match Index::open_or_create(MmapDirectory::open(&path)?, schema.clone()) {
            Ok(index) => index,
            // A schema from an older format: the index is derived, so start over.
            Err(_) => {
                std::fs::remove_dir_all(&path)?;
                std::fs::create_dir_all(&path)?;
                Index::create_in_dir(&path, schema)?
            }
        };
        index.tokenizers().register(TOKENIZER, analyzer());
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Self {
            index,
            reader,
            id,
            body,
        })
    }
    pub fn payload(&self) -> Result<Option<String>> {
        Ok(self.index.load_metas()?.payload)
    }
    fn writer(&self, wait: Duration) -> Result<Option<IndexWriter>> {
        let start = Instant::now();
        loop {
            match self.index.writer(WRITER_MEMORY) {
                Ok(w) => return Ok(Some(w)),
                Err(tantivy::TantivyError::LockFailure(..)) if start.elapsed() < wait => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(tantivy::TantivyError::LockFailure(..)) => return Ok(None),
                Err(e) => return Err(e.into()),
            }
        }
    }
    fn commit(&self, mut writer: IndexWriter, key: &str) -> Result<()> {
        let mut prepared = writer.prepare_commit()?;
        prepared.set_payload(&payload(key));
        prepared.commit()?;
        writer.wait_merging_threads()?;
        self.reader.reload()?;
        Ok(())
    }
    fn rebuild(&self, writer: IndexWriter, conn: &Connection, key: &str) -> Result<()> {
        writer.delete_all_documents()?;
        let mut stmt = conn.prepare("SELECT id,body FROM files WHERE body<>''")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            writer.add_document(self.document(row.get(0)?, &row.get::<_, String>(1)?))?;
        }
        self.commit(writer, key)
    }
    /// Replace the whole index with `docs` (file id, body) and record `key`.
    pub fn replace(&self, docs: &[(i64, &str)], key: &str) -> Result<()> {
        let writer = self
            .writer(Duration::from_secs(300))?
            .context("full-text index is locked by another process")?;
        writer.delete_all_documents()?;
        for &(id, body) in docs {
            writer.add_document(self.document(id, body))?;
        }
        self.commit(writer, key)
    }
    fn document(&self, id: i64, body: &str) -> TantivyDocument {
        let mut doc = TantivyDocument::new();
        doc.add_u64(self.id, id as u64);
        doc.add_text(self.body, body);
        doc
    }
    /// Make the index reflect `key`, rebuilding from SQLite if it does not. Returns
    /// false if another process is writing and the current contents were kept.
    pub fn sync(&self, conn: &Connection, key: &str) -> Result<bool> {
        self.reader.reload()?;
        if self.payload()?.as_deref() == Some(&payload(key)) {
            return Ok(true);
        }
        match self.writer(Duration::ZERO)? {
            Some(w) => self.rebuild(w, conn, key).map(|()| true),
            None => Ok(false),
        }
    }
    /// Apply one publish: `before` is the key the index should currently have.
    pub fn apply(
        &self,
        conn: &Connection,
        before: &str,
        after: &str,
        updated: &[(i64, String)],
        removed: &[i64],
    ) -> Result<()> {
        let writer = self
            .writer(Duration::from_secs(300))?
            .context("full-text index is locked by another process")?;
        if self.payload()?.as_deref() != Some(&payload(before)) {
            return self.rebuild(writer, conn, after);
        }
        for &id in updated.iter().map(|(id, _)| id).chain(removed) {
            writer.delete_term(Term::from_field_u64(self.id, id as u64));
        }
        for (id, body) in updated {
            if !body.is_empty() {
                writer.add_document(self.document(*id, body))?;
            }
        }
        self.commit(writer, after)
    }
    fn query(&self, query: &str) -> Option<Box<dyn Query>> {
        let phrase = query.len() > 2 && query.starts_with('"') && query.ends_with('"');
        let text = if phrase {
            &query[1..query.len() - 1]
        } else {
            query
        };
        let mut words = query_terms(text, phrase);
        let term = |w: &String| Term::from_field_text(self.body, w);
        if phrase && words.len() > 1 {
            return Some(Box::new(PhraseQuery::new(words.iter().map(term).collect())));
        }
        words.sort();
        words.dedup();
        if words.is_empty() {
            return None;
        }
        Some(Box::new(BooleanQuery::new(
            words
                .iter()
                .map(|w| {
                    let q: Box<dyn Query> =
                        Box::new(TermQuery::new(term(w), IndexRecordOption::WithFreqs));
                    (Occur::Should, q)
                })
                .collect(),
        )))
    }
    /// Top `k` files by BM25 among `allowed`, as (file index, score); equal scores in
    /// file id order.
    pub fn search(
        &self,
        s: &Snapshot,
        query: &str,
        allowed: &[bool],
        k: usize,
    ) -> Result<Vec<(usize, f32)>> {
        let Some(q) = self.query(query) else {
            return Ok(Vec::new());
        };
        let searcher = self.reader.searcher();
        // Equal scores rank by file id: left to Tantivy they would rank by where the
        // indexing threads happened to put each document.
        let top = TopDocs::with_limit(k).tweak_score(|segment: &SegmentReader| {
            let ids = segment.fast_fields().u64("id").ok();
            move |doc: DocId, score: Score| {
                (score, Reverse(ids.as_ref().and_then(|c| c.first(doc))))
            }
        });
        let hits: Vec<Ranked> = if allowed.iter().all(|&a| a) {
            searcher.search(&q, &top)?
        } else {
            let max = s.files.iter().map(|f| f.id).max().unwrap_or(0).max(0) as usize;
            let mut by_id = vec![false; max + 1];
            for (f, &yes) in s.files.iter().zip(allowed) {
                by_id[f.id as usize] = yes;
            }
            let by_id = Arc::new(by_id);
            let filter = move |id: u64| by_id.get(id as usize).copied().unwrap_or(false);
            searcher.search(&q, &FilterCollector::new("id".into(), filter, top))?
        };
        let mut result = Vec::with_capacity(hits.len());
        for ((score, Reverse(id)), _) in hits {
            let Some(id) = id else {
                bail!("full-text document without id");
            };
            if let Some(&i) = s.ids.get(&(id as i64))
                && allowed[i]
            {
                result.push((i, score));
            }
        }
        Ok(result)
    }
}
