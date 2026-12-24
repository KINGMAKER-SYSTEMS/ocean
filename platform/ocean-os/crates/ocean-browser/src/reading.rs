//! One reading of a page: all of its text and elements, those of its frames too.
//! The agent gets it in parts. Everything here is pure and compiles without a
//! browser engine; `frames.rs` fetches what a [`Reading`] is made of.

use std::hash::{BuildHasher, Hasher, RandomState};

use serde::Deserialize;

use crate::error::BrowserError;
use crate::perception::{cut, ElementRef, FrameCounts, PageRead, ReadBudget, Truncated};

/// How many frames of a page are read, besides the page itself.
pub const MAX_FRAMES: usize = 200;
/// How much text one reading holds.
pub const MAX_TEXT_CHARS: usize = 2_000_000;
/// How many elements one reading holds.
pub const MAX_ELEMENTS: usize = 10_000;
/// How much text of each element it holds: more than an answer ever shows.
pub const MAX_ELEMENT_CHARS: usize = 500;

const MAX_URL_CHARS: usize = 200;
const MAX_FIND_CHARS: usize = 200;
/// How much text is shown on either side of a match.
const SURROUNDINGS: usize = 120;

/// What one document holds, as the page script reports it.
#[derive(Debug, Default, Deserialize)]
pub struct Document {
    pub url: String,
    pub title: String,
    pub text: String,
    /// There was more text than the script was allowed to report.
    pub text_cut: bool,
    pub elements: Vec<Element>,
    /// How many elements there were in all.
    pub found: usize,
    pub canvases: usize,
}

#[derive(Debug, Deserialize)]
pub struct Element {
    pub role: String,
    pub text: String,
    pub on_screen: bool,
}

/// One frame of a page. The first is the page itself.
#[derive(Debug)]
pub struct Frame {
    pub id: String,
    pub url: String,
    pub content: Content,
}

#[derive(Debug)]
pub enum Content {
    Read(Document),
    /// The page does not show this frame, so its text is not on the page.
    Hidden,
    Failed(String),
}

/// What the agent asks of a page read.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReadRequest<'a> {
    /// The `next` of an earlier answer: go on there in the same reading.
    pub from: Option<&'a str>,
    /// Return only the places with these words.
    pub find: Option<&'a str>,
}

/// Where an answer starts in a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    element: usize,
    byte: usize,
}

#[derive(Debug, Default)]
pub struct Reading {
    id: String,
    /// The DevTools target that was read.
    pub tab: String,
    frame_ids: Vec<String>,
    url: String,
    title: String,
    text: String,
    text_chars: usize,
    /// Those on the screen come first.
    elements: Vec<ElementRef>,
    found: usize,
    visual_hint: bool,
    frames: Option<FrameCounts>,
}

/// A name for a reading that no other one has, not even one of another browser.
pub fn new_id() -> String {
    format!("{:07x}", RandomState::new().build_hasher().finish() >> 36)
}

/// The reading and the frame that a ref names, or `None` for a plain selector.
pub fn parse_ref(selector: &str) -> Option<(&str, usize)> {
    let mark = selector.trim().strip_prefix("[data-ocean-ref=")?;
    let mark = mark.strip_suffix(']')?.trim_matches(['"', '\'']);
    let mut parts = mark.split('-');
    let (reading, frame) = (parts.next()?, parts.next()?.parse().ok()?);
    Some((reading, frame))
}

impl Reading {
    /// `total` is the number of frames there were, the page itself included;
    /// `frames` are those that were looked at.
    pub fn new(id: String, tab: String, frames: Vec<Frame>, total: usize) -> Self {
        let mut reading = Self {
            id,
            tab,
            ..Self::default()
        };
        let mut counts = FrameCounts {
            total: total.saturating_sub(1),
            ..FrameCounts::default()
        };
        let (looked_at, mut canvases) = (frames.len(), 0);
        for (n, frame) in frames.into_iter().enumerate() {
            reading.frame_ids.push(frame.id);
            let name = format!("\n\n[frame {n}: {}", cut(&frame.url, MAX_URL_CHARS));
            let document = match frame.content {
                Content::Read(document) => document,
                Content::Hidden => {
                    counts.hidden += 1;
                    continue;
                }
                Content::Failed(reason) => {
                    counts.not_read += 1;
                    reading.text += &format!("{name}: not read: {reason}]");
                    continue;
                }
            };
            canvases += document.canvases;
            reading.found += document.found;
            if n == 0 {
                (reading.url, reading.title) = (document.url, document.title);
            } else if !document.text.is_empty() || !document.elements.is_empty() {
                reading.text += &format!("{name}]\n");
            }
            reading.text += &document.text;
            if document.text_cut {
                reading.text +=
                    &format!("\n[there is more; one reading holds {MAX_TEXT_CHARS} characters]");
            }
            let marked = document.elements.into_iter().enumerate();
            reading
                .elements
                .extend(marked.map(|(i, element)| ElementRef {
                    r#ref: format!("[data-ocean-ref=\"{}-{n}-{i}\"]", reading.id),
                    role: element.role,
                    text: element.text,
                    on_screen: element.on_screen,
                }));
        }
        reading.visual_hint = canvases > 0 && reading.text.chars().count() < 200;
        if looked_at < total {
            let read = looked_at.saturating_sub(1);
            reading.text += &format!(
                "\n\n[only the first {read} of {} frames were read]",
                counts.total
            );
        }
        if reading.elements.len() < reading.found {
            reading.text += &format!(
                "\n\n[only the first {} of {} elements are listed]",
                reading.elements.len(),
                reading.found
            );
        }
        reading.text_chars = reading.text.chars().count();
        reading.elements.sort_by_key(|element| !element.on_screen);
        reading.frames = (counts.total > 0).then_some(counts);
        reading
    }

