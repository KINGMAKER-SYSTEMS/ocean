//! Hybrid page perception. Default: a cheap structured read — interactive
//! elements with a one-element `ref` (selector) + role + text, plus the page's
//! text, in parts sized to the model that asked. The caller decides whether
//! to additionally grab a screenshot (visual pages). Everything here is pure: it
//! builds scripts and checks answers, and compiles without a browser engine.

use serde::Serialize;

use crate::error::BrowserError;

/// One interactive element the agent can target by `ref`.
#[derive(Debug, Clone, Serialize)]
pub struct ElementRef {
    /// CSS selector usable with click_selector. It names the mark this reading put
    /// on the element and the frame it is in, so it matches that one element until
    /// the page redraws it or the page is read again.
    pub r#ref: String,
    pub role: String,
    pub text: String,
    /// Whether the window shows it now. Written only when it does not.
    #[serde(skip_serializing_if = "is_true")]
    pub on_screen: bool,
}

fn is_true(value: &bool) -> bool {
    *value
}

/// One part of a [`Reading`](crate::reading::Reading).
#[derive(Debug, Serialize)]
pub struct PageRead {
    pub url: String,
    pub title: String,
    /// Interactive elements (links, buttons, inputs), those on the screen first.
    pub elements: Vec<ElementRef>,
    /// Text of the page, then that of its frames. For a search: the places found.
    pub text: String,
    /// True when the page looks visual (canvas/video heavy) and a screenshot
    /// is recommended over the structured read.
    pub visual_hint: bool,
    /// For a search: how often the words are in the text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matches: Option<usize>,
    /// Present only when the page has frames.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<FrameCounts>,
    /// Present only when there is more after this part: how much there is in all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Truncated>,
    /// Present only when there is more: the `from` that goes on here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct FrameCounts {
    pub total: usize,
    /// Frames the page does not show; their text is left out.
    pub hidden: usize,
    /// Frames that could not be read; the text names each with the reason.
    pub not_read: usize,
}

/// What the whole reading holds.
#[derive(Debug, Serialize)]
pub struct Truncated {
    pub elements: usize,
    pub text_chars: usize,
}

/// How much of a page one read may return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadBudget {
    pub max_elements: usize,
    pub max_text_chars: usize,
    pub max_element_text: usize,
}

/// Up to 16K tokens: one read should leave most of the window free.
const SMALL_READ: ReadBudget = ReadBudget {
    max_elements: 40,
    max_text_chars: 1_500,
    max_element_text: 60,
};
/// Up to 64K tokens: room for a few reads in one turn.
const MEDIUM_READ: ReadBudget = ReadBudget {
    max_elements: 80,
    max_text_chars: 3_000,
    max_element_text: 80,
};
/// Larger or unknown windows.
const LARGE_READ: ReadBudget = ReadBudget {
    max_elements: 120,
    max_text_chars: 6_000,
    max_element_text: 120,
};

/// The read size for a model with this context window, in tokens.
pub fn read_budget(context_window: Option<u32>) -> ReadBudget {
    match context_window {
        Some(..=16_384) => SMALL_READ,
        Some(..=65_536) => MEDIUM_READ,
        _ => LARGE_READ,
    }
}

