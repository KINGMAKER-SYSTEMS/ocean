//! Short spoken commands that need no model: `scroll down`, `next tab`,
//! `open Safari`, `type hello`, `click`, `again`.
//!
//! Ported from Freefall's `freefall/instant.py`. [`find`] reads a request and
//! [`plan`] writes the same command line a model would write. That line still
//! goes through the safety rules in [`crate::gate`]; nothing here runs it.
//! Anything that only looks like one of these ("open the settings and turn on
//! dark mode", "type a reply to Anna") is `None` and belongs to the model.

use std::sync::LazyLock;

use crate::gate::Platform;
use crate::lines::commands::{MAX_OPEN_CHARS, MAX_TYPE_CHARS, quote};
use crate::lines::keys::parse_combo;
use crate::lines::links::{link_error, scheme_end};
use crate::pycompat::pattern::Flags;
use crate::pycompat::re::{PyRe, group};
use crate::pycompat::text::{digit_value, int, is_printable, is_space, len, lower, round, rstrip, split, strip};

/// "again" works this many seconds after a scroll.
pub const REPEAT_WINDOW_S: f64 = 15.0;
/// One scroll notch: 3 lines of 40 px.
const NOTCH_PX: i64 = 120;
const LINE_PX: i64 = 40;
const DEFAULT_NOTCHES: i64 = 3;
const MAX_NOTCHES: i64 = 30;
const MAX_NAME_CHARS: usize = 60;
/// A page is this much of the frame's height, so a little context stays.
const PAGE_FRACTION: f64 = 0.85;
const MAX_PAGES: i64 = 10;

/// IANA's top-level domains (version 2026121600, ASCII names only), from
/// <https://data.iana.org/TLD/tlds-alpha-by-domain.txt>.
const TLDS: &str = include_str!("tlds.txt");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Left,
    Right,
    Double,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    Open(String),
    /// Pixels; down is positive.
    Scroll(i64),
    /// Pages of the frame; down is positive.
    ScrollPages(f64),
    /// The last scroll again, or half of it.
    Repeat {
        dx: i64,
        dy: i64,
        half: bool,
    },
    Press(Vec<String>),
    Click(Click),
    Type(String),
}