    /// The DevTools id of the frame that a ref of this reading names.
    pub fn frame_id(&self, reading: &str, frame: usize) -> Option<&str> {
        let frame = (reading == self.id).then(|| self.frame_ids.get(frame));
        frame.flatten().map(String::as_str)
    }

    /// Whether `from` is a place in this reading.
    pub fn goes_on_at(&self, from: &str) -> bool {
        self.place(from).is_some()
    }

    /// Whether another reading of the page found the same. Scrolling is no change.
    pub fn same_content(&self, other: &Self) -> bool {
        let said = |reading: &Self| {
            let elements = reading.elements.iter();
            let mut said: Vec<_> = elements
                .map(|element| (element.role.clone(), element.text.clone()))
                .collect();
            said.sort_unstable();
            said
        };
        self.url == other.url && self.text == other.text && said(self) == said(other)
    }

    /// The part of this reading that `request` asks for, no larger than `budget`.
    pub fn answer(
        &self,
        request: ReadRequest<'_>,
        budget: &ReadBudget,
    ) -> Result<PageRead, BrowserError> {
        let from = match request.from {
            Some(from) => self.place(from).ok_or(BrowserError::ReadingOver)?,
            None => Place {
                element: 0,
                byte: 0,
            },
        };
        match request.find {
            Some(words) => self.find(&pattern(words)?, from, budget),
            None => Ok(self.go_on(from, budget)),
        }
    }

    /// Read a `next` that [`Self::part`] wrote.
    fn place(&self, from: &str) -> Option<Place> {
        let mut parts = from.trim().split(':');
        let id = parts.next()?;
        let place = Place {
            element: parts.next()?.parse().ok()?,
            byte: parts.next()?.parse().ok()?,
        };
        let ours = id == self.id
            && place.element <= self.elements.len()
            && self.text.is_char_boundary(place.byte);
        ours.then_some(place)
    }

    fn go_on(&self, from: Place, budget: &ReadBudget) -> PageRead {
        let next = Place {
            element: (from.element + budget.max_elements).min(self.elements.len()),
            byte: forward(&self.text, from.byte, budget.max_text_chars),
        };
        let elements = self.elements[from.element..next.element].iter();
        let text = self.text[from.byte..next.byte].to_string();
        let mut read = self.part(elements, text, next, budget);
        read.truncated = read.next.is_some().then_some(Truncated {
            elements: self.found,
            text_chars: self.text_chars,
        });
        read
    }

    fn find(
        &self,
        words: &regex::Regex,
        from: Place,
        budget: &ReadBudget,
    ) -> Result<PageRead, BrowserError> {
        let mut found =
            (from.element..self.elements.len()).filter(|&i| words.is_match(&self.elements[i].text));
        let elements: Vec<_> = found.by_ref().take(budget.max_elements).collect();
        let mut next = Place {
            element: found.next().unwrap_or(self.elements.len()),
            byte: self.text.len(),
        };

        let (mut text, mut matches) = (String::new(), 0);
        // Where the last piece in `text` ends in the page's text.
        let mut shown = 0;
        for hit in words.find_iter(&self.text) {
            matches += 1;
            let full = next.byte < self.text.len();
            if full || hit.start() < from.byte || hit.end() <= shown {
                continue;
            }
            let start = back(&self.text, hit.start(), SURROUNDINGS);
            let end = forward(&self.text, hit.end(), SURROUNDINGS);
            let (gap, start) = match text.is_empty() {
                true => ("", start),
                false if start <= shown => ("", shown),
                false => ("\n…\n", start),
            };
            let more = &self.text[start..end];
            let size = text.chars().count() + gap.chars().count() + more.chars().count();
            if size > budget.max_text_chars && !text.is_empty() {
                next.byte = hit.start();
                continue;
            }
            text = text + gap + more;
            shown = end;
        }
        let elements = elements.into_iter().map(|i| &self.elements[i]);
        let mut read = self.part(elements, text, next, budget);
        read.matches = Some(matches);
        Ok(read)
    }

