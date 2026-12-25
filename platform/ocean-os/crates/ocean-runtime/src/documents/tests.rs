use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use ocean_hashline::SnapshotStore;
use serde_json::{json, Value};
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

use super::*;
use crate::tools::read::ReadTool;
use crate::types::AgentTool;

/// This program in the role of a reader. It passes when it is only a test.
#[test]
fn the_reader() {
    reader::run(std::env::args_os().skip_while(|word| word != reader::ROLE));
}

fn this_program() -> Runner {
    let test = "documents::tests::the_reader";
    let arguments = ["--exact", test, "--nocapture", "--"];
    Runner {
        program: std::env::current_exe().unwrap(),
        arguments: arguments.map(Into::into).to_vec(),
    }
}

/// A folder with documents in it.
struct Folder(tempfile::TempDir);

impl Folder {
    fn new() -> Self {
        let _ = READER.set(this_program());
        Self(tempfile::tempdir().unwrap())
    }

    fn add(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.path().join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    /// What `read` says about a file in the folder.
    async fn read(&self, mut args: Value) -> Result<String, String> {
        let folder = self.0.path().to_str().unwrap();
        args["path"] = format!("{folder}/{}", args["path"].as_str().unwrap()).into();
        let result = ReadTool::new().execute("1", args).await;
        let short = |text: &str| text.replace(folder, "");
        match result {
            Ok(result) => Ok(short(result.content[0].as_text().unwrap())),
            Err(error) => Err(short(&error)),
        }
    }

    async fn error(&self, path: &str) -> String {
        self.read(json!({ "path": path })).await.unwrap_err()
    }

    /// The text of a document, with limits of its own.
    async fn within(&self, path: &Path, limits: Limits) -> Result<String, String> {
        take_apart(&this_program(), limits, find(path).unwrap()).await
    }
}

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in entries {
        archive
            .start_file(*name, SimpleFileOptions::default())
            .unwrap();
        archive.write_all(content).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

const MEDIA_BOX: &str = "/MediaBox [0 0 600 800]";

/// A PDF whose pages have this content, and these other entries in their dictionary.
fn pdf_of(pages: &[(&str, &str)]) -> Vec<u8> {
    let stream = |entries: &str, content: &str| {
        let length = content.len();
        format!("<< {entries} /Length {length} >>\nstream\n{content}\nendstream")
    };
    let kids: String = (0..pages.len())
        .map(|page| format!("{} 0 R ", 5 + 2 * page))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        // It draws itself without an end.
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 9 9] /Resources << /XObject << /Loop 4 0 R >> >>",
            "/Loop Do",
        ),
    ];
    for (page, (content, entries)) in pages.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R {entries} /Contents {} 0 R \
             /Resources << /Font << /F1 3 0 R >> /XObject << /Loop 4 0 R >> >> >>",
            6 + 2 * page
        ));
        objects.push(stream("", content));
    }
    let mut pdf = String::from("%PDF-1.4\n");
    let mut places = String::new();
    for (number, object) in (1..).zip(&objects) {
        places += &format!("{:010} 00000 n \n", pdf.len());
        pdf += &format!("{number} 0 obj\n{object}\nendobj\n");
    }
    let (size, start) = (objects.len() + 1, pdf.len());
    pdf += &format!(
        "xref\n0 {size}\n0000000000 65535 f \n{places}trailer\n<< /Size {size} /Root 1 0 R >>\n\
         startxref\n{start}\n%%EOF\n"
    );
    pdf.into_bytes()
}

fn words(text: &str) -> String {
    format!("BT /F1 12 Tf 50 700 Td ({text}) Tj ET")
}

#[tokio::test]
async fn a_zip_file_shows_its_entries_and_the_text_of_one() {
    let folder = Folder::new();
    let archive = zip_of(&[
        ("docs/plan.md", b"first\nsecond\nthird\n"),
        ("picture.png", b"\x89PNG\0\0"),
        ("two\nlines", b"-"),
        ("../x", b"outside"),
    ]);
    // Many formats are zip files with a name of their own.
    folder.add("a.docx", &archive);
    folder.add("empty.zip", zip_of(&[]));

    let list = folder.read(json!({ "path": "a.docx" })).await.unwrap();
    assert_eq!(
        list,
        "    1\t[zip file with 4 entries, by size in bytes; add `/` and a name to the path to \
         read one]\n    2\t        19  docs/plan.md\n    3\t         6  picture.png\n    \
         4\t         1  two\u{fffd}lines\n    5\t         7  ../x\n"
    );
    let list = folder.read(json!({ "path": "empty.zip" })).await.unwrap();
    assert!(list.contains("[zip file with 0 entries"), "{list}");

    let entry = json!({ "path": "a.docx/docs/plan.md", "offset": 2, "limit": 1 });
    let entry = folder.read(entry).await.unwrap();
    assert!(entry.starts_with("    2\tsecond\n[lines 2..3 "), "{entry}");

    for (path, error) in [
        (
            "a.docx/../x",
            "the entry `../x` leads out of the zip file, so Ocean does not read it",
        ),
        ("a.docx/none", "the zip file has no entry `none`"),
        ("a.docx/picture.png", "the entry `picture.png` is no text"),
    ] {
        assert_eq!(folder.error(path).await, format!("read /{path}: {error}"));
    }
    folder.add("plain.txt", "text");
    let error = folder.error("plain.txt/inside").await;
    assert!(error.contains("Not a directory"), "{error}");
}

