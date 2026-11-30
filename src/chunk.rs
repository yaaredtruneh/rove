//! Splitting text into passages for the embedding model.
//!
//! A passage is at most [`WINDOW`] tokens. It ends at the last paragraph or sentence end
//! in the second half of the window, or just before a Markdown heading. Consecutive
//! passages overlap by [`OVERLAP`] tokens so a sentence cut at a boundary is whole in one
//! of them, except across headings, where sections start fresh. Each passage is embedded
//! with a short context line (document title and nearest heading) so a passage that
//! never names its subject still matches queries about it.
//!
//! Changing these numbers changes every vector: bump the chunker part of
//! [`crate::model`]'s identity.

use anyhow::{Result, anyhow, ensure};
use tokenizers::Tokenizer;

use crate::extract::Extracted;

/// Tokens per passage.
pub const WINDOW: usize = 300;
/// Tokens repeated between consecutive passages.
pub const OVERLAP: usize = 40;
/// Context tokens (title and heading) prepended to each passage before embedding.
const CONTEXT: usize = 64;
/// The model's input limit, including its two special tokens.
const MODEL_WINDOW: usize = 512;

/// One passage of a document.
#[derive(Debug)]
pub struct Chunk {
    /// Byte range in the document text.
    pub start: usize,
    pub end: usize,
    /// PDF pages (1-based) the passage starts and ends on.
    pub page: Option<u32>,
    pub page_end: Option<u32>,
    /// What the model embeds: context line plus the passage.
    pub embedding_text: String,
}

/// The model's tokenizer without its 512-token truncation, so a whole document can be
/// measured. Copying a tokenizer copies its vocabulary, so make one and keep it.
#[derive(Clone)]
pub struct Chunker(Tokenizer);

impl Chunker {
    /// An untruncated copy of `tokenizer`.
    pub fn new(tokenizer: &Tokenizer) -> Result<Self> {
        let mut tokenizer = tokenizer.clone();
        tokenizer
            .with_truncation(None)
            .map_err(|e| anyhow!(e.to_string()))?;
        Ok(Self(tokenizer))
    }

    /// Splits `extracted` into passages. `title` names the document in each context line.
    pub fn chunk(&self, extracted: &Extracted, title: &str) -> Result<Vec<Chunk>> {
        chunk(&self.0, extracted, title)
    }
}

/// Byte ranges of each token.
fn tokens(tokenizer: &Tokenizer, text: &str) -> Result<Vec<(usize, usize)>> {
    Ok(tokenizer
        .encode(text, false)
        .map_err(|e| anyhow!(e.to_string()))?
        .get_offsets()
        .to_vec())
}

fn chunk(tokenizer: &Tokenizer, extracted: &Extracted, title: &str) -> Result<Vec<Chunk>> {
    let text = &extracted.text;
    let offsets = tokens(tokenizer, text)?;
    let title: String = title.chars().take(100).collect();
    let mut result = Vec::new();
    let mut first = 0;
    while first < offsets.len() {
        let (last, at_heading) = window_end(text, &offsets, first);
        let (start, end) = (offsets[first].0, offsets[last - 1].1);
        result.push(Chunk {
            start,
            end,
            page: page_of(&extracted.pages, start, true),
            page_end: page_of(&extracted.pages, end, false),
            embedding_text: embedding_text(tokenizer, text, &title, start, end)?,
        });
        if last == offsets.len() {
            break;
        }
        first = if at_heading {
            last
        } else {
            last.saturating_sub(OVERLAP).max(first + 1)
        };
    }
    Ok(result)
}

/// The token index just past the passage starting at token `first`, and whether the
/// passage stops because a heading starts there.
fn window_end(text: &str, offsets: &[(usize, usize)], first: usize) -> (usize, bool) {
    let start = offsets[first].0;
    let mut hard = (first + WINDOW).min(offsets.len());
    let heading = text[start..]
        .match_indices("\n#")
        .map(|(i, _)| start + i + 1)
        .find(|&p| p > start)
        .map(|p| offsets.partition_point(|&(a, _)| a < p))
        .filter(|&i| i > first && i < hard);
    if let Some(i) = heading {
        hard = i;
    }
    if hard == offsets.len() {
        return (hard, false);
    }
    // A sentence or paragraph end in the second half beats a hard cut, even before a heading.
    let natural = (first + WINDOW / 2..hard).rev().find(|&i| {
        let (token_start, token_end) = offsets[i];
        let tail = &text[token_end..];
        tail.starts_with("\n\n")
            || tail.starts_with("\n#")
            || text[token_start..token_end].ends_with(['.', '!', '?'])
    });
    let last = natural.map_or(hard, |i| i + 1);
    (last, heading == Some(last))
}

/// Page number containing byte `at`, given page start offsets; None without pages. A
/// range ending exactly at a page start (`starting` false) ends on the previous page.
pub fn page_of(pages: &[usize], at: usize, starting: bool) -> Option<u32> {
    let page = if starting {
        pages.partition_point(|&p| p <= at)
    } else {
        pages.partition_point(|&p| p < at)
    };
    (!pages.is_empty()).then(|| u32::try_from(page).unwrap_or(u32::MAX))
}

/// "Document: title\n# heading\n" (capped at [`CONTEXT`] tokens) followed by the passage.
fn embedding_text(
    tokenizer: &Tokenizer,
    text: &str,
    title: &str,
    start: usize,
    end: usize,
) -> Result<String> {
    let heading = text[start..end]
        .lines()
        .next()
        .filter(|line| line.starts_with('#'))
        .or_else(|| {
            text[..start]
                .lines()
                .rev()
                .find(|line| line.starts_with('#'))
        })
        .unwrap_or("");
    let heading: String = heading.chars().take(160).collect();
    let context = format!("Document: {title}\n{heading}\n");
    let cut = tokens(tokenizer, &context)?
        .get(CONTEXT - 1)
        .map_or(context.len(), |t| t.1);
    let embedding_text = format!("{}{}", &context[..cut], &text[start..end]);
    ensure!(
        tokens(tokenizer, &embedding_text)?.len() + 2 <= MODEL_WINDOW,
        "chunk context exceeds model window"
    );
    Ok(embedding_text)
}