/// JS that reads one document into a [`Document`](crate::reading::Document). It
/// is called with `mark` (the reading, or null to change nothing on the page),
/// `frame` (the number of this frame), `view` (left, top, right and bottom of
/// what the screen shows of it), `maxText`, `maxElements` and `maxElementText`.
///
/// Each element is marked with `data-ocean-ref`, which is its ref, and the marks
/// of an earlier reading are removed. `innerText` leaves out shadow roots and what
/// is put into their slots, so the elements around those are read part by part.
pub const READ_DOCUMENT_FN: &str = r#"(o) => {
  const INTERACTIVE = 'a,button,input,textarea,select,[role=button],[role=link]';
  const found = [];
  const mixed = new Set();
  let canvases = 0;
  const isShown = (el) => {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0 && el.checkVisibility({ visibilityProperty: true });
  };
  const walk = (root) => {
    for (const el of root.querySelectorAll('*')) {
      if (o.mark) el.removeAttribute('data-ocean-ref');
      if (el.matches(INTERACTIVE) && isShown(el)) found.push(el);
      if (el.matches('canvas,video')) canvases++;
      if (el.shadowRoot || el.localName === 'slot') {
        for (let n = el; n && !mixed.has(n); n = n.parentNode || n.host) mixed.add(n);
      }
      if (el.shadowRoot) walk(el.shadowRoot);
    }
  };
  walk(document);
  const textOf = (node) => {
    if (node.nodeType === 3) return node.data.replace(/\s+/g, ' ');
    if (node.nodeType !== 1) return '';
    if (node.localName === 'br') return '\n';
    const style = getComputedStyle(node);
    if (style.display === 'none') return '';
    let text;
    if (mixed.has(node)) {
      const inside = node.localName === 'slot'
        ? node.assignedNodes({ flatten: true })
        : (node.shadowRoot || node).childNodes;
      const parts = [];
      for (const child of inside) {
        let part = textOf(child);
        if (child.nodeType === 3) {
          if (style.visibility !== 'visible') continue;
          // Between blocks, the white space of the source is not shown.
          if ((parts.at(-1) ?? '\n').endsWith('\n')) part = part.trimStart();
        } else if (part.startsWith('\n') && parts.length) {
          parts.push(parts.pop().replace(/ $/, ''));
        }
        if (part) parts.push(part);
      }
      text = parts.join('');
    } else {
      text = node.innerText ?? node.textContent;
    }
    return /^(inline|contents)/.test(style.display) ? text : `\n${text}\n`;
  };
  const line = (text) => String(text ?? '').replace(/\s+/g, ' ').trim();
  const [left, top, right, bottom] = o.view;
  const elements = found.slice(0, o.maxElements).map((el, i) => {
    if (o.mark) el.setAttribute('data-ocean-ref', `${o.mark}-${o.frame}-${i}`);
    const r = el.getBoundingClientRect();
    const text = line(textOf(el)) || line(el.type === 'password' ? '' : el.value)
      || line(el.placeholder) || line(el.getAttribute('aria-label'));
    return {
      role: el.getAttribute('role') || el.localName,
      text: text.slice(0, o.maxElementText).toWellFormed(),
      on_screen: r.bottom > top && r.top < bottom && r.right > left && r.left < right
    };
  });
  const text = (document.body ? textOf(document.body) : '').replace(/\n{3,}/g, '\n\n').trim();
  return {
    url: location.href,
    title: document.title,
    text: text.slice(0, o.maxText).toWellFormed(),
    text_cut: text.length > o.maxText,
    elements,
    found: found.length,
    canvases
  };
}"#;

/// JS that looks a selector up in a document and its open shadow roots. It gives
/// the element when exactly one matches, else how many do, and -1 when it is not
/// a valid selector.
pub const FIND_ONE_FN: &str = r#"(selector) => {
  const found = [];
  const walk = (root) => {
    found.push(...root.querySelectorAll(selector));
    for (const el of root.querySelectorAll('*')) if (el.shadowRoot) walk(el.shadowRoot);
  };
  try { walk(document); } catch (_) { return -1; }
  return found.length === 1 ? found[0] : found.length;
}"#;

/// JS that says where the first visible part of an element is in its own frame: the
/// left, upper, right and lower edge.
pub const AREA_FN: &str = r#"function () {
  const part = [...this.getClientRects()].find((r) => r.width > 1 && r.height > 1);
  return part ? [part.left, part.top, part.right, part.bottom] : null;
}"#;

/// A JS expression that calls `function` with one argument, which cannot break
/// out of the script.
pub fn call_js(function: &str, argument: &serde_json::Value) -> String {
    format!("({function})({argument})")
}

/// At most `max` characters, with an ellipsis when some are left out.
pub(crate) fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// Whether a click may go ahead, given how many elements the selector matches.
/// Only exactly one will do: guessing between several clicks the wrong thing.
pub fn click_decision(selector: &str, matches: i64) -> Result<(), BrowserError> {
    match matches {
        1 => Ok(()),
        2.. => Err(BrowserError::AmbiguousRef(
            selector.to_string(),
            matches as usize,
        )),
        _ if selector.starts_with("[data-ocean-ref=") => Err(BrowserError::StaleRef),
        _ => Err(BrowserError::ElementNotFound(selector.to_string())),
    }
}

/// A captured page image and how it relates to the page.
#[derive(Debug, Clone)]
pub struct Screenshot {
    /// Base64 JPEG.
    pub data: String,
    /// Size of the image itself, read from its header.
    pub width: u32,
    pub height: u32,
    /// Size of the captured area in CSS pixels, the unit clicks use.
    pub css_width: f64,
    pub css_height: f64,
}

