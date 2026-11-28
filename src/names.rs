//! Filename matching: what people type for a file they can name but not spell.
//!
//! Basenames become folded tokens ("Zoom_Installer-5.17.pkg" → zoom, installer, 5, 17,
//! pkg), plus the whole stem ("zoominstaller517") and initials ("zi"). Folders below the
//! indexed root count at lower weight. Every query word must match: exactly, as a prefix,
//! within one edit (typo), or as initials.
use crate::{search::is_stopword, snapshot::File};
use std::{
    collections::HashMap,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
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
/// Every file's name terms, sorted, with posting lists and a by-length index for typo
/// lookups.
#[derive(Default)]
pub struct NameIndex {
    vocab: Vec<String>,
    /// Per vocabulary entry: (file, kind).
    postings: Vec<Vec<(u32, u8)>>,
    /// Vocabulary ids by term length in characters.
    by_len: Vec<Vec<u32>>,
    /// Words in each file's stem; an exact match of all of them ranks first.
    stem_len: Vec<u8>,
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
        let mut entries: Vec<_> = map.into_iter().collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut by_len: Vec<Vec<u32>> = Vec::new();
        let mut vocab = Vec::with_capacity(entries.len());
        let mut postings = Vec::with_capacity(entries.len());
        for (id, (t, mut p)) in entries.into_iter().enumerate() {
            let n = t.chars().count();
            if by_len.len() <= n {
                by_len.resize(n + 1, Vec::new());
            }
            by_len[n].push(id as u32);
            p.sort_unstable();
            p.dedup();
            vocab.push(t);
            postings.push(p);
        }
        Self {
            vocab,
            postings,
            by_len,
            stem_len,
        }
    }
    /// Vocabulary entries matching `q`, with weights: exact 1, prefix 0.75–1, typo 0.6.
    fn lookup(&self, q: &str, typo: bool, out: &mut Vec<(u32, f32)>) {
        let first = self.vocab.partition_point(|t| t.as_str() < q);
        let qn = q.chars().count();
        for (id, t) in self.vocab[first..].iter().enumerate() {
            if !t.starts_with(q) {
                break;
            }
            let id = (first + id) as u32;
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
                for &id in self.by_len.get(len).into_iter().flatten() {
                    let t = &self.vocab[id as usize];
                    if len < 4 || t.starts_with(q) {
                        continue;
                    }
                    let close = if q.is_ascii() && t.is_ascii() {
                        within_one_edit(q.as_bytes(), t.as_bytes())
                    } else {
                        within_one_edit(&qc, &t.chars().collect::<Vec<_>>())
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
            .map(|(f, s)| (f as usize, s - 0.001 * f32::from(self.stem_len[f as usize])))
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
                for &(file, kind) in &self.postings[id as usize] {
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
                if w.iter().all(|&x| x == 1.) && self.stem_len[file as usize] as usize == n {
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
            for &(file, kind) in &self.postings[id as usize] {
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
        let allowed = vec![true; ix.stem_len.len()];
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
    fn folders_above_the_root_and_partial_matches_do_not_count() {
        let ix = index(&["/home/Projects/report.txt", "/elsewhere/rove/notes.txt"]);
        assert_eq!(top(&ix, "home report"), None);
        assert_eq!(top(&ix, "projects report"), Some(0));
        assert_eq!(top(&ix, "rove"), None);
        assert_eq!(top(&ix, "report budget"), None);
    }
}
