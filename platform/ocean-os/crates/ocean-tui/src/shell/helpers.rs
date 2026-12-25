//! The helpers that a chat has sent and that are still at work: one line each, right
//! below the chat, from `GET /v1/running`. `/stop` with what the line ends in stops one.

use ocean_agent_sdk::AgentSessionId;
use ocean_core::RequestId;
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use serde::Deserialize;
use unicode_width::UnicodeWidthStr;

use super::{components::chat::sanitize_line, panel::fit_cells, theme};

/// How much of an id tells one helper from the others of its chat.
const SHORT: usize = 4;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Helper {
    pub id: RequestId,
    /// The chat that sent it.
    pub chat: Option<AgentSessionId>,
    pub title: String,
    pub doing: String,
}

impl Helper {
    fn stop(&self) -> String {
        format!("/stop {}", &self.id.to_string()[..SHORT])
    }
}

/// Those of `chat`.
pub fn of_chat(helpers: &[Helper], chat: Option<AgentSessionId>) -> Vec<Helper> {
    let its = |helper: &&Helper| chat.is_some() && helper.chat == chat;
    helpers.iter().filter(its).cloned().collect()
}

/// The one helper whose id begins so.
pub fn named<'a>(helpers: &'a [Helper], name: &str) -> Option<&'a Helper> {
    let name = name.trim().to_lowercase();
    let mut found = helpers
        .iter()
        .filter(|helper| name.len() >= SHORT && helper.id.to_string().starts_with(&name));
    found.next().filter(|_| found.next().is_none())
}

/// Draw them at the bottom of `area` and return what is left above. They take a quarter
/// of it at most.
pub fn draw(frame: &mut Frame, area: Rect, helpers: &[Helper]) -> Rect {
    let rows = helpers.len().min(usize::from(area.height / 4));
    let mut left = area;
    left.height -= rows as u16;
    let place = Rect {
        y: area.y + left.height,
        height: rows as u16,
        ..area
    };
    let lines = lines(helpers, rows, usize::from(area.width));
    frame.render_widget(Paragraph::new(lines), place);
    left
}

fn lines(helpers: &[Helper], rows: usize, width: usize) -> Vec<Line<'static>> {
    let quiet = Style::default().fg(theme::COMMENT);
    let line = |helper: &Helper| {
        // A long title is cut, not what the helper does and how to stop it.
        let end = sanitize_line(&format!(" · {} · {}", helper.doing, helper.stop()));
        let title = sanitize_line(&format!("  {}", helper.title));
        let title = fit_cells(&title, width.saturating_sub(end.width()));
        Line::from(Span::styled(title + &end, quiet))
    };
    if helpers.len() <= rows {
        return helpers.iter().map(line).collect();
    }
    let shown = rows.saturating_sub(1);
    let more = format!("  and {} more helpers", helpers.len() - shown);
    let more = (rows > 0).then(|| Line::from(Span::styled(more, quiet)));
    helpers.iter().take(shown).map(line).chain(more).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn helpers(count: u128) -> Vec<Helper> {
        let helper = |number: u128| {
            serde_json::from_value(json!({
                "id": RequestId::from_u128(number << 112), "chat": RequestId::from_u128(7),
                "title": format!("reader: count\u{1b} {number}"), "doing": "uses grep",
            }))
        };
        (1..=count).map(|number| helper(number).unwrap()).collect()
    }

    fn drawn(helpers: &[Helper], rows: usize, width: usize) -> Vec<String> {
        let lines = lines(helpers, rows, width);
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn each_helper_has_one_line_that_says_how_to_stop_it() {
        let all = helpers(3);
        assert_eq!(
            drawn(&all[..1], 2, 80),
            ["  reader: count 1 · uses grep · /stop 0001"]
        );
        assert_eq!(drawn(&all[..1], 2, 30), ["  rea · uses grep · /stop 0001"]);
        let few = drawn(&all, 2, 80);
        assert!(few[0].contains("count 1"), "{few:?}");
        assert_eq!(few[1], "  and 2 more helpers");
        assert!(drawn(&all, 0, 80).is_empty());
    }

    #[test]
    fn only_a_clear_name_stops_one() {
        let all = helpers(3);
        assert_eq!(named(&all, " 0002 "), Some(&all[1]));
        for unclear in ["", "000", "0004", "now"] {
            assert_eq!(named(&all, unclear), None, "{unclear}");
        }
        let twice = [all[0].clone(), all[0].clone()];
        assert_eq!(named(&twice, "0001"), None);
        let chat = all[0].chat;
        assert_eq!(of_chat(&all, chat).len(), 3);
        assert_eq!(of_chat(&all, None), []);
    }
}