    fn part<'a>(
        &self,
        elements: impl Iterator<Item = &'a ElementRef>,
        text: String,
        next: Place,
        budget: &ReadBudget,
    ) -> PageRead {
        let Place { element, byte } = next;
        let more = element < self.elements.len() || byte < self.text.len();
        PageRead {
            url: self.url.clone(),
            title: self.title.clone(),
            elements: elements
                .map(|element| ElementRef {
                    text: cut(&element.text, budget.max_element_text),
                    ..element.clone()
                })
                .collect(),
            text,
            visual_hint: self.visual_hint,
            matches: None,
            frames: self.frames,
            truncated: None,
            next: more.then(|| format!("{}:{element}:{byte}", self.id)),
            note: None,
        }
    }
}

/// The words in any case, with any white space between them.
fn pattern(words: &str) -> Result<regex::Regex, BrowserError> {
    if words.chars().count() > MAX_FIND_CHARS {
        return Err(BrowserError::InvalidFind(format!(
            "it takes at most {MAX_FIND_CHARS} characters"
        )));
    }
    let words: Vec<_> = words.split_whitespace().map(regex::escape).collect();
    regex::RegexBuilder::new(&words.join(r"\s+"))
        .case_insensitive(true)
        .build()
        .map_err(|error| BrowserError::InvalidFind(error.to_string()))
}

/// The byte `chars` characters after `at`, or the end.
fn forward(text: &str, at: usize, chars: usize) -> usize {
    let after = text[at..].char_indices().nth(chars);
    after.map_or(text.len(), |(i, _)| at + i)
}