/// The tallest capture. Claude scales a longer side down to 2,576 pixels, and
/// refuses one over 3,000 in a chat with many pictures.
const MAX_CAPTURE_HEIGHT: f64 = 2_560.0;

/// The capture scale that makes an area come out at most `max_width` pixels wide
/// and [`MAX_CAPTURE_HEIGHT`] tall, and never larger than its CSS size. Chrome
/// multiplies the scale by the device pixel ratio, so that is divided out.
pub fn capture_scale(css_width: f64, css_height: f64, dpr: f64, max_width: f64) -> f64 {
    let fit = |max: f64, side: f64| max / side.max(1.0);
    fit(max_width, css_width)
        .min(fit(MAX_CAPTURE_HEIGHT, css_height))
        .min(1.0)
        / dpr.max(0.1)
}

/// Width and height from a JPEG's start-of-frame header.
pub fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    loop {
        let &[0xFF, marker, len_hi, len_lo] = bytes.get(at..at + 4)? else {
            return None;
        };
        // C0..CF are frame headers, except the three that carry tables.
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let &[h_hi, h_lo, w_hi, w_lo] = bytes.get(at + 5..at + 9)? else {
                return None;
            };
            let pair = |hi, lo| u32::from(u16::from_be_bytes([hi, lo]));
            return Some((pair(w_hi, w_lo), pair(h_hi, h_lo)));
        }
        at += 2 + usize::from(u16::from_be_bytes([len_hi, len_lo]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_budget_follows_the_context_window() {
        for (window, budget) in [
            (Some(8_192), SMALL_READ),
            (Some(16_384), SMALL_READ),
            (Some(16_385), MEDIUM_READ),
            (Some(65_536), MEDIUM_READ),
            (Some(65_537), LARGE_READ),
            (Some(200_000), LARGE_READ),
            (None, LARGE_READ),
        ] {
            assert_eq!(read_budget(window), budget, "{window:?}");
        }
    }

    #[test]
    fn only_a_single_match_may_be_clicked() {
        let stamped = "[data-ocean-ref=\"abc-1\"]";
        for (selector, matches, error) in [
            (stamped, 1, None),
            ("#buy", 1, None),
            (stamped, 0, Some("page changed since it was read")),
            ("#buy", 0, Some("element not found: #buy")),
            ("#", -1, Some("element not found: #")),
            (".card", 2, Some("ref matches 2 elements: .card")),
            (stamped, 2, Some("ref matches 2 elements")),
        ] {
            let got = click_decision(selector, matches)
                .err()
                .map(|e| e.to_string());
            match (got, error) {
                (None, None) => {}
                (Some(got), Some(error)) => assert!(got.starts_with(error), "{got}"),
                (got, _) => panic!("{selector} with {matches}: {got:?}"),
            }
        }
    }

    #[test]
    fn a_selector_cannot_break_out_of_its_script() {
        let js = call_js("f", &"a\"]); alert(1); (\"".into());
        assert_eq!(js, r#"(f)("a\"]); alert(1); (\"")"#);
    }

    #[test]
    fn capture_scale_caps_both_sides_and_undoes_the_pixel_ratio() {
        for (css_width, css_height, dpr, max_width, output) in [
            (800.0, 600.0, 1.0, 1280.0, 800.0),
            (800.0, 600.0, 2.0, 1280.0, 800.0),
            (2560.0, 1600.0, 1.0, 1280.0, 1280.0),
            (2560.0, 1600.0, 2.0, 960.0, 960.0),
            (1280.0, 12_800.0, 2.0, 1280.0, 256.0),
        ] {
            let width = css_width * dpr * capture_scale(css_width, css_height, dpr, max_width);
            assert!((width - output).abs() < 0.001, "{css_width}@{dpr}: {width}");
        }
    }

    #[test]
    fn jpeg_size_reads_the_frame_header() {
        // Start, a 4-byte table segment to skip, then a 300 by 200 frame.
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xC4, 0, 4, 9, 9, 0xFF, 0xC2, 0, 17, 8, 0, 200, 1, 44, 3,
        ];
        assert_eq!(jpeg_size(&jpeg), Some((300, 200)));
        for cut in 0..17 {
            assert_eq!(jpeg_size(&jpeg[..cut]), None, "cut at {cut}");
        }
        assert_eq!(jpeg_size(b"\x89PNG\r\n\x1a\n"), None);
    }
}
