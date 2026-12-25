//! The text of each format. This runs in the child of [`super::reader`] alone, so a
//! crash, a loop or a flood of memory ends nothing else.

use std::io::{Cursor, Read};
use std::panic::{catch_unwind, AssertUnwindSafe};

use pdf_extract::{output_doc_page, PlainTextOutput};
use serde_json::Value;
use zip::{result::ZipError, ZipArchive};

use super::reader::Out;
use super::{Format, MAX_OUT};
use crate::jobs::text::start;

/// How much of one output of a notebook is shown.
const OUTPUT_LINES: usize = 20;
const OUTPUT_BYTES: usize = 1_000;

/// Give the text of `document` to `out`. The error says what is wrong with it.
pub(super) fn read(
    format: Format,
    document: &[u8],
    entry: Option<&str>,
    out: &mut Out,
) -> Result<(), String> {
    match (format, entry) {
        (Format::Pdf, _) => pdf(document, out),
        (Format::Notebook, _) => notebook(document, out),
        (Format::Zip, None) => zip_list(document, out),
        (Format::Zip, Some(entry)) => zip_entry(document, entry, out),
    }
}

/// Reading a broken PDF often panics.
fn unless_it_panics<T>(work: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(work)).ok()
}

fn pdf(document: &[u8], out: &mut Out) -> Result<(), String> {
    std::panic::set_hook(Box::new(|_| {}));
    let loaded = unless_it_panics(|| pdf_extract::Document::load_mem(document));
    let mut document = match loaded {
        Some(Ok(document)) => document,
        Some(Err(error)) => return Err(format!("the PDF is broken: {error}")),
        None => return Err("the PDF is broken".into()),
    };
    if document.is_encrypted() && document.decrypt("").is_err() {
        return Err("the PDF needs a password".into());
    }
    let pages = document.get_pages().len();
    // Pages without text wait here, so that a scan ends with an error.
    let mut waiting = String::new();
    let mut has_text = false;
    for page in 1..=pages {
        let mut text = String::new();
        let whole = unless_it_panics(|| {
            output_doc_page(&document, &mut PlainTextOutput::new(&mut text), page as u32)
        });
        waiting += &format!("[page {page} of {pages}]\n");
        let text = text.trim();
        if !text.is_empty() {
            has_text = true;
            waiting += text;
            waiting.push('\n');
        }
        if !matches!(whole, Some(Ok(()))) {
            waiting += "[Ocean cannot read the rest of this page]\n";
        }
        waiting.push('\n');
        if has_text && !out.add(&std::mem::take(&mut waiting)) {
            return Ok(());
        }
    }
    match has_text {
        true => Ok(()),
        false => Err("Ocean finds no text in the PDF; its pages may be pictures".into()),
    }
}

fn notebook(document: &[u8], out: &mut Out) -> Result<(), String> {
    let notebook: Value = serde_json::from_slice(document).map_err(|error| error.to_string())?;
    let cells = notebook["cells"].as_array().ok_or("it has no cells")?;
    let mut has_room = out.add(&format!(
        "[notebook with {} cells, without what only a program needs; `cat` prints the file \
         itself, for an edit]\n",
        cells.len()
    ));
    for (cell, number) in cells.iter().zip(1..) {
        let kind = cell["cell_type"].as_str().unwrap_or("unknown");
        let mut text = format!("\n[cell {number}, {kind}]\n{}\n", joined(&cell["source"]));
        for output in cell["outputs"].as_array().into_iter().flatten() {
            text += &format!("[output]\n{}\n", shortened(&printed(output)));
        }
        has_room = has_room && out.add(&text);
    }
    Ok(())
}

/// A text is saved as one string or as its lines.
fn joined(text: &Value) -> String {
    let lines = text.as_array().into_iter().flatten();
    let text: String = text
        .as_str()
        .into_iter()
        .chain(lines.filter_map(Value::as_str))
        .collect();
    text.trim_end().to_owned()
}

fn printed(output: &Value) -> String {
    if let (Some(name), Some(value)) = (output["ename"].as_str(), output["evalue"].as_str()) {
        return format!("{name}: {value}");
    }
    let data = &output["data"];
    if !data["text/plain"].is_null() {
        return joined(&data["text/plain"]);
    }
    match data.as_object() {
        Some(kinds) => kinds.keys().map(|kind| format!("[{kind}]")).collect(),
        None => joined(&output["text"]),
    }
}

fn shortened(text: &str) -> String {
    let end = text.match_indices('\n').nth(OUTPUT_LINES - 1);
    let shown = start(&text[..end.map_or(text.len(), |(at, _)| at)], OUTPUT_BYTES);
    match text.len() - shown.len() {
        0 => text.to_owned(),
        more => format!("{shown}\n[... {more} bytes not shown ...]"),
    }
}

fn zip_list(document: &[u8], out: &mut Out) -> Result<(), String> {
    let archive = open(document)?;
    let mut has_room = out.add(&format!(
        "[zip file with {} entries, by size in bytes; add `/` and a name to the path to read \
         one]\n",
        archive.len()
    ));
    for index in 0..archive.len() {
        let entry = archive.by_index_data(index).map_err(broken_zip)?;
        let name = entry.name().map_err(broken_zip)?;
        // A name with a line break could pass for more entries.
        let name = name.replace(char::is_control, "\u{fffd}");
        has_room = has_room && out.add(&format!("{:>10}  {name}\n", entry.size()));
    }
    Ok(())
}

fn zip_entry(document: &[u8], name: &str, out: &mut Out) -> Result<(), String> {
    let mut archive = open(document)?;
    let mut entry = archive.by_name(name).map_err(|error| match error {
        ZipError::FileNotFound => format!("the zip file has no entry `{name}`"),
        error => format!("cannot read the entry `{name}`: {error}"),
    })?;
    if entry.enclosed_name().is_none() {
        return Err(format!(
            "the entry `{name}` leads out of the zip file, so Ocean does not read it"
        ));
    }
    if entry.is_dir() {
        return Err(format!("the entry `{name}` is a folder"));
    }
    let mut text = Vec::new();
    // What the zip file says about the size of an entry can be wrong.
    let read = entry
        .by_ref()
        .take(MAX_OUT as u64 + 1)
        .read_to_end(&mut text);
    read.map_err(|error| format!("the entry `{name}` is broken: {error}"))?;
    if text.len() > MAX_OUT {
        let megabytes = MAX_OUT / 1024 / 1024;
        return Err(format!("the entry `{name}` is larger than {megabytes} MB"));
    }
    if text.contains(&0) {
        return Err(format!("the entry `{name}` is no text"));
    }
    out.add(&String::from_utf8_lossy(&text));
    Ok(())
}

fn open(document: &[u8]) -> Result<ZipArchive<Cursor<&[u8]>>, String> {
    ZipArchive::new(Cursor::new(document)).map_err(broken_zip)
}

fn broken_zip(error: ZipError) -> String {
    format!("the zip file is broken: {error}")
}