#[tokio::test]
async fn a_zip_bomb_and_a_broken_zip_file_end_with_an_error() {
    let folder = Folder::new();
    let bomb = zip_of(&[("zeros", &vec![b'0'; 64 * 1024 * 1024])]);
    assert!(bomb.len() < 100_000);
    folder.add("bomb.zip", bomb);
    let error = folder.error("bomb.zip/zeros").await;
    let expected = "read /bomb.zip/zeros: the entry `zeros` is larger than 2 MB";
    assert_eq!(error, expected);

    folder.add("broken.zip", b"PK\x03\x04 and nothing else");
    let error = folder.error("broken.zip").await;
    let expected = "read /broken.zip: the zip file is broken: ";
    assert!(error.starts_with(expected), "{error}");

    let mut large = b"PK\x03\x04".to_vec();
    large.resize(MAX_IN + 1, 0);
    folder.add("large.zip", large);
    let error = folder.error("large.zip").await;
    assert_eq!(error, "read /large.zip: it is larger than 20 MB");
}

#[tokio::test]
async fn a_notebook_shows_its_cells_and_short_outputs() {
    let folder = Folder::new();
    let long: String = (0..30).map(|n| format!("line {n}\n")).collect();
    let notebook = json!({
        "nbformat": 4,
        "metadata": { "kernelspec": { "name": "python3" } },
        "cells": [
            { "cell_type": "markdown", "source": ["# Title\n", "Words"] },
            {
                "cell_type": "code",
                "source": "print(1)",
                "outputs": [
                    { "output_type": "stream", "text": [long] },
                    { "output_type": "display_data", "data": { "image/png": "aGVsbG8=" } },
                    {
                        "output_type": "execute_result",
                        "data": { "text/html": "<b>1</b>", "text/plain": ["1"] }
                    },
                    { "output_type": "error", "ename": "KeyError", "evalue": "'a'" }
                ]
            }
        ]
    });
    let path = folder.add("a.ipynb", notebook.to_string());
    let text = folder.within(&path, LIMITS).await.unwrap();
    let (note, cells) = text.split_once('\n').unwrap();
    assert!(note.starts_with("[notebook with 2 cells, "), "{note}");
    let shown: String = (0..20).map(|n| format!("line {n}\n")).collect();
    assert_eq!(
        cells,
        format!(
            "\n[cell 1, markdown]\n# Title\nWords\n\n[cell 2, code]\nprint(1)\n[output]\n\
             {shown}[... 80 bytes not shown ...]\n[output]\n[image/png]\n[output]\n1\n\
             [output]\nKeyError: 'a'\n"
        )
    );

    // One that is no JSON, as after a conflict, shows what is there.
    folder.add("broken.ipynb", "<<<<<<< ours\n{}\n");
    let text = folder.read(json!({ "path": "broken.ipynb" })).await;
    assert_eq!(text.unwrap(), "    1\t<<<<<<< ours\n    2\t{}\n");
}

/// The shown text is not what the file holds, so no edit may take it for that.
#[tokio::test]
async fn a_document_gives_no_tag_for_an_edit() {
    let folder = Folder::new();
    folder.add("a.zip", zip_of(&[("a", b"text")]));
    let snapshots = std::sync::Arc::new(std::sync::Mutex::new(SnapshotStore::default()));
    let cwd = folder.0.path().to_owned();
    let tool = ReadTool::for_cwd_with_snapshots(cwd, snapshots.clone());
    let result = tool.execute("1", json!({ "path": "a.zip/a" })).await;
    let result = result.unwrap();
    assert_eq!(result.content[0].as_text().unwrap(), "    1\ttext\n");
    assert!(snapshots.lock().unwrap().head("a.zip/a").is_none());
}