/// The last scroll that ran in this session.
#[derive(Debug, Clone, Copy)]
pub struct LastScroll {
    pub seconds_ago: f64,
    pub dx: i64,
    pub dy: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Context<'a> {
    pub platform: Platform,
    /// The app that gets the input, when known.
    pub app: Option<&'a str>,
    pub last_scroll: Option<LastScroll>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shortcut {
    Find,
    Back,
    Forward,
    Reload,
    NewTab,
    Undo,
}

fn any_case(pattern: &str) -> PyRe {
    PyRe::new(
        pattern,
        Flags {
            ignore_case: true,
            ..Flags::default()
        },
    )
}

struct Patterns {
    /// Words that make a phrase a task for the model.
    tasky: PyRe,
    article: PyRe,
    open: PyRe,
    open_name: PyRe,
    polite: PyRe,
    please: PyRe,
    the_or_my: PyRe,
    app_word: PyRe,
    folder_word: PyRe,
    the: PyRe,
    key_word: PyRe,
    scroll: PyRe,
    page_scroll: PyRe,
    page_key: PyRe,
    another_page: PyRe,
    tab: PyRe,
    zoom: PyRe,
    click: PyRe,
    repeat: PyRe,
    browser: PyRe,
    /// Whole phrases only, English and Spanish: anything longer ("go back to
    /// the inbox") goes to the model.
    shortcuts: [(Shortcut, PyRe); 6],
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| {
    Patterns {
        tasky: any_case(
            r"\b(and|then|in|into|on|onto|to|with|for|from|at|about|after|before|until|so|that|which|if)\b|[,;:!?]",
        ),
        article: any_case(r"^(a|an|the|my|some|this|that|new)\b"),
        open: any_case(r"open\s+(.+)"),
        open_name: PyRe::plain(r"[\w .'&+~/-]+"),
        polite: any_case(r"^(?:please\s+|hey\s+freefall[,\s]+|freefall[,\s]+|can you\s+|could you\s+)+"),
        // Trailing words match only their last separator; the rest is stripped.
        // With `\s+` a miss would retry at every space of a long run.
        please: any_case(r"\splease[.!]*$"),
        the_or_my: any_case(r"^(the|my)\s+"),
        app_word: any_case(r"\s(app|application)$"),
        folder_word: any_case(r"\sfolder$"),
        the: any_case(r"^(the\s+)"),
        key_word: any_case(r"\s(key|keys)$"),
        scroll: any_case(
            r"scroll\s+(up|down)(?:\s+(?:by\s+)?(\d{1,3})(?:\s+(?:times|notches|steps|lines))?|\s+(a\s+(?:little\s+)?bit|a\s+little|a\s+lot|more))?",
        ),
        page_scroll: any_case(
            r"(?:scroll|go|move)\s+(up|down)\s+(?:by\s+)?(?:(half)\s+(?:a\s+|of\s+a\s+)?|(a|one|two|three|four|five|\d{1,2})\s+(?:full\s+|whole\s+|entire\s+)?)(?:page|screen)s?",
        ),
        page_key: any_case(r"page\s+(up|down)"),
        another_page: any_case(r"(?:another|one\s+more|next)\s+(?:full\s+)?(?:page|screen)|another(?:\s+one)?"),
        tab: any_case(r"(?:(?:go|switch)\s+to\s+)?(?:the\s+)?(next|previous|prev)\s+tab"),
        zoom: any_case(r"zoom\s+(in|out)"),
        click: any_case(r"(?:(double|right)[\s-]+)?click(?:\s+(?:here|there|it|that))?"),
        repeat: any_case(
            r"(again|once\s+more|one\s+more\s+time|keep\s+going|keep\s+scrolling|scroll\s+more|more)|((?:a\s+)?(?:little|tiny|bit|wee)(?:\s+bit)?\s+more)",
        ),
        // Families with channels and editions: "Google Chrome Canary".
        browser: PyRe::plain(
            r"(?:google\s+chrome|chromium|microsoft\s+edge|mozilla\s+firefox|firefox|safari|brave(?:\s+browser)?|opera)(?:\s.*)?",
        ),
        shortcuts: [
            (
                Shortcut::Find,
                any_case(
                    r"find|find\s+(?:on|in)\s+(?:this\s+|the\s+)?page|(?:open|show)\s+(?:the\s+)?find(?:\s+bar)?|search\s+(?:on\s+)?(?:this|the)\s+page|abr[ea]\s+(?:la\s+)?barra\s+de\s+b[uú]squeda|buscar\s+en\s+(?:la|esta)\s+p[aá]gina",
                ),
            ),
            (
                Shortcut::Back,
                any_case(
                    r"(?:go\s+)?back|go\s+back\s+a\s+page|(?:ir\s+)?atr[aá]s|vuelve\s+atr[aá]s|volver(?:\s+atr[aá]s)?|regresar",
                ),
            ),
            // A bare "forward" could mean an email.
            (Shortcut::Forward, any_case(r"go\s+forward|(?:ir\s+)?adelante|avanzar")),
            (
                Shortcut::Reload,
                any_case(
                    r"(?:reload|refresh)(?:\s+(?:the|this)\s+page)?|(?:recarga|recargar|actualiza|actualizar)(?:\s+(?:la|esta)\s+p[aá]gina)?",
                ),
            ),
            (
                Shortcut::NewTab,
                any_case(r"(?:open\s+)?(?:a\s+)?new\s+tab|(?:abr[ea]\s+)?(?:una\s+)?nueva\s+pesta[nñ]a"),
            ),
            (
                Shortcut::Undo,
                any_case(r"undo(?:\s+(?:that|it|this))?|deshac(?:er|e)(?:\s+eso)?"),
            ),
        ],
    }
});

const BROWSERS: &[&str] = &[
    "chrome",
    "msedge",
    "edge",
    "arc",
    "orion",
    "zen",
    "zen browser",
    "duckduckgo",
    "librewolf",
    "tor browser",
    "mullvad browser",
    "waterfox",
    "floorp",
    "vivaldi",
    "sigmaos",
    "dia",
    "comet",
    "thorium",
    "yandex",
    "whale",
    "naver whale",
    "epiphany",
    "gnome web",
    "konqueror",
];

/// Whether `app`, as the system names it, is a known web browser.
pub fn is_browser(app: &str) -> bool {
    let name = lower(strip(app));
    let name = strip(name.strip_suffix(".exe").unwrap_or(&name));
    BROWSERS.contains(&name) || PATTERNS.browser.is_full(name)
}

/// The one key chord of a shortcut. All but undo mean something else outside
/// a browser (cmd+r is Run in one app and Reply in another), so [`find`] uses
/// those only in a known browser.
fn shortcut_keys(shortcut: Shortcut, platform: Platform) -> Vec<String> {
    let mac = platform == Platform::Macos;
    let keys = match shortcut {
        Shortcut::Back if mac => ["cmd", "["],
        Shortcut::Back => ["alt", "left"],
        Shortcut::Forward if mac => ["cmd", "]"],
        Shortcut::Forward => ["alt", "right"],
        Shortcut::Find => [command_key(platform), "f"],
        Shortcut::Reload => [command_key(platform), "r"],
        Shortcut::NewTab => [command_key(platform), "t"],
        Shortcut::Undo => [command_key(platform), "z"],
    };
    keys.map(String::from).to_vec()
}

fn command_key(platform: Platform) -> &'static str {
    if platform == Platform::Macos { "cmd" } else { "control" }
}

