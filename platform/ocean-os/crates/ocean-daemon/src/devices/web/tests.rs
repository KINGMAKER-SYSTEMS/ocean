use std::fs;

use http_body_util::BodyExt as _;
use tempfile::TempDir;

use super::*;

/// What `trunk build` leaves behind, in small: two scripts of the page itself,
/// one of them written on Windows, and one from a file.
const PAGE: &str = concat!(
    "<!doctype html><title>Ocean</title><script type=\"module\">",
    "import init from '/app-0123456789abcdef.js';\r\nawait init();</script>",
    "<script src=\"/more.js\"></script><script>const tag = \"<script\";</script>"
);

/// A folder with an app in `dist`, and a file beside it that is private.
pub(in crate::devices) fn write_app(folder: &Path) {
    for (path, text) in [
        ("devices.json", "private"),
        ("dist/index.html", PAGE),
        ("dist/app-0123456789abcdef.js", "export default () => {};"),
        ("dist/app-0123456789abcdef_bg.wasm", "\0asm"),
        ("dist/app_bg.wasm", "\0asm"),
        ("dist/icon-192.png", "PNG"),
        ("dist/manifest.webmanifest", "{}"),
        ("dist/snippets/ui-0123456789abcdef/events.mjs", "export {};"),
        ("dist/sw.js", "self;"),
        ("dist/tokens-FEDCBA98.css", "body {}"),
    ] {
        let path = folder.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

fn app() -> (TempDir, Web) {
    let folder = tempfile::tempdir().unwrap();
    write_app(folder.path());
    let web = Web::load(Some(&folder.path().join("dist")), "studio");
    (folder, web)
}

fn asking(name: header::HeaderName, value: &str) -> HeaderMap {
    HeaderMap::from_iter([(name, value.parse().unwrap())])
}

fn header(response: &Response, name: header::HeaderName) -> &str {
    let value = response.headers().get(name);
    value.map_or("", |value| value.to_str().unwrap())
}

async fn body(response: Response) -> Vec<u8> {
    let body = response.into_body().collect().await.unwrap();
    body.to_bytes().to_vec()
}

#[test]
fn only_the_scripts_of_the_app_itself_may_run() {
    let (_folder, web) = app();
    let answer = web.answer("/", &HeaderMap::new());
    let policy = header(&answer, header::CONTENT_SECURITY_POLICY);
    let scripts = policy
        .split("; ")
        .find(|rule| rule.starts_with("script-src"));
    assert_eq!(
        scripts.unwrap(),
        "script-src 'self' 'wasm-unsafe-eval' \
         'sha256-F0RZ2vDvm4B0nkCJfsnrJvhsVwd0+fXXDKqPVcIT2wk=' \
         'sha256-X4GPBTv5ifvFvZfOqmCrKfl1HMKk8/4gzXdZHgIxvro='"
    );
    for rule in [
        "default-src 'self'",
        "connect-src 'self'",
        "object-src 'none'",
        "base-uri 'none'",
        "form-action 'self'",
        "frame-ancestors 'none'",
    ] {
        assert!(policy.split("; ").any(|part| part == rule), "{rule}");
    }
    // Every answer has it, whatever it is.
    let not_modified = asking(header::IF_NONE_MATCH, header(&answer, header::ETAG));
    for (path, headers) in [
        ("/connect", HeaderMap::new()),
        ("/sw.js", HeaderMap::new()),
        ("/missing.js", HeaderMap::new()),
        ("/", not_modified),
    ] {
        let answer = web.answer(path, &headers);
        assert_eq!(header(&answer, header::CONTENT_SECURITY_POLICY), policy);
        assert_eq!(header(&answer, header::X_CONTENT_TYPE_OPTIONS), "nosniff");
        assert_eq!(header(&answer, header::REFERRER_POLICY), "no-referrer");
    }
}

#[test]
fn each_file_has_its_type_and_only_a_hashed_name_is_kept_for_long() {
    const LONG: &str = "public, max-age=31536000, immutable";
    let (_folder, web) = app();
    for (path, kind, cache) in [
        ("/", "text/html; charset=utf-8", "no-cache"),
        ("/connect", "text/html; charset=utf-8", "no-cache"),
        ("/connect.js", "text/javascript; charset=utf-8", "no-cache"),
        ("/sw.js", "text/javascript; charset=utf-8", "no-cache"),
        (
            "/snippets/ui-0123456789abcdef/events.mjs",
            "text/javascript; charset=utf-8",
            "no-cache",
        ),
        (
            "/manifest.webmanifest",
            "application/manifest+json",
            "no-cache",
        ),
        ("/icon-192.png", "image/png", "no-cache"),
        ("/tokens-FEDCBA98.css", "text/css; charset=utf-8", LONG),
        (
            "/app-0123456789abcdef.js",
            "text/javascript; charset=utf-8",
            LONG,
        ),
        (
            "/app-0123456789abcdef_bg.wasm",
            "application/wasm",
            "public, max-age=31536000, immutable, no-transform",
        ),
        ("/app_bg.wasm", "application/wasm", "no-cache, no-transform"),
    ] {
        let answer = web.answer(path, &HeaderMap::new());
        assert_eq!(answer.status(), StatusCode::OK, "{path}");
        assert_eq!(header(&answer, header::CONTENT_TYPE), kind, "{path}");
        assert_eq!(header(&answer, header::CACHE_CONTROL), cache, "{path}");
    }
}

#[tokio::test]
async fn a_path_names_a_file_of_the_app_or_its_page_and_nothing_on_the_disk() {
    let (folder, web) = app();
    let outside = folder.path().join("devices.json").display().to_string();
    for path in [
        "/",
        "/index.html",
        "/rooms/a",
        "/notes.json",
        "/../devices.json",
        "/%2e%2e/devices.json",
        "/..%2fdevices.json",
        "/snippets/../../devices.json",
        "//devices.json",
        "/dist",
        "/connect/",
        &outside,
    ] {
        let answer = web.answer(path, &HeaderMap::new());
        assert_eq!(answer.status(), StatusCode::OK, "{path}");
        assert_eq!(body(answer).await, PAGE.as_bytes(), "{path}");
    }
    // An old name of a file must not get the page: it would be kept as a script.
    for path in ["/app-fedcba9876543210.js", "/../index.html", "/%73w.js"] {
        let answer = web.answer(path, &HeaderMap::new());
        assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[test]
fn the_same_folder_is_packed_into_the_same_bytes() {
    let [first, second] = [(); 2].map(|()| {
        let folder = tempfile::tempdir().unwrap();
        write_app(folder.path());
        pack(&folder.path().join("dist")).unwrap()
    });
    assert!(first == second);
    // Neither depends on the order in which a folder lists its files.
    assert!(first.is_sorted());
    // The header of the format has room for a time: it stays empty.
    assert!(first.iter().all(|(_, gzip)| gzip[4..8] == [0; 4]));

    let folder = tempfile::tempdir().unwrap();
    write_app(folder.path());
    let dist = folder.path().join("dist");
    assert_eq!(first.len(), 9);
    for (path, gzip) in first {
        let packed = File::new(&path, gzip.into()).unwrap().unpack();
        assert!(packed == fs::read(dist.join(&path[1..])).unwrap(), "{path}");
    }
}

#[test]
fn an_app_with_anything_wrong_in_it_is_not_packed() {
    type Spoil = fn(&Path);
    let cases: &[(Spoil, &str)] = &[
        (
            |dist| fs::remove_file(dist.join("index.html")).unwrap(),
            "it has no index.html",
        ),
        (
            |dist| fs::write(dist.join("snippets/notes.json"), "{}").unwrap(),
            "/snippets/notes.json is of a type that Ocean does not serve",
        ),
        (
            |dist| fs::write(dist.join("app_bg.wasm"), [0; 64]).unwrap(),
            "/app_bg.wasm is not WebAssembly",
        ),
        (
            |dist| {
                let big = fs::File::create(dist.join("big.txt")).unwrap();
                big.set_len(bundle::MOST).unwrap();
            },
            "does not fit: the app has more than 40 MB",
        ),
        #[cfg(unix)]
        (
            |dist| std::os::unix::fs::symlink("sw.js", dist.join("a.js")).unwrap(),
            "/a.js is a link",
        ),
        #[cfg(unix)]
        (
            |dist| std::os::unix::fs::symlink("..", dist.join("all")).unwrap(),
            "/all is a link",
        ),
    ];
    for (spoil, message) in cases {
        let folder = tempfile::tempdir().unwrap();
        write_app(folder.path());
        let dist = folder.path().join("dist");
        spoil(&dist);
        let error = pack(&dist).unwrap_err().to_string();
        assert!(error.ends_with(message), "{error}");
        let web = Web::load(Some(&dist), "studio");
        assert!(!web.has_app(), "{message}");
        assert_eq!(web.files.len(), 2, "only the Connect page: {message}");
    }
}

/// With `OCEAN_WEB_BUNDLE` this looks at the whole app.
#[tokio::test]
async fn the_app_inside_this_program_is_served() {
    let web = Web::load(None, "studio");
    assert_eq!(web.has_app(), !BUILT_IN.is_empty());
    assert_eq!(has_app(None), !BUILT_IN.is_empty());
    assert_eq!(web.files.len(), BUILT_IN.len() + 2);
    for (path, gzip) in BUILT_IN {
        let answer = web.answer(path, &asking(header::ACCEPT_ENCODING, "gzip"));
        assert_eq!(answer.status(), StatusCode::OK, "{path}");
        assert_eq!(header(&answer, header::CONTENT_TYPE), kind(path).unwrap());
        assert!(body(answer).await == *gzip, "{path}");
    }
}

#[tokio::test]
async fn files_are_sent_compressed_to_a_browser_that_takes_it() {
    let (_folder, web) = app();
    for (path, offer, is_packed) in [
        ("/", "gzip, deflate, br", true),
        ("/", "br;q=1.0, gzip;q=0.8", true),
        ("/", "", false),
        ("/", "br", false),
        ("/", "gzip;q=0, br", false),
        ("/", "gzip; q=0.0", false),
        ("/app-0123456789abcdef_bg.wasm", "gzip", true),
        ("/connect.js", "gzip", true),
        ("/icon-192.png", "gzip", true),
    ] {
        let plain = web.answer(path, &HeaderMap::new());
        assert_eq!(header(&plain, header::CONTENT_ENCODING), "");
        let answer = web.answer(path, &asking(header::ACCEPT_ENCODING, offer));
        let encoding = header(&answer, header::CONTENT_ENCODING);
        assert_eq!(encoding == "gzip", is_packed, "{path} {offer}");
        assert_eq!(header(&answer, header::VARY), "accept-encoding");
        let same_tag = header(&answer, header::ETAG) == header(&plain, header::ETAG);
        assert_eq!(same_tag, !is_packed, "{path} {offer}");
        let (mut sent, plain) = (body(answer).await, body(plain).await);
        if is_packed {
            let packed = std::mem::take(&mut sent);
            let mut unpacked = GzDecoder::new(packed.as_slice());
            unpacked.read_to_end(&mut sent).unwrap();
        }
        assert_eq!(sent, plain, "{path} {offer}");
    }
}

#[tokio::test]
async fn a_browser_that_has_the_file_gets_no_second_copy() {
    let (_folder, web) = app();
    let first = web.answer("/", &HeaderMap::new());
    let tag = header(&first, header::ETAG);
    for known in [
        tag.to_string(),
        format!("W/{tag}"),
        format!("\"other\", {tag}"),
    ] {
        let answer = web.answer("/", &asking(header::IF_NONE_MATCH, &known));
        assert_eq!(answer.status(), StatusCode::NOT_MODIFIED, "{known}");
        assert_eq!(header(&answer, header::ETAG), tag);
        assert_eq!(header(&answer, header::CACHE_CONTROL), "no-cache");
        assert!(body(answer).await.is_empty());
    }
    let answer = web.answer("/", &asking(header::IF_NONE_MATCH, "\"other\""));
    assert_eq!(answer.status(), StatusCode::OK);
}

#[tokio::test]
async fn devices_can_connect_without_the_app() {
    let folder = tempfile::tempdir().unwrap();
    // Not an app, so none of it is read.
    fs::write(folder.path().join("notes.txt"), "private").unwrap();
    for app in [folder.path(), Path::new("/nowhere")] {
        let web = Web::load(Some(app), "studio");
        assert!(!web.has_app());
        assert!(!has_app(Some(app)));
        for path in ["/", "/rooms", "/notes.txt"] {
            let answer = web.answer(path, &HeaderMap::new());
            assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{path}");
        }
        let page = body(web.answer("/connect", &HeaderMap::new())).await;
        let page = String::from_utf8(page).unwrap();
        assert!(page.contains("content=\"Ocean studio\""), "{page}");
        assert!(page.contains("<title>Ocean studio</title>"));
        assert!(!page.contains("{computer}"));
        // Its script comes from a file, so the policy needs no hash for it.
        assert_eq!(inline_scripts(&page).count(), 0);
        let script = web.answer("/connect.js", &HeaderMap::new());
        assert_eq!(script.status(), StatusCode::OK);
    }
}