#[tokio::test]
async fn a_pdf_shows_its_text_by_page() {
    let folder = Folder::new();
    let (first, last) = (words("Hello world"), words("The end"));
    folder.add(
        "a.pdf",
        pdf_of(&[(&first, MEDIA_BOX), ("", MEDIA_BOX), (&last, MEDIA_BOX)]),
    );
    let text = folder.read(json!({ "path": "a.pdf" })).await.unwrap();
    assert_eq!(
        text,
        "    1\t[page 1 of 3]\n    2\tHello world\n    3\t\n    4\t[page 2 of 3]\n    5\t\n    \
         6\t[page 3 of 3]\n    7\tThe end\n    8\t\n"
    );
}

#[tokio::test]
async fn a_broken_pdf_ends_with_an_error_or_with_what_can_be_read() {
    let folder = Folder::new();
    folder.add("broken.pdf", "%PDF-1.4\nnothing more");
    let error = folder.error("broken.pdf").await;
    let expected = "read /broken.pdf: the PDF is broken";
    assert!(error.starts_with(expected), "{error}");

    folder.add("scan.pdf", pdf_of(&[("", MEDIA_BOX)]));
    let error = folder.error("scan.pdf").await;
    assert!(error.contains("Ocean finds no text in the PDF"), "{error}");

    // The code that takes a PDF apart panics at a page without a size.
    let good = words("Good");
    folder.add(
        "part.pdf",
        pdf_of(&[(&good, MEDIA_BOX), (&good, ""), (&good, MEDIA_BOX)]),
    );
    let text = folder.read(json!({ "path": "part.pdf" })).await.unwrap();
    let broken = "[page 2 of 3]\n    5\t[Ocean cannot read the rest of this page]";
    assert!(text.contains(broken), "{text}");
    assert!(text.contains("[page 3 of 3]\n    8\tGood"), "{text}");

    // This one makes it crash.
    folder.add(
        "crash.pdf",
        pdf_of(&[(&good, MEDIA_BOX), ("/Loop Do", MEDIA_BOX)]),
    );
    let text = folder.read(json!({ "path": "crash.pdf" })).await.unwrap();
    assert!(text.contains("[page 1 of 2]\n    2\tGood"), "{text}");
    assert!(
        text.contains("[the rest is missing: it is broken"),
        "{text}"
    );
}

#[tokio::test]
async fn a_reader_ends_at_its_limits() {
    let folder = Folder::new();
    let many = format!("{{\"cells\": [0{}]}}", ",0".repeat(4_000_000));
    let path = folder.add("many.ipynb", many);
    let memory = 64 * 1024 * 1024;
    let error = folder.within(&path, Limits { memory, ..LIMITS }).await;
    let expected = "it takes more than 64 MB of memory to open";
    assert_eq!(error.unwrap_err(), expected);

    let time = Duration::ZERO;
    let error = folder.within(&path, Limits { time, ..LIMITS }).await;
    let expected = "it takes longer than 0 seconds to open";
    assert_eq!(error.unwrap_err(), expected);

    // Also one that does not end by itself.
    let stuck = Runner {
        program: "/bin/sh".into(),
        arguments: ["-c", "sleep 300"].map(Into::into).to_vec(),
    };
    let begin = Instant::now();
    let limits = Limits { time, ..LIMITS };
    let error = take_apart(&stuck, limits, find(&path).unwrap()).await;
    assert_eq!(error.unwrap_err(), expected);
    assert!(begin.elapsed() < Duration::from_secs(60));
}

/// The test runs again as a process of its own, which then has the limits.
#[test]
fn a_reader_can_open_and_start_nothing() {
    const LIMITED: &str = "OCEAN_LIMITED_READER";
    if std::env::var_os(LIMITED).is_none() {
        let test = "documents::tests::a_reader_can_open_and_start_nothing";
        let mut again = std::process::Command::new(std::env::current_exe().unwrap());
        again
            .args(["--exact", test, "--nocapture"])
            .env(LIMITED, "1");
        let output = again.output().unwrap();
        assert_eq!(output.status.code(), Some(75), "{output:?}");
        return;
    }
    reader::keep_to(LIMITS).unwrap();
    let opened = File::open("/dev/null").is_ok();
    let connected = std::net::TcpListener::bind("127.0.0.1:0").is_ok();
    // The system lets root start programs all the same, but they need files too.
    let started = std::process::Command::new("/usr/bin/true").status().is_ok();
    println!("{opened} {connected} {started}");
    std::process::exit(if opened || connected || started {
        1
    } else {
        75
    });
}
