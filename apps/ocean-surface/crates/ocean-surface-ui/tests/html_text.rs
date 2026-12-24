//! Ocean shows text that agents write. Only the Markdown renderer may turn text
//! into HTML, because it escapes what it is given. Every other view, and the
//! page script in index.html, builds elements.

use std::path::Path;

#[test]
fn only_rendered_markdown_is_set_as_html() {
    let mut found = 0;
    let mut stack = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                let source = std::fs::read_to_string(&path).expect("read a source file");
                for value in source.split("inner_html=").skip(1) {
                    // A streamed block keeps the HTML the renderer returned for it.
                    let streamed =
                        path.ends_with("markdown_stream.rs") && value.starts_with("b.html>");
                    assert!(
                        streamed || value.starts_with("crate::markdown::render("),
                        "{}: inner_html={}",
                        path.display(),
                        value.lines().next().unwrap_or_default()
                    );
                    found += 1;
                }
            }
        }
    }
    assert!(found > 0, "the Markdown views set inner_html");
}

#[test]
fn the_page_script_never_sets_html_text() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../index.html");
    let html = std::fs::read_to_string(page).expect("read index.html");
    for writer in ["innerHTML", "outerHTML", "insertAdjacentHTML"] {
        assert!(!html.contains(writer), "index.html uses {writer}");
    }
}