fn quoted(s: &str) -> Option<&str> {
    let s = strip(s);
    let mut inner = s.chars();
    let (first, last) = (inner.next()?, inner.next_back()?);
    let pair = (first == last && matches!(first, '"' | '\'' | '“')) || (first == '“' && last == '”');
    pair.then_some(inner.as_str())
}

/// A web host: labels of letters, digits and inner hyphens, then a real TLD.
fn is_host(domain: &str) -> bool {
    let Some((labels, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    labels.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    }) && TLDS.split_whitespace().any(|known| known.eq_ignore_ascii_case(tld))
}

/// The address to open for `name`, or `None` when it is an app or folder.
/// A bare name becomes an https link only when it is a host with a real TLD.
/// A name with a scheme is returned even when it is not allowed, so [`plan`]
/// refuses it instead of the model trying it again.
fn instant_link(name: &str) -> Option<String> {
    let host = name.split(['/', '#', '?']).next().unwrap_or_default();
    let (domain, port) = host.split_once(':').unwrap_or((host, ""));
    let low = lower(domain);
    // Bundle ids and common local names, such as Notes.app.
    let local = (["com.", "org.", "net.", "io."]
        .iter()
        .any(|start| low.starts_with(start))
        && domain.matches('.').count() >= 2)
        || [".app", ".exe", ".txt", ".md", ".pdf", ".docx", ".xlsx"]
            .iter()
            .any(|end| low.ends_with(end));
    if !local && is_host(domain) && port.chars().all(|c| digit_value(c).is_some()) {
        return Some(format!("https://{name}"));
    }
    scheme_end(name).map(|_| name.to_string())
}

/// The address `open <rest>` asks for.
fn link_to_open(rest: &str) -> Option<String> {
    let in_quotes = quoted(rest);
    if in_quotes.is_none() && rest.contains(is_space) {
        return None;
    }
    let link = instant_link(in_quotes.filter(|name| !name.is_empty()).unwrap_or(rest));
    let is_https = |link: &Option<String>| link.as_deref().is_some_and(|link| link.starts_with("https://"));
    // A dictated sentence ends in a full stop: "Open Amazon.com."
    if in_quotes.is_none() && !is_https(&link) && !rest.contains(['/', '#', '?']) {
        let retry = rest.strip_suffix('.').and_then(instant_link);
        if is_https(&retry) {
            return retry;
        }
    }
    link
}

/// Dictation and some keyboards send an accent as its own character. Only the
/// copy compared with the shortcut phrases is joined up, never typed text.
fn join_accents(text: &str) -> String {
    text.replace("a\u{301}", "á")
        .replace("u\u{301}", "ú")
        .replace("n\u{303}", "ñ")
}

fn repeat(context: &Context<'_>, half: bool) -> Option<Intent> {
    let last = context.last_scroll?;
    let recent = (0.0..=REPEAT_WINDOW_S).contains(&last.seconds_ago);
    (recent && (last.dx, last.dy) != (0, 0)).then_some(Intent::Repeat {
        dx: last.dx,
        dy: last.dy,
        half,
    })
}

fn type_text(rest: &str) -> Option<Intent> {
    let p = &*PATTERNS;
    let body = match quoted(rest) {
        Some(body) => body,
        // Unquoted words that read like a task go to the model.
        None if p.article.is_search(rest) || p.tasky.is_search(rest) => return None,
        None => rest,
    };
    (!body.is_empty() && len(body) <= MAX_TYPE_CHARS && is_printable(body)).then(|| Intent::Type(body.to_string()))
}

