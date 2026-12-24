//! Hybrid page perception. Default: a cheap structured read — visible
//! interactive elements with a one-element `ref` (selector) + role + text, plus the
//! page's visible text, sized to the model that asked. The caller decides whether
//! to additionally grab a screenshot (visual pages). Everything here is pure: it
//! builds scripts and checks answers, and compiles without a browser engine.

use serde::{Deserialize, Serialize};

use crate::error::BrowserError;

/// One interactive element the agent can target by `ref`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ElementRef {
    /// CSS selector usable with click_selector. It names the mark this read put
    /// on the element, so it matches that one element until the page redraws it
    /// or the page is read again.
    pub r#ref: String,
    pub role: String,
    pub text: String,
}

/// Structured page read.
#[derive(Debug, Serialize, Deserialize)]
pub struct PageRead {
    pub url: String,
    pub title: String,
    /// Visible interactive elements (links, buttons, inputs).
    pub elements: Vec<ElementRef>,
    /// Trimmed visible text.
    pub text: String,
    /// True when the page looks visual (canvas/video heavy) and a screenshot
    /// is recommended over the structured read.
    pub visual_hint: bool,
    /// Present only when something was left out: how much there was in all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<Truncated>,
}

/// Totals before a [`ReadBudget`] cut the read short.
#[derive(Debug, Serialize, Deserialize)]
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

/// JS that builds a [`PageRead`] as JSON, sized to `budget`. A single expression,
/// so it can be passed to page.evaluate. Only numbers are put into the script.
///
/// Each listed element is marked with `data-ocean-ref`, and the mark is its ref.
/// The first half of a mark is random per read, so a ref from an earlier read,
/// even of another page, cannot match an element of this one.
pub fn read_page_js(budget: &ReadBudget) -> String {
    let ReadBudget {
        max_elements,
        max_text_chars,
        max_element_text,
    } = budget;
    format!(
        "({READ_PAGE_FN})({{maxElements:{max_elements},maxText:{max_text_chars},maxElementText:{max_element_text}}})"
    )
}

const READ_PAGE_FN: &str = r#"(b) => {
  const sel = (el) => {
    if (el.id) return '#' + CSS.escape(el.id);
    const parts = [];
    let n = el;
    while (n && n.nodeType === 1 && parts.length < 4) {
      let p = n.tagName.toLowerCase();
      if (n.classList.length) p += '.' + [...n.classList].slice(0,2).map(c=>CSS.escape(c)).join('.');
      const sibs = n.parentNode ? [...n.parentNode.children].filter(c=>c.tagName===n.tagName) : [];
      if (sibs.length > 1) p += `:nth-of-type(${sibs.indexOf(n)+1})`;
      parts.unshift(p);
      n = n.parentElement;
    }
    return parts.join(' > ');
  };
  const vis = (el) => {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0 && r.bottom > 0 && r.top < innerHeight;
  };
  document.querySelectorAll('[data-ocean-ref]').forEach(el => el.removeAttribute('data-ocean-ref'));
  const read = Math.random().toString(36).slice(2, 8);
  const mark = (el, i) => {
    const id = `${read}-${i}`;
    try { el.setAttribute('data-ocean-ref', id); } catch (_) { return sel(el); }
    return `[data-ocean-ref="${id}"]`;
  };
  const found = [...document.querySelectorAll('a,button,input,textarea,select,[role=button],[role=link]')].filter(vis);
  const elements = found.slice(0, b.maxElements).map((el, i) => ({
    ref: mark(el, i),
    role: el.getAttribute('role') || el.tagName.toLowerCase(),
    text: (el.innerText || (el.type === 'password' ? '' : el.value) || el.placeholder || el.getAttribute('aria-label') || '').trim().slice(0, b.maxElementText)
  }));
  const canvases = document.querySelectorAll('canvas,video').length;
  const allText = (document.body ? document.body.innerText : '').trim();
  const out = {
    url: location.href,
    title: document.title,
    elements,
    text: allText.slice(0, b.maxText),
    visual_hint: canvases > 0 && allText.length < 200
  };
  if (found.length > b.maxElements || allText.length > b.maxText) {
    out.truncated = { elements: found.length, text_chars: allText.length };
  }
  return JSON.stringify(out);
}"#;

/// JS that counts what `selector` matches; -1 when it is not a valid selector.
pub fn count_matches_js(selector: &str) -> String {
    let literal = serde_json::Value::from(selector);
    format!("(() => {{ try {{ return document.querySelectorAll({literal}).length }} catch (_) {{ return -1 }} }})()")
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
        assert!(read_page_js(&read_budget(None))
            .ends_with("({maxElements:120,maxText:6000,maxElementText:120})"));
        assert!(read_page_js(&read_budget(Some(8_192)))
            .ends_with("({maxElements:40,maxText:1500,maxElementText:60})"));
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
    fn a_selector_cannot_break_out_of_the_count_script() {
        let js = count_matches_js("a\"]); alert(1); (\"");
        assert!(
            js.contains(r#"querySelectorAll("a\"]); alert(1); (\"")"#),
            "{js}"
        );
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
