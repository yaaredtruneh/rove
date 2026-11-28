//! Which part of a matching file to show.
//!
//! The excerpt is the passage with the most distinct query terms, ties broken by
//! semantic score and then position. It starts at the beginning of a sentence, so the
//! preview never opens mid-word or mid-thought.

use crate::fulltext;

/// How far an excerpt start may move to reach a sentence start.
const SENTENCE_REACH: usize = 200;
/// Excerpt length when a file has no passages to choose from.
const FALLBACK_LEN: usize = 600;

/// Distinct analyzed content terms of a query; all terms if every word is a stopword.
pub fn query_terms(query: &str) -> Vec<String> {
    let mut terms = fulltext::query_terms(query, false);
    if terms.is_empty() {
        terms = fulltext::query_terms(query, true);
    }
    terms.sort();
    terms.dedup();
    terms
}

/// The byte range to show from `body`, given its passages (byte ranges), the sorted
/// query `terms`, and each passage's semantic score (empty if not computed). Without
/// passages, a window starting at the first term. None if nothing matches.
pub fn range(
    body: &str,
    passages: &[(usize, usize)],
    terms: &[String],
    semantic: &[f32],
) -> Option<(usize, usize)> {
    let mut best: Option<((usize, f32), (usize, usize))> = None;
    for (j, &(a, b)) in passages.iter().enumerate() {
        let Some(slice) = body.get(a..b) else {
            continue;
        };
        let key = (
            distinct_terms(slice, terms),
            semantic.get(j).copied().unwrap_or(0.),
        );
        if best.is_none_or(|(k, _)| key.0 > k.0 || (key.0 == k.0 && key.1 > k.1)) {
            best = Some((key, (a, b)));
        }
    }
    let (a, b) = match best {
        Some((_, range)) => range,
        None => {
            let (a, _, _) = fulltext::analyze(body)
                .into_iter()
                .find(|t| terms.binary_search(&t.2).is_ok())?;
            (a, floor_char(body, (a + FALLBACK_LEN).min(body.len())))
        }
    };
    Some((sentence_start(body, a, b), b))
}

fn distinct_terms(text: &str, terms: &[String]) -> usize {
    let mut found = vec![false; terms.len()];
    for (_, _, t) in fulltext::analyze(text) {
        if let Ok(i) = terms.binary_search(&t) {
            found[i] = true;
        }
    }
    found.iter().filter(|&&x| x).count()
}

/// The nearest char boundary at or before `i`.
fn floor_char(s: &str, mut i: usize) -> usize {
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Moves an excerpt start to the beginning of its sentence: backwards if one starts
/// within reach, otherwise forwards, otherwise unchanged.
fn sentence_start(body: &str, start: usize, end: usize) -> usize {
    if start == 0 {
        return 0;
    }
    let lo = floor_char(body, start.saturating_sub(SENTENCE_REACH));
    let back = body[lo..start]
        .char_indices()
        .map(|(i, _)| lo + i)
        .chain(std::iter::once(start))
        .rev()
        .find(|&i| after_sentence_end(body, i));
    let hi = floor_char(body, (start + SENTENCE_REACH).min(end));
    let found = back.or_else(|| {
        body[start..hi]
            .char_indices()
            .map(|(i, _)| start + i)
            .find(|&i| after_sentence_end(body, i))
    });
    let Some(mut i) = found else { return start };
    while body[i..].starts_with([' ', '\t', '\n']) && i < end {
        i += 1;
    }
    i
}

/// Whether a sentence starts at byte `i`. "B.S.E. in" and "Dr. Liu" are not sentence
/// ends, so a period counts only after a lowercase word (or number) of 3+ characters.
fn after_sentence_end(text: &str, i: usize) -> bool {
    let before = &text[..i];
    if before.ends_with('\n') || before.ends_with("? ") || before.ends_with("! ") {
        return true;
    }
    let Some(word) = before.strip_suffix(". ") else {
        return false;
    };
    let last: Vec<char> = word
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric())
        .collect();
    last.len() >= 3 && last.iter().all(|c| c.is_lowercase() || c.is_numeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpts_prefer_query_terms_then_meaning_and_start_at_sentences() {
        let body = "Intro text here. Daniel studied at Princeton. Computer science was his major. \
                    Later he joined Stripe. He liked computer games.";
        let passages = [(0, 46), (26, 78), (78, body.len())];
        let terms = query_terms("computer science princeton");
        let (a, b) = range(body, &passages, &terms, &[]).unwrap();
        assert_eq!(
            &body[a..b],
            "Daniel studied at Princeton. Computer science was his major. "
        );
        let meaning = [0.1, 0.2, 0.9];
        let (a, _) = range(body, &passages, &query_terms("where did he work"), &meaning).unwrap();
        assert!(body[a..].starts_with("Later he joined Stripe"));
        assert_eq!(query_terms("what is it"), ["is", "it", "what"]);
        assert_eq!(query_terms("Résumé of my CV"), ["cv", "resum"]);
        assert_eq!(query_terms("robots stopped"), ["robot", "stop"]);
    }

    #[test]
    fn excerpt_without_passages_uses_first_term_and_respects_utf8() {
        let body = format!("{}é Princeton résumé", "intro ".repeat(300));
        let (a, b) = range(&body, &[], &query_terms("resume"), &[]).unwrap();
        assert!(body[a..b].contains("résumé"));
        assert!(range(&body, &[], &query_terms("absent"), &[]).is_none());
    }

    #[test]
    fn abbreviations_are_not_sentence_ends() {
        let body = "He has a B.S.E. in physics. Dr. Liu agreed.";
        assert!(!after_sentence_end(body, body.find("in physics").unwrap()));
        assert!(!after_sentence_end(body, body.find("Liu").unwrap()));
        assert!(after_sentence_end(body, body.find("Dr.").unwrap()));
    }
}
