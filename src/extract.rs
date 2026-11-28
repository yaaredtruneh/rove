//! Turning a file into plain text.
//!
//! Plain-text formats are decoded in process. PDF and DOCX parsers run in a child
//! process ([`extract_bounded`]) so a parser that hangs or crashes on a hostile file can
//! be killed without taking the indexer down. Every path is size-limited on input and
//! output.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Largest file whose contents are read.
pub const MAX_INPUT: u64 = 20 * 1024 * 1024;
/// Largest extracted text kept for one file.
pub const MAX_TEXT: usize = 8 * 1024 * 1024;
const MAX_PDF_PAGES: usize = 2000;
const DEADLINE: Duration = Duration::from_secs(10);
/// macOS `SF_DATALESS` (sys/stat.h): the file is a cloud placeholder, and reading it
/// would make the OS download it.
#[cfg(target_os = "macos")]
const SF_DATALESS: u32 = 0x4000_0000;

/// A file's text, with the byte offset where each PDF page starts.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Extracted {
    /// The whole text, UTF-8.
    pub text: String,
    /// Byte offsets of page starts in `text`; empty for formats without pages.
    pub pages: Vec<usize>,
}

/// Lowercased file extension, or empty.
pub fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

/// Whether Rove reads this file's contents. Other files are found by name only.
pub fn supported(path: &Path) -> bool {
    plain(path) || matches!(extension(path).as_str(), "pdf" | "docx")
}

/// Formats decoded directly from their bytes, without a parser subprocess.
pub fn plain(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "txt" | "md" | "markdown" | "py" | "rst" | "c" | "h"
    )
}

/// Metadata of a regular, locally present file; refuses symlinks and cloud
/// placeholders so reading never follows a link or triggers a download.
pub fn local_metadata(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.file_type().is_file(),
        "content extraction requires a regular local file"
    );
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        ensure!(
            meta.st_flags() & SF_DATALESS == 0,
            "content is a macOS dataless placeholder; download it explicitly and reindex"
        );
    }
    Ok(meta)
}

/// Decodes the bytes of a plain-text file.
pub fn plain_text(bytes: Vec<u8>) -> Result<Extracted> {
    let text = String::from_utf8(bytes).context("text is not valid UTF-8")?;
    ensure!(text.len() <= MAX_TEXT, "extracted text exceeds 8 MiB");
    ensure!(!text.trim().is_empty(), "no extractable text");
    Ok(Extracted {
        text,
        pages: Vec::new(),
    })
}

/// Extracts text in this process. The indexer calls this through
/// [`extract_bounded`] for anything that is not plain text.
pub fn extract(path: &Path) -> Result<Extracted> {
    ensure!(
        local_metadata(path)?.len() <= MAX_INPUT,
        "input exceeds 20 MiB extraction limit"
    );
    let extracted = match extension(path).as_str() {
        _ if plain(path) => return plain_text(fs::read(path)?),
        "pdf" => pdf(path)?,
        "docx" => Extracted {
            text: docx_text(&docx_xml(path)?)?,
            pages: Vec::new(),
        },
        _ => bail!("unsupported extraction format"),
    };
    ensure!(
        extracted.text.len() <= MAX_TEXT,
        "extracted text exceeds 8 MiB"
    );
    ensure!(
        !extracted.text.trim().is_empty(),
        "no extractable text (scanned PDFs require OCR, which is unsupported)"
    );
    Ok(extracted)
}

fn pdf(path: &Path) -> Result<Extracted> {
    let pages = pdf_extract::extract_text_by_pages(path).context("PDF text extraction failed")?;
    ensure!(pages.len() <= MAX_PDF_PAGES, "PDF exceeds 2000-page limit");
    let mut out = Extracted::default();
    for page in pages {
        out.pages.push(out.text.len());
        out.text.push_str(&page);
        out.text.push_str("\n\n");
        ensure!(out.text.len() <= MAX_TEXT, "extracted PDF exceeds 8 MiB");
    }
    Ok(out)
}

fn docx_xml(path: &Path) -> Result<String> {
    let mut zip = zip::ZipArchive::new(fs::File::open(path)?)?;
    let mut entry = zip
        .by_name("word/document.xml")
        .context("DOCX has no document.xml")?;
    ensure!(entry.size() <= MAX_TEXT as u64, "DOCX XML exceeds 8 MiB");
    let mut xml = String::new();
    // The declared size can lie; cap what is actually read.
    entry
        .by_ref()
        .take(MAX_TEXT as u64 + 1)
        .read_to_string(&mut xml)?;
    ensure!(xml.len() <= MAX_TEXT, "DOCX XML exceeds 8 MiB");
    Ok(xml)
}

/// The text of a DOCX `word/document.xml`: paragraphs become blank-line separated,
/// table cells and tabs become tabs, line breaks stay line breaks.
pub fn docx_text(xml: &str) -> Result<String> {
    use quick_xml::{Reader, events::Event};
    let mut reader = Reader::from_str(xml);
    let mut output = String::new();
    let mut in_text = false;
    loop {
        match reader.read_event()? {
            Event::Start(e) if e.local_name().as_ref() == "t" => in_text = true,
            Event::End(e) if e.local_name().as_ref() == "t" => in_text = false,
            Event::End(e) if e.local_name().as_ref() == "p" => output.push_str("\n\n"),
            Event::End(e) if e.local_name().as_ref() == "tc" => output.push('\t'),
            Event::Empty(e) if e.local_name().as_ref() == "tab" => output.push('\t'),
            Event::Empty(e) if matches!(e.local_name().as_ref(), "br" | "cr") => {
                output.push('\n');
            }
            Event::Text(e) if in_text => output.push_str(&e.xml10_content()),
            Event::CData(e) if in_text => output.push_str(&e.xml10_content()),
            Event::GeneralRef(e) if in_text => {
                let name = e.xml10_content();
                if let Some(c) = e.resolve_char_ref()? {
                    output.push(c);
                } else if let Some(value) = quick_xml::escape::resolve_predefined_entity(&name) {
                    output.push_str(value);
                } else {
                    bail!("unsupported XML entity {name}");
                }
            }
            Event::Eof => break,
            _ => {}
        }
        ensure!(output.len() <= MAX_TEXT, "DOCX text exceeds 8 MiB");
    }
    Ok(output)
}

/// Runs [`extract`] in a child process (`rove __extract`) and kills it after 10 seconds.
/// Temporary files go in `dir`, the data directory.
pub fn extract_bounded(path: &Path, dir: &Path) -> Result<Extracted> {
    let target = tempfile::NamedTempFile::new_in(dir)?;
    let errors = tempfile::NamedTempFile::new_in(dir)?;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("__extract")
        .arg(path)
        .arg(target.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(errors.reopen()?)
        .spawn()?;
    let start = Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() > DEADLINE {
            child.kill()?;
            child.wait()?;
            bail!("extraction exceeded 10-second limit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !child.wait()?.success() {
        let mut message = String::new();
        errors.reopen()?.take(4096).read_to_string(&mut message)?;
        bail!("extraction failed: {}", message.trim());
    }
    ensure!(
        target.as_file().metadata()?.len() <= MAX_TEXT as u64 * 2,
        "extraction output too large"
    );
    Ok(serde_json::from_reader(target.reopen()?)?)
}
