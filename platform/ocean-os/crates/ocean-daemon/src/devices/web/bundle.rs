//! Packs the web app that Trunk wrote into a folder. `build.rs` puts the result
//! inside the program, and the door packs the folder of `OCEAN_WEB_DIR` the same
//! way, so an app that works in one also works in the other.

use std::{
    fs,
    io::{self, Write as _},
    path::Path,
};

use flate2::{write::GzEncoder, Compression};

/// More than this is a mistake, such as a build without `--release`.
pub(super) const MOST: u64 = 40 * 1024 * 1024;

/// Every file below `folder`, compressed, by the path it is asked for with. The
/// same files always give the same bytes. It takes the whole app or nothing.
pub(super) fn pack(folder: &Path) -> io::Result<Vec<(String, Vec<u8>)>> {
    // Any other folder is a mistake, and could hold anything.
    if !folder.join("index.html").is_file() {
        return Err(io::Error::other("it has no index.html"));
    }
    let mut files = Vec::new();
    pack_folder(folder, "", &mut 0, &mut files)?;
    files.sort_unstable();
    Ok(files)
}

fn pack_folder(
    folder: &Path,
    at: &str,
    size: &mut u64,
    files: &mut Vec<(String, Vec<u8>)>,
) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = format!("{at}/{}", entry.file_name().to_string_lossy());
        let wrong = |what: &str| Err(io::Error::other(format!("{path} {what}")));
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            pack_folder(&entry.path(), &path, size, files)?;
            continue;
        }
        if !file_type.is_file() {
            return wrong("is a link");
        }
        if kind(&path).is_none() {
            return wrong("is of a type that Ocean does not serve");
        }
        *size += entry.metadata()?.len();
        if *size > MOST {
            return wrong("does not fit: the app has more than 40 MB");
        }
        let bytes = fs::read(entry.path())?;
        if path.ends_with(".wasm") && !bytes.starts_with(b"\0asm") {
            return wrong("is not WebAssembly");
        }
        files.push((path, gzip(&bytes)));
    }
    Ok(())
}

pub(super) fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::best());
    let packed = gzip.write_all(bytes).and_then(|()| gzip.finish());
    packed.expect("writing to memory works")
}

/// What a file with this ending is sent as. Files with any other ending are not
/// served.
pub(super) fn kind(path: &str) -> Option<&'static str> {
    Some(match path.rsplit_once('.')?.1 {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "txt" => "text/plain; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        "wasm" => "application/wasm",
        "png" => "image/png",
        "woff2" => "font/woff2",
        _ => return None,
    })
}
