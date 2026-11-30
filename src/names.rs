//! Filename matching: what people type for a file they can name but not spell.
//!
//! Basenames become folded tokens ("Zoom_Installer-5.17.pkg" → zoom, installer, 5, 17,
//! pkg), plus the whole stem ("zoominstaller517") and initials ("zi"). Folders below the
//! indexed root count at lower weight. Every query word must match: exactly, as a prefix,
//! within one edit (typo), or as initials.
use crate::{search::is_stopword, snapshot::File};
use anyhow::{Result, ensure};
use std::{
    collections::HashMap,
    ops::{Deref, Range},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use unicode_normalization::UnicodeNormalization;

/// How a vocabulary entry relates to a file: a word of its name, its whole stem with
/// separators removed, its initials, or a word of a folder between the root and it.
const TOKEN: u8 = 0;
const WHOLE: u8 = 1;
const ACRONYM: u8 = 2;
const FOLDER: u8 = 3;
const MAX_QUERY_WORDS: usize = 8;
/// Longer runs (hashes, IDs) stay whole instead of splitting at every digit.
const MAX_SPLIT: usize = 16;

/// Lowercase without diacritics, so "résumé" matches "resume".
pub fn fold(s: &str) -> String {
    s.nfd()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .flat_map(char::to_lowercase)
        .collect()
}
/// Byte ranges of alphanumeric runs.
pub fn words(s: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut start = None;
    s.char_indices()
        .chain(std::iter::once((s.len(), ' ')))
        .filter_map(move |(i, c)| {
            if c.is_alphanumeric() {
                start.get_or_insert(i);
                None
            } else {
                start.take().map(|a| (a, i))
            }
        })
}
/// Split one word at case and letter/digit changes: `CV2024` → cv, 2024;
/// `ZoomInstaller` → zoom, installer.
fn pieces(word: &str) -> Vec<String> {
    if word.chars().count() > MAX_SPLIT {
        return vec![fold(word)];
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut prev: Option<char> = None;
    for c in word.chars() {
        if let Some(p) = prev {
            let boundary = (p.is_lowercase() && c.is_uppercase())
                || (p.is_alphabetic() && c.is_numeric())
                || (p.is_numeric() && c.is_alphabetic());
            if boundary && !current.is_empty() {
                out.push(fold(&current));
                current.clear();
            }
        }
        current.push(c);
        prev = Some(c);
    }
    if !current.is_empty() {
        out.push(fold(&current));
    }
    out
}
fn tokens(s: &str) -> Vec<String> {
    words(s).flat_map(|(a, b)| pieces(&s[a..b])).collect()
}
/// Optimal string alignment distance is at most one (one insertion, deletion,
/// substitution, or adjacent transposition).
fn within_one_edit<T: PartialEq>(a: &[T], b: &[T]) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if long.len() - short.len() > 1 {
        return false;
    }
    let prefix = short.iter().zip(long).take_while(|(x, y)| x == y).count();
    if prefix == short.len() {
        return true;
    }
    if short.len() == long.len() {
        let rest = prefix + 1;
        short[rest..] == long[rest..]
            || (rest < short.len()
                && short[prefix] == long[rest]
                && short[rest] == long[prefix]
                && short[rest + 1..] == long[rest + 1..])
    } else {
        short[prefix..] == long[prefix + 1..]
    }
}
/// Length of the deepest root (sorted) containing `dir`, matching whole components.
fn containing_root(roots: &[&[u8]], dir: &[u8]) -> Option<usize> {
    let end = roots.partition_point(|r| *r <= dir);
    roots[..end].iter().rev().find_map(|r| {
        let r = r.strip_suffix(b"/").unwrap_or(r);
        (dir.starts_with(r) && matches!(dir.get(r.len()), None | Some(b'/'))).then_some(r.len())
    })
}
/// The bytes of a [`NameIndex`]: built in memory, or mapped from `snapshot.bin`.
pub enum Bytes {
    Owned(Vec<u8>),
    Mapped(Arc<memmap2::Mmap>, Range<usize>),
}

impl Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(v) => v,
            Self::Mapped(map, range) => &map[range.clone()],
        }
    }
}

/// Every file's name terms, sorted, with posting lists and a by-length index for typo
/// lookups. It is one flat little-endian buffer, so a start maps it from `snapshot.bin`
/// instead of rebuilding it: five counts (terms, postings, term lengths, files,
/// vocabulary bytes), then term offsets, posting offsets, postings (file × 4 + kind),
/// offsets into the by-length list, vocabulary ids by term length in characters, each
/// file's stem word count, and the vocabulary's bytes.
pub struct NameIndex {
    bytes: Bytes,
    at: Sections,
}