fn open_app(rest: &str) -> Option<Intent> {
    let p = &*PATTERNS;
    let mut name = rest.to_string();
    for word in [&p.the_or_my, &p.app_word, &p.folder_word] {
        name = strip(&word.sub(&name, 0, |_| String::new())).to_string();
    }
    let plain = !name.is_empty()
        && len(&name) <= MAX_NAME_CHARS
        && split(&name).len() <= 4
        && p.open_name.is_full(&name)
        && !p.article.is_search(&name)
        && !p.tasky.is_search(&name)
        && !["tab", "window", "it", "this", "that", "up", "a new tab", "new tab"].contains(&lower(&name).as_str());
    plain.then_some(Intent::Open(name))
}

fn press(rest: &str, platform: Platform) -> Option<Intent> {
    let p = &*PATTERNS;
    let chord = p.the.sub(rest, 0, |_| String::new());
    let chord = p.key_word.sub(&chord, 0, |_| String::new()).replace('+', " ");
    let words = split(&chord);
    if words.is_empty() || words.len() > 5 {
        return None;
    }
    parse_combo(&words.join("+"), platform == Platform::Windows).map(Intent::Press)
}

/// The command `text` asks for, or `None`: send it to the model.
pub fn find(text: &str, context: &Context<'_>) -> Option<Intent> {
    let p = &*PATTERNS;
    if strip(text).contains('\n') || len(text) > MAX_TYPE_CHARS + 16 {
        return None;
    }
    let mut request = p.polite.sub(strip(text), 0, |_| String::new());
    if let Some(please) = p.please.search(&request) {
        let before = rstrip(&request[..please.get(0)?.start()]);
        request = before.strip_suffix(',').unwrap_or(before).to_string();
    }
    // Before the final punctuation goes: a last dot may belong to the address.
    if let Some(open) = p.open.fullmatch(&request)
        && let Some(link) = link_to_open(group(&open, 1))
    {
        return Some(Intent::Open(link));
    }
    let straight = request.replace('’', "'");
    let s = strip(straight.trim_end_matches([' ', '.', '!']));
    if s.is_empty() {
        return None;
    }
    let low = lower(s);
    // Any whitespace ends the verb: pasted text may carry a tab after it.
    let (verb, rest) = s.split_once(is_space).unwrap_or((s, ""));
    let (verb, rest) = (lower(verb), strip(rest));

    // Quoted words are text to act on, never a shortcut ("search 'undo'").
    if !s.contains(['"', '\'', '“', '”', '‘', '«', '»']) {
        let joined = join_accents(&low);
        let phrase = strip(joined.trim_start_matches(['¡', '¿']));
        if let Some((shortcut, _)) = p.shortcuts.iter().find(|(_, words)| words.is_full(phrase)) {
            // "open the find bar" outside a browser must not open "find bar".
            let here = *shortcut == Shortcut::Undo || context.app.is_some_and(is_browser);
            return here.then(|| Intent::Press(shortcut_keys(*shortcut, context.platform)));
        }
    }
    if verb == "type" && !rest.is_empty() {
        return type_text(rest);
    }
    if verb == "open" && !rest.is_empty() {
        return open_app(rest);
    }
    let sign = |direction: &str| if direction == "down" { 1 } else { -1 };
    if let Some(m) = p.scroll.fullmatch(&low) {
        let notches = match (group(&m, 2), group(&m, 3)) {
            ("", "" | "more") => DEFAULT_NOTCHES,
            ("", amount) if amount.contains("lot") => 8,
            ("", _) => 1,
            (count, _) => int(count).filter(|n| (1..=MAX_NOTCHES).contains(n))?,
        };
        return Some(Intent::Scroll(sign(group(&m, 1)) * notches * NOTCH_PX));
    }
    if let Some(m) = p.page_scroll.fullmatch(&low) {
        let pages = match (group(&m, 2), group(&m, 3)) {
            ("", "a" | "one") => 1.0,
            ("", "two") => 2.0,
            ("", "three") => 3.0,
            ("", "four") => 4.0,
            ("", "five") => 5.0,
            ("", count) => int(count).filter(|n| (1..=MAX_PAGES).contains(n))? as f64,
            _ => 0.5,
        };
        return Some(Intent::ScrollPages(sign(group(&m, 1)) as f64 * pages));
    }
    if let Some(m) = p.page_key.fullmatch(&low) {
        return Some(Intent::ScrollPages(sign(group(&m, 1)) as f64));
    }
    if p.another_page.is_full(&low) {
        // A bare "another" means nothing without a scroll just before.
        let names_a_page = !low.starts_with("another") || low.contains("page") || low.contains("screen");
        return repeat(context, false).or(names_a_page.then_some(Intent::ScrollPages(1.0)));
    }
    if let Some(m) = p.tab.fullmatch(&low) {
        let keys: &[&str] = if group(&m, 1) == "next" {
            &["control", "tab"]
        } else {
            &["control", "shift", "tab"]
        };
        return Some(Intent::Press(keys.iter().map(|key| key.to_string()).collect()));
    }
    if let Some(m) = p.zoom.fullmatch(&low) {
        let key = if group(&m, 1) == "in" { "=" } else { "-" };
        return Some(Intent::Press(vec![command_key(context.platform).into(), key.into()]));
    }
    if verb == "press" && !rest.is_empty() {
        return press(rest, context.platform);
    }
    if let Some(m) = p.click.fullmatch(&low) {
        return Some(Intent::Click(match group(&m, 1) {
            "double" => Click::Double,
            "right" => Click::Right,
            _ => Click::Left,
        }));
    }
    let m = p.repeat.fullmatch(&low)?;
    repeat(context, m.get(2).is_some())
}

