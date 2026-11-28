//! Helpers shared by the integration test binaries.
#![allow(dead_code, reason = "each test binary uses a different subset")]

use std::io::{Cursor, Read, Write};

/// A seeded corruption of `bytes`: flipped bits, cuts, repeated runs and inserted junk,
/// different for each seed, so a failure names the seed that reproduces it.
pub(crate) fn mutate(bytes: &[u8], seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut out = bytes.to_vec();
    for _ in 0..=rng.below(3) {
        if out.is_empty() {
            out.push(0);
        }
        let at = rng.below(out.len());
        match rng.below(4) {
            0 => out[at] ^= 1 << rng.below(8),
            1 => out.truncate(at),
            2 => {
                let end = (at + rng.below(64)).min(out.len());
                let run = out[at..end].to_vec();
                out.splice(at..at, run);
            }
            _ => {
                let junk: Vec<u8> = (0..rng.below(16)).map(|_| rng.below(256) as u8).collect();
                out.splice(at..at, junk);
            }
        }
    }
    out
}

/// xorshift64: tiny, deterministic, and good enough to pick mutations.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// A DOCX's `word/document.xml`.
pub(crate) fn document_xml(docx: &[u8]) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(Cursor::new(docx)).unwrap();
    let mut xml = Vec::new();
    zip.by_name("word/document.xml")
        .unwrap()
        .read_to_end(&mut xml)
        .unwrap();
    xml
}

/// `template` with its `word/document.xml` replaced by `xml`: a well-formed archive, so
/// the corruption reaches the XML reader instead of stopping at the zip reader.
pub(crate) fn docx_with(template: &[u8], xml: &[u8]) -> Vec<u8> {
    let mut source = zip::ZipArchive::new(Cursor::new(template)).unwrap();
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..source.len() {
        let entry = source.by_index_raw(i).unwrap();
        if entry.name().unwrap() == "word/document.xml" {
            drop(entry);
            out.start_file(
                "word/document.xml",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            out.write_all(xml).unwrap();
        } else {
            out.raw_copy_file(entry).unwrap();
        }
    }
    out.finish().unwrap().into_inner()
}