/// Where each part of a [`NameIndex`] starts, in bytes.
#[derive(Clone, Copy)]
struct Sections {
    terms: usize,
    postings_count: usize,
    lengths: usize,
    files: usize,
    term_offsets: usize,
    posting_offsets: usize,
    postings: usize,
    length_offsets: usize,
    by_length: usize,
    stem_len: usize,
    vocab: usize,
    end: usize,
}

const HEADER: usize = 20;

impl Sections {
    fn new(terms: usize, postings: usize, lengths: usize, files: usize, vocab: usize) -> Self {
        let term_offsets = HEADER;
        let posting_offsets = term_offsets + 4 * (terms + 1);
        let posting_start = posting_offsets + 4 * (terms + 1);
        let length_offsets = posting_start + 4 * postings;
        let by_length = length_offsets + 4 * (lengths + 1);
        let stem_len = by_length + 4 * terms;
        let vocab_start = stem_len + files;
        Self {
            terms,
            postings_count: postings,
            lengths,
            files,
            term_offsets,
            posting_offsets,
            postings: posting_start,
            length_offsets,
            by_length,
            stem_len,
            vocab: vocab_start,
            end: vocab_start + vocab,
        }
    }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

/// The terms for one file's name and folders, with their kinds, and the stem's word count.
fn file_terms(path: &Path, roots: &[&[u8]]) -> (Vec<(String, u8)>, usize) {
    let mut terms = Vec::new();
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (name.as_ref(), None),
    };
    let stem_tokens = tokens(stem);
    let stem_words = stem_tokens.len();
    // "ZoomInstaller" is also findable as one word.
    for (a, b) in words(stem) {
        let raw = &stem[a..b];
        if pieces(raw).len() > 1 {
            terms.push((fold(raw), TOKEN));
        }
    }
    if stem_tokens.len() > 1 {
        terms.push((stem_tokens.concat(), WHOLE));
        let initials: Vec<char> = stem_tokens
            .iter()
            .filter_map(|t| t.chars().next())
            .filter(|c| c.is_alphabetic())
            .collect();
        for len in 2..=initials.len().min(4) {
            for w in initials.windows(len) {
                terms.push((w.iter().collect(), ACRONYM));
            }
        }
    }
    terms.extend(stem_tokens.into_iter().map(|t| (t, TOKEN)));
    terms.extend(ext.into_iter().flat_map(tokens).map(|t| (t, TOKEN)));
    let parent = path.parent().map_or(&[][..], |p| p.as_os_str().as_bytes());
    if let Some(root) = containing_root(roots, parent) {
        let folders = tokens(&String::from_utf8_lossy(&parent[root..]));
        terms.extend(folders.into_iter().map(|t| (t, FOLDER)));
    }
    (terms, stem_words)
}

impl NameIndex {
    /// Indexes `files`' names; folders count only below the root that contains them.
    pub fn build(files: &[File], roots: &[PathBuf]) -> Self {
        Self::from_paths(files.iter().map(|f| f.path.as_path()), roots)
    }