/// `pixels` in the direction of `towards`, at least `least` of them.
fn at_least(least: i64, pixels: f64, towards: f64) -> i64 {
    let size = round(pixels.abs()).max(least);
    if towards < 0.0 { -size } else { size }
}

/// The command line for `intent` on a frame of `width` x `height` pixels, or
/// what to tell the user.
///
/// `pointer` is the user's pointer in the frame's pixels. A scroll lands there,
/// so the pointer does not jump, or else in the middle. A click needs it.
pub fn plan(intent: &Intent, width: i64, height: i64, pointer: Option<(i64, i64)>) -> Result<String, String> {
    if width <= 0 || height <= 0 {
        return Err("no screen frame yet".into());
    }
    let pointer = pointer.filter(|(x, y)| (0..width).contains(x) && (0..height).contains(y));
    let (x, y) = pointer.unwrap_or((width / 2, height / 2));
    Ok(match intent {
        Intent::Scroll(dy) => format!("scroll {x} {y} 0 {dy}"),
        Intent::ScrollPages(pages) => {
            let dy = at_least(NOTCH_PX, pages.abs() * height as f64 * PAGE_FRACTION, *pages);
            format!("scroll {x} {y} 0 {dy}")
        }
        Intent::Repeat { dx, dy, half } => {
            let scaled = |v: i64| match v {
                0 => 0,
                v => at_least(LINE_PX, v as f64 * if *half { 0.5 } else { 1.0 }, v as f64),
            };
            format!("scroll {x} {y} {} {}", scaled(*dx), scaled(*dy))
        }
        Intent::Press(keys) => format!("press {}", keys.join("+")),
        Intent::Type(text) => format!("type {}", quote(text)),
        Intent::Open(name) => {
            if let Some(error) = link_error(name) {
                return Err(error.into());
            }
            if len(name) > MAX_OPEN_CHARS {
                return Err(format!("open address exceeds {MAX_OPEN_CHARS} characters"));
            }
            format!("open {}", quote(name))
        }
        Intent::Click(click) => match (pointer, click) {
            (None, _) => {
                return Err(
                    "Point at what to click, then say \"click\": the pointer is not over the screen Ocean sees.".into(),
                );
            }
            (_, Click::Double) => format!("double {x} {y}"),
            (_, Click::Right) => format!("click {x} {y} right"),
            (_, Click::Left) => format!("click {x} {y}"),
        },
    })
}

/// A point on the desktop as pixels of a `width` x `height` frame that shows
/// `region` (x, y, width, height in desktop points), or `None` outside it.
pub fn pointer_in_frame(point: (f64, f64), region: [f64; 4], width: i64, height: i64) -> Option<(i64, i64)> {
    let [left, top, w, h] = region;
    let (x, y) = (point.0 - left, point.1 - top);
    let inside = (0.0..w).contains(&x) && (0.0..h).contains(&y);
    inside.then(|| ((x * width as f64 / w) as i64, (y * height as f64 / h) as i64))
}