/// The byte `chars` characters before `at`, or the start.
fn back(text: &str, at: usize, chars: usize) -> usize {
    let before = text[..at].char_indices().rev().take(chars).last();
    before.map_or(at, |(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perception::read_budget;

    const BUDGET: ReadBudget = ReadBudget {
        max_elements: 2,
        max_text_chars: 300,
        max_element_text: 5,
    };

    fn document(text: &str, elements: &[(&str, bool)]) -> Document {
        Document {
            url: "http://site.test/#top".into(),
            title: "Site".into(),
            text: text.into(),
            elements: elements
                .iter()
                .map(|(text, on_screen)| Element {
                    role: "button".into(),
                    text: text.to_string(),
                    on_screen: *on_screen,
                })
                .collect(),
            found: elements.len(),
            ..Document::default()
        }
    }

    fn frame(id: &str, content: Content) -> Frame {
        Frame {
            id: id.into(),
            url: format!("http://{id}.test/"),
            content,
        }
    }

    fn reading(frames: Vec<Frame>) -> Reading {
        let total = frames.len();
        Reading::new("abc".into(), "tab".into(), frames, total)
    }

    fn page(text: &str, elements: &[(&str, bool)]) -> Reading {
        reading(vec![frame("top", Content::Read(document(text, elements)))])
    }

    fn from(from: &str) -> ReadRequest<'_> {
        ReadRequest {
            from: Some(from),
            find: None,
        }
    }

    #[test]
    fn frames_are_named_and_what_was_not_read_is_said() {
        let mut long = document("cut here", &[]);
        long.text_cut = true;
        long.found = 7;
        let frames = vec![
            frame("top", Content::Read(document("Hello", &[("Buy", true)]))),
            frame("pay", Content::Read(document("Card", &[("Pay", true)]))),
            frame("pixel", Content::Hidden),
            frame("ad", Content::Failed("it did not answer in time".into())),
            frame("empty", Content::Read(document("", &[]))),
            frame("long", Content::Read(long)),
        ];
        let reading = Reading::new("abc".into(), "tab".into(), frames, 300);
        let read = reading
            .answer(ReadRequest::default(), &read_budget(None))
            .unwrap();
        assert_eq!(
            read.text,
            "Hello\n\n[frame 1: http://pay.test/]\nCard\n\n\
             [frame 3: http://ad.test/: not read: it did not answer in time]\n\n\
             [frame 5: http://long.test/]\ncut here\n\
             [there is more; one reading holds 2000000 characters]\n\n\
             [only the first 5 of 299 frames were read]\n\n\
             [only the first 2 of 9 elements are listed]"
        );
        let counts = read.frames.unwrap();
        assert_eq!((counts.total, counts.hidden, counts.not_read), (299, 1, 1));
        assert_eq!(read.url, "http://site.test/#top");

        let pay = &read.elements[1];
        assert_eq!(pay.r#ref, "[data-ocean-ref=\"abc-1-0\"]");
        let (id, n) = parse_ref(&pay.r#ref).unwrap();
        assert_eq!(reading.frame_id(id, n), Some("pay"));
        assert_eq!(reading.frame_id("other", n), None);
        assert_eq!(reading.frame_id(id, 99), None);
        for plain in ["#buy", "[data-ocean-ref]", "a[data-ocean-ref=\"abc-1-0\"]"] {
            assert_eq!(parse_ref(plain), None, "{plain}");
        }
    }

    #[test]
    fn going_on_gives_every_character_and_element_once() {
        let text: String = ('a'..='z')
            .cycle()
            .take(1_000)
            .chain("é…".chars())
            .collect();
        let elements = [
            ("one", false),
            ("two", true),
            ("three", false),
            ("fourteen", true),
            ("five", false),
        ];
        let reading = page(&text, &elements);
        let mut read = reading.answer(ReadRequest::default(), &BUDGET).unwrap();
        let truncated = read.truncated.as_ref().unwrap();
        assert_eq!((truncated.elements, truncated.text_chars), (5, 1_002));
        let (mut all, mut names) = (String::new(), Vec::new());
        loop {
            assert!(read.text.chars().count() <= 300 && read.elements.len() <= 2);
            all += &read.text;
            names.extend(read.elements.into_iter().map(|element| element.text));
            let Some(next) = read.next else { break };
            read = reading.answer(from(&next), &BUDGET).unwrap();
        }
        assert!(read.truncated.is_none());
        assert_eq!(all, text);
        assert_eq!(names, ["two", "fourt…", "one", "three", "five"]);
    }

    #[test]
    fn only_a_place_in_this_reading_can_be_gone_on_from() {
        let reading = page("é", &[]);
        assert!(reading.answer(from("abc:0:2"), &BUDGET).is_ok());
        for wrong in [
            "old:0:0", "abc", "abc:0", "abc:1:0", "abc:0:1", "abc:0:9", "abc:0:x",
        ] {
            let refused = reading.answer(from(wrong), &BUDGET);
            assert!(
                matches!(refused, Err(BrowserError::ReadingOver)),
                "{wrong}: {refused:?}"
            );
        }
    }

    #[test]
    fn find_shows_every_match_with_its_surroundings() {
        let filler = "x".repeat(400);
        let text = format!(
            "Total  \n PRICE: 1{filler}total price: 2, total price: 3{filler}é total price: 4"
        );
        let elements = [
            ("Total price", false),
            ("Other", true),
            ("total price?", true),
        ];
        let reading = page(&text, &elements);
        let request = ReadRequest {
            from: None,
            find: Some(" total price"),
        };
        let mut read = reading.answer(request, &BUDGET).unwrap();
        assert_eq!(read.matches, Some(4));
        assert_eq!(read.elements.len(), 2);
        assert!(
            read.text.starts_with("Total  \n PRICE: 1x"),
            "{}",
            read.text
        );
        assert!(read.truncated.is_none());
        let mut parts = vec![read.text];
        while let Some(next) = read.next {
            let request = ReadRequest {
                from: Some(&next),
                ..request
            };
            read = reading.answer(request, &BUDGET).unwrap();
            assert_eq!((read.matches, read.elements.len()), (Some(4), 0));
            parts.push(read.text);
        }
        for part in &parts {
            assert!(part.chars().count() <= 300, "{part}");
        }
        let all = parts.concat();
        for n in 1..=4 {
            assert_eq!(all.matches(&format!(": {n}")).count(), 1, "{all}");
        }

        let nothing = ReadRequest {
            from: None,
            find: Some("a.b"),
        };
        let read = page("axb", &[]).answer(nothing, &BUDGET).unwrap();
        assert_eq!((read.matches, read.text.as_str()), (Some(0), ""));
        assert!(read.next.is_none());
        let long = "x".repeat(201);
        let too_long = ReadRequest {
            from: None,
            find: Some(&long),
        };
        assert!(reading.answer(too_long, &BUDGET).is_err());
    }

    #[test]
    fn a_scrolled_page_has_the_same_content_and_a_new_value_does_not() {
        let before = page("Hello", &[("a", true), ("b", false)]);
        assert!(before.same_content(&page("Hello", &[("a", false), ("b", true)])));
        assert!(!before.same_content(&page("Hello", &[("a", true), ("c", false)])));
        assert!(!before.same_content(&page("Hello!", &[("a", true), ("b", false)])));
    }
}