    /// Indexes the names of `paths`; result numbers are positions in `paths`.
    pub fn from_paths<'a>(paths: impl Iterator<Item = &'a Path>, roots: &[PathBuf]) -> Self {
        let mut roots: Vec<&[u8]> = roots.iter().map(|r| r.as_os_str().as_bytes()).collect();
        roots.sort_unstable();
        let mut map: HashMap<String, Vec<(u32, u8)>> = HashMap::new();
        let mut stem_len = Vec::new();
        for (i, path) in paths.enumerate() {
            let (terms, stem_words) = file_terms(path, &roots);
            stem_len.push(stem_words.min(255) as u8);
            for (t, kind) in terms {
                map.entry(t).or_default().push((i as u32, kind));
            }
        }
        assert!(
            stem_len.len() < 1 << 30,
            "too many files for the name index"
        );
        Self::from_terms(map, stem_len)
    }

    /// Lays out the terms of every file, and each file's stem length, in the flat form.
    fn from_terms(map: HashMap<String, Vec<(u32, u8)>>, stem_len: Vec<u8>) -> Self {
        let word = |n: usize| u32::try_from(n).expect("name index over 4 GiB");
        let mut entries: Vec<_> = map.into_iter().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut by_len: Vec<Vec<u32>> = Vec::new();
        let mut term_offsets = vec![0u32];
        let mut posting_offsets = vec![0u32];
        let mut postings = Vec::new();
        let mut vocab = Vec::new();
        let terms = entries.len();
        for (id, (t, mut p)) in entries.into_iter().enumerate() {
            let n = t.chars().count();
            if by_len.len() <= n {
                by_len.resize(n + 1, Vec::new());
            }
            by_len[n].push(word(id));
            p.sort_unstable();
            p.dedup();
            vocab.extend_from_slice(t.as_bytes());
            term_offsets.push(word(vocab.len()));
            postings.extend(p.iter().map(|&(file, kind)| file << 2 | u32::from(kind)));
            posting_offsets.push(word(postings.len()));
        }
        let mut length_offsets = vec![0u32];
        for ids in &by_len {
            length_offsets.push(length_offsets[length_offsets.len() - 1] + word(ids.len()));
        }
        let mut out = Vec::new();
        let counts = [
            terms,
            postings.len(),
            by_len.len(),
            stem_len.len(),
            vocab.len(),
        ];
        for n in counts {
            out.extend(word(n).to_le_bytes());
        }
        let sections = [term_offsets, posting_offsets, postings, length_offsets];
        for v in sections.iter().flatten().chain(by_len.iter().flatten()) {
            out.extend(v.to_le_bytes());
        }
        out.extend(stem_len);
        out.extend(vocab);
        Self::from_bytes(Bytes::Owned(out)).expect("a built name index is valid")
    }

    /// Reads an index written by [`NameIndex::as_bytes`], checking every offset and
    /// posting so a damaged file fails here rather than in a search.
    pub fn from_bytes(bytes: Bytes) -> Result<Self> {
        ensure!(bytes.len() >= HEADER, "truncated name index");
        let count = |i: usize| u32_at(&bytes, 4 * i) as usize;
        let at = Sections::new(count(0), count(1), count(2), count(3), count(4));
        ensure!(at.end == bytes.len(), "name index has the wrong size");
        let index = Self { bytes, at };
        let ascending = |start: usize, n: usize, last: usize| {
            let at = |i: usize| index.word(start, i) as usize;
            at(0) == 0 && at(n) == last && (0..n).all(|i| at(i) <= at(i + 1))
        };
        ensure!(
            ascending(at.term_offsets, at.terms, at.end - at.vocab)
                && ascending(at.posting_offsets, at.terms, at.postings_count)
                && ascending(at.length_offsets, at.lengths, at.terms)
                && (0..at.postings_count)
                    .all(|i| (index.word(at.postings, i) >> 2) < at.files as u32)
                && (0..at.terms).all(|i| (index.word(at.by_length, i) as usize) < at.terms),
            "damaged name index"
        );
        Ok(index)
    }

    /// The flat form [`NameIndex::from_bytes`] reads.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// How many files the index numbers.
    pub fn files(&self) -> usize {
        self.at.files
    }

    fn word(&self, section: usize, i: usize) -> u32 {
        u32_at(&self.bytes, section + 4 * i)
    }

    fn term(&self, id: usize) -> &[u8] {
        let start = self.word(self.at.term_offsets, id) as usize;
        let end = self.word(self.at.term_offsets, id + 1) as usize;
        &self.bytes[self.at.vocab + start..self.at.vocab + end]
    }

    /// The (file, kind) pairs of a vocabulary entry.
    fn postings(&self, id: u32) -> impl Iterator<Item = (u32, u8)> + '_ {
        let start = self.word(self.at.posting_offsets, id as usize) as usize;
        let end = self.word(self.at.posting_offsets, id as usize + 1) as usize;
        self.bytes[self.at.postings + 4 * start..self.at.postings + 4 * end]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| {
                let v = u32::from_le_bytes(b);
                (v >> 2, (v & 3) as u8)
            })
    }

    /// Vocabulary ids of terms `len` characters long.
    fn of_length(&self, len: usize) -> impl Iterator<Item = u32> + '_ {
        let range = if len < self.at.lengths {
            let start = self.word(self.at.length_offsets, len) as usize;
            start..self.word(self.at.length_offsets, len + 1) as usize
        } else {
            0..0
        };
        range.map(|i| self.word(self.at.by_length, i))
    }

    /// Words in a file's stem; an exact match of all of them ranks first.
    fn stem_len(&self, file: u32) -> u8 {
        self.bytes[self.at.stem_len + file as usize]
    }

    /// Vocabulary entries matching `q`, with weights: exact 1, prefix 0.75–1, typo 0.6.
    fn lookup(&self, q: &str, typo: bool, out: &mut Vec<(u32, f32)>) {
        let qb = q.as_bytes();
        let (mut first, mut last) = (0, self.at.terms);
        while first < last {
            let mid = first.midpoint(last);
            if self.term(mid) < qb {
                first = mid + 1;
            } else {
                last = mid;
            }
        }
        let qn = q.chars().count();
        for id in first..self.at.terms {
            let t = self.term(id);
            if !t.starts_with(qb) {
                break;
            }
            let id = id as u32;
            if t.len() == q.len() {
                out.push((id, 1.));
            } else if qn >= 2 {
                out.push((id, 0.75 + 0.2 * q.len() as f32 / t.len() as f32));
            }
        }
        if typo && qn >= 4 {
            // Every term of a similar length is compared, so ASCII (nearly all of them)
            // is compared as bytes, without collecting characters.
            let qc: Vec<char> = q.chars().collect();
            for len in qn - 1..=qn + 1 {
                for id in self.of_length(len) {
                    let t = self.term(id as usize);
                    if len < 4 || t.starts_with(qb) {
                        continue;
                    }
                    let close = if q.is_ascii() && t.is_ascii() {
                        within_one_edit(qb, t)
                    } else {
                        std::str::from_utf8(t)
                            .is_ok_and(|t| within_one_edit(&qc, &t.chars().collect::<Vec<_>>()))
                    };
                    if close {
                        out.push((id, 0.6));
                    }
                }
            }
        }
    }
    /// Files whose names match every query word, best first.
    pub fn search(&self, query: &str, allowed: &[bool], k: usize) -> Vec<(usize, f32)> {
        let all = tokens(query);
        let mut q: Vec<_> = all.iter().filter(|t| !is_stopword(t)).cloned().collect();
        if q.is_empty() {
            q = all;
        }
        q.truncate(MAX_QUERY_WORDS);
        if q.is_empty() {
            return Vec::new();
        }
        let mut scores = self.all_words_scores(&q);
        if q.len() > 1 {
            self.add_whole_name_matches(&q.concat(), &mut scores);
        }
        let mut result: Vec<(usize, f32)> = scores
            .into_iter()
            .filter(|&(f, _)| allowed[f as usize])
            // Fewer extra words in the name ranks higher among equal matches.
            .map(|(f, s)| (f as usize, s - 0.001 * f32::from(self.stem_len(f))))
            .collect();
        result.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        result.truncate(k);
        result
    }

    /// Scores files that match every word of `q`: the mean of each word's best match,
    /// plus bonuses when no word matched only a folder and when the name is exactly the
    /// query.
    #[allow(
        clippy::float_cmp,
        reason = "match weights are constants; 1.0 means exact"
    )]
    fn all_words_scores(&self, q: &[String]) -> HashMap<u32, f32> {
        let n = q.len();
        // Each candidate's best weight per query word. Only files matching the first
        // word are candidates, so the cost follows the matches, not the index size.
        let mut weights: HashMap<u32, [f32; MAX_QUERY_WORDS]> = HashMap::new();
        let mut matches = Vec::new();
        for (i, word) in q.iter().enumerate() {
            matches.clear();
            self.lookup(word, true, &mut matches);
            for &(id, w) in &matches {
                for (file, kind) in self.postings(id) {
                    let w = match kind {
                        TOKEN | WHOLE => w,
                        ACRONYM if w == 1. => 0.7,
                        // Folders never decide alone: 0.4 is below every basename weight.
                        FOLDER if w > 0.6 => w * 0.4,
                        _ => continue,
                    };
                    let slot = if i == 0 {
                        weights.entry(file).or_default()
                    } else if let Some(slot) = weights.get_mut(&file) {
                        slot
                    } else {
                        continue;
                    };
                    slot[i] = slot[i].max(w);
                }
            }
        }
        let mut scores: HashMap<u32, f32> = HashMap::new();
        for (file, w) in weights {
            let w = &w[..n];
            if w.iter().all(|&x| x > 0.) {
                let mut score = w.iter().sum::<f32>() / n as f32;
                if w.iter().all(|&x| x > 0.4) {
                    score += 0.1;
                }
                if w.iter().all(|&x| x == 1.) && usize::from(self.stem_len(file)) == n {
                    score += 0.3;
                }
                scores.insert(file, score);
            }
        }
        scores
    }

    /// `zoominstaller` typed as one word still finds `Zoom_Installer`.
    #[allow(
        clippy::float_cmp,
        reason = "match weights are constants; 1.0 means exact"
    )]
    fn add_whole_name_matches(&self, joined: &str, scores: &mut HashMap<u32, f32>) {
        let mut matches = Vec::new();
        self.lookup(joined, true, &mut matches);
        for &(id, w) in &matches {
            for (file, kind) in self.postings(id) {
                if kind == WHOLE {
                    let s = w + 0.1 + if w == 1. { 0.3 } else { 0. };
                    let e = scores.entry(file).or_default();
                    *e = e.max(s);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn index(paths: &[&str]) -> NameIndex {
        let files: Vec<File> = paths
            .iter()
            .enumerate()
            .map(|(i, p)| File {
                id: i as i64,
                path: p.into(),
                ext: String::new(),
                size: 0,
                modified: 0,
                hash: String::new(),
                stale: false,
                pages: vec![],
            })
            .collect();
        NameIndex::build(&files, &["/home".into()])
    }
    fn top(ix: &NameIndex, q: &str) -> Option<usize> {
        let allowed = vec![true; ix.at.files];
        ix.search(q, &allowed, 10).first().map(|r| r.0)
    }
    #[test]
    fn tokens_split_case_digits_and_separators() {
        assert_eq!(
            tokens("Zoom_Installer-5.17"),
            ["zoom", "installer", "5", "17"]
        );
        assert_eq!(tokens("CV2024 Résumé"), ["cv", "2024", "resume"]);
        assert_eq!(tokens("1Password"), ["1", "password"]);
        assert_eq!(
            tokens("1ada8931333a616e7392a847"),
            ["1ada8931333a616e7392a847"]
        );
    }
    #[test]
    fn one_edit() {
        let c = |s: &str| s.chars().collect::<Vec<_>>();
        assert!(within_one_edit(&c("sourdoguh"), &c("sourdough")));
        assert!(within_one_edit(&c("lese"), &c("lease")));
        assert!(within_one_edit(&c("leaze"), &c("lease")));
        assert!(!within_one_edit(&c("lsae"), &c("lease")));
        assert!(!within_one_edit(&c("abcd"), &c("dcba")));
    }
    #[test]
    fn people_find_files_by_partial_misspelled_or_spaced_names() {
        let ix = index(&[
            "/home/Downloads/Zoom_Installer_5.17.pkg",
            "/home/Recipes/sourdough-starter.md",
            "/home/Work/Offer Letter - Northwind.pdf",
            "/home/Taxes/2023/W-2 Stripe.pdf",
            "/home/Notes/Visual Studio Code tips.md",
            "/home/zoom notes.txt",
        ]);
        assert_eq!(top(&ix, "zoom installer"), Some(0));
        assert_eq!(top(&ix, "zoominstaller"), Some(0));
        assert_eq!(top(&ix, "sourdoguh"), Some(1));
        assert_eq!(top(&ix, "offer lett"), Some(2));
        assert_eq!(top(&ix, "w2"), Some(3));
        assert_eq!(top(&ix, "taxes w2"), Some(3));
        assert_eq!(top(&ix, "vs code"), Some(4));
        assert_eq!(top(&ix, "zoom"), Some(5));
        assert_eq!(top(&ix, "the zoom installer"), Some(0));
    }
    #[test]
    fn a_damaged_name_index_is_refused() {
        let ix = index(&["/home/Recipes/sourdough-starter.md", "/home/zoom notes.txt"]);
        let bytes = ix.as_bytes().to_vec();
        let copy = NameIndex::from_bytes(Bytes::Owned(bytes.clone())).unwrap();
        assert_eq!(top(&copy, "sourdoguh"), Some(0));
        assert!(NameIndex::from_bytes(Bytes::Owned(bytes[..bytes.len() - 1].to_vec())).is_err());
        let mut far_posting = bytes;
        let at = ix.at.postings;
        far_posting[at..at + 4].copy_from_slice(&(9u32 << 2).to_le_bytes());
        assert!(NameIndex::from_bytes(Bytes::Owned(far_posting)).is_err());
    }
    #[test]
    fn folders_above_the_root_and_partial_matches_do_not_count() {
        let ix = index(&["/home/Projects/report.txt", "/elsewhere/rove/notes.txt"]);
        assert_eq!(top(&ix, "home report"), None);
        assert_eq!(top(&ix, "projects report"), Some(0));
        assert_eq!(top(&ix, "rove"), None);
        assert_eq!(top(&ix, "report budget"), None);
    }
}
