//! The cards below the list in the FLOW rail: the machine the daemon runs on,
//! from its `GET /v1/host`, and what an AgentsWorld control API counts. The
//! second one is hidden whenever that API does not answer.

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use serde::Deserialize;
use unicode_width::UnicodeWidthStr;

use crate::shell::{components::chat::sanitize_line, panel, theme};

/// One sample of the daemon machine, as `GET /v1/host` answers it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct HostStatus {
    /// False when the daemon's platform exposes no `/proc`.
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub cores: Option<u32>,
    #[serde(default)]
    pub load1: Option<f64>,
    #[serde(default)]
    pub mem_total_kb: Option<u64>,
    #[serde(default)]
    pub mem_available_kb: Option<u64>,
    #[serde(default)]
    pub swap_total_kb: Option<u64>,
    #[serde(default)]
    pub swap_free_kb: Option<u64>,
}

/// AgentsWorld counts for the optional factory line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FactoryCounts {
    pub working: u64,
    pub ci_wait: u64,
    pub queued: u64,
    pub needs_you: u64,
}

impl FactoryCounts {
    /// Reduce the control API's live view. `None` when the body is not that
    /// view, so an unrelated service on the port never draws a line.
    pub fn from_live(body: &serde_json::Value) -> Option<Self> {
        let live = body.get("live").unwrap_or(body);
        let len = |key: &str| live.get(key)?.as_array().map(|items| items.len() as u64);
        let total = |key: &str| live.get(key)?.get("total")?.as_u64();
        Some(Self {
            working: len("working")?,
            ci_wait: len("ci_wait")?,
            queued: total("queued")?,
            needs_you: total("needs_you").unwrap_or(0),
        })
    }
}

/// `42s`, `2m05`, `1h02`: at most five cells.
pub fn elapsed_label(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m{:02}", secs / 60, secs % 60),
        _ => format!("{}h{:02}", (secs / 3600).min(999), (secs % 3600) / 60),
    }
}

pub fn dim() -> Style {
    Style::default().fg(theme::COMMENT)
}

pub fn heading(text: &str) -> Line<'static> {
    Line::from(Span::styled(
        text.to_string(),
        dim().add_modifier(Modifier::BOLD),
    ))
}

fn gib(kb: u64) -> String {
    format!("{:.1}", kb as f64 / 1_048_576.0)
}

/// Host card: load against cores, memory in use, swap in use. Each part is
/// coloured on its own, and parts wrap onto further lines when the rail is
/// too narrow for one.
fn host_lines(host: Option<&HostStatus>, width: usize) -> Vec<Line<'static>> {
    let title = match host.and_then(|host| host.hostname.as_deref()) {
        Some(name) if !name.trim().is_empty() => {
            panel::fit_cells(&format!("HOST {}", sanitize_line(name.trim())), width)
        }
        _ => "HOST".to_string(),
    };
    let mut lines = vec![heading(&title)];
    let Some(host) = host.filter(|host| host.available) else {
        let text = if host.is_some() {
            "no /proc on the daemon box"
        } else {
            "not reported by daemon"
        };
        lines.push(Line::from(Span::styled(
            panel::fit_cells(text, width),
            dim(),
        )));
        return lines;
    };

    let mut parts: Vec<(String, Style)> = Vec::new();
    if let Some(load) = host.load1 {
        let cores = host.cores.unwrap_or(0);
        let style = match cores {
            0 => dim(),
            _ if load > f64::from(cores) => Style::default().fg(theme::RED),
            _ if load > f64::from(cores) * 0.7 => Style::default().fg(theme::YELLOW),
            _ => Style::default().fg(theme::FG),
        };
        let text = if cores > 0 {
            format!("load {load:.1}/{cores}")
        } else {
            format!("load {load:.1}")
        };
        parts.push((text, style));
    }
    if let (Some(total), Some(available)) = (host.mem_total_kb, host.mem_available_kb) {
        if total > 0 {
            let used = total.saturating_sub(available);
            let style = if available.saturating_mul(10) < total {
                Style::default().fg(theme::RED)
            } else if available.saturating_mul(5) < total {
                Style::default().fg(theme::YELLOW)
            } else {
                Style::default().fg(theme::FG)
            };
            parts.push((format!("mem {}/{}G", gib(used), gib(total)), style));
        }
    }
    if let (Some(total), Some(free)) = (host.swap_total_kb, host.swap_free_kb) {
        if total > 0 {
            let used = total.saturating_sub(free);
            let style = if used.saturating_mul(2) > total {
                Style::default().fg(theme::YELLOW)
            } else {
                dim()
            };
            parts.push((format!("swap {}/{}G", gib(used), gib(total)), style));
        }
    }

    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for (text, style) in parts {
        let needed = text.width() + if used == 0 { 0 } else { 2 };
        if used > 0 && used + needed > width {
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
        }
        if used > 0 {
            spans.push(Span::raw("  "));
            used += 2;
        }
        used += text.width();
        spans.push(Span::styled(panel::fit_cells(&text, width), style));
    }
    if !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

/// The widest wording of the factory counts that fits the rail.
fn factory_text(counts: FactoryCounts, width: usize) -> String {
    let FactoryCounts {
        working,
        ci_wait,
        queued,
        needs_you,
    } = counts;
    let variants = [
        format!("{working} working · {ci_wait} on CI · {queued} queued · {needs_you} need you"),
        format!("{working} work · {ci_wait} ci · {queued} queue · {needs_you} you"),
        format!("{working} work {ci_wait} ci {queued} q {needs_you} you"),
        format!("{working}w {ci_wait}ci {queued}q {needs_you}you"),
    ];
    variants
        .iter()
        .find(|text| text.width() <= width)
        .cloned()
        .unwrap_or_else(|| panel::fit_cells(&variants[3], width))
}

/// Both cards, each under its heading.
pub fn cards(
    host: Option<&HostStatus>,
    factory: Option<FactoryCounts>,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = host_lines(host, width);
    if let Some(counts) = factory {
        lines.push(heading("FACTORY"));
        let color = if counts.needs_you > 0 {
            theme::YELLOW
        } else {
            theme::FG
        };
        lines.push(Line::from(Span::styled(
            factory_text(counts, width),
            Style::default().fg(color),
        )));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn host_parts_are_coloured_when_the_box_is_under_pressure() {
        let tight = HostStatus {
            available: true,
            hostname: None,
            cores: Some(4),
            load1: Some(6.0),
            mem_total_kb: Some(8_000_000),
            mem_available_kb: Some(500_000),
            swap_total_kb: Some(0),
            swap_free_kb: Some(0),
        };
        let drawn = host_lines(Some(&tight), 40);
        let spans = &drawn[1].spans;
        assert_eq!(spans[0].style.fg, Some(theme::RED), "load above cores");
        assert_eq!(spans[2].style.fg, Some(theme::RED), "memory nearly gone");

        let calm = HostStatus {
            load1: Some(1.0),
            mem_available_kb: Some(6_000_000),
            ..tight
        };
        let drawn = host_lines(Some(&calm), 40);
        assert_eq!(drawn[1].spans[0].style.fg, Some(theme::FG));
        assert_eq!(drawn[1].spans[2].style.fg, Some(theme::FG));
    }

    #[test]
    fn every_card_line_fits_a_narrow_rail() {
        let host = HostStatus {
            available: true,
            hostname: Some("a-box-with-a-very-long-hostname".into()),
            cores: Some(4),
            load1: Some(19.92),
            mem_total_kb: Some(7_900_000),
            mem_available_kb: Some(600_000),
            swap_total_kb: Some(4_194_304),
            swap_free_kb: Some(1_048_576),
        };
        let factory = FactoryCounts {
            working: 16,
            ci_wait: 56,
            queued: 44,
            needs_you: 350,
        };
        let drawn = text(&cards(Some(&host), Some(factory), 26));
        for line in &drawn {
            assert!(line.width() <= 26, "{line:?} is wider than the rail");
        }
        let joined = drawn.join("\n");
        assert!(joined.contains("load 19.9/4"), "{joined}");
        assert!(joined.contains("mem 7.0/7.5G"), "{joined}");
        assert!(joined.contains("swap 3.0/4.0G"), "{joined}");
        // 26 cells takes the third wording; the terse one is for narrower rails.
        assert!(joined.contains("16 work 56 ci 44 q 350 you"), "{joined}");
        assert_eq!(factory_text(factory, 20), "16w 56ci 44q 350you");
        assert!(!text(&cards(Some(&host), None, 26)).contains(&"FACTORY".to_string()));
    }

    #[test]
    fn factory_counts_come_only_from_a_real_live_view() {
        let live = serde_json::json!({
            "working": [{}, {}],
            "ci_wait": [{}],
            "queued": {"total": 7},
            "needs_you": {"total": 3, "items": []},
        });
        assert_eq!(
            FactoryCounts::from_live(&live),
            Some(FactoryCounts {
                working: 2,
                ci_wait: 1,
                queued: 7,
                needs_you: 3
            })
        );
        assert_eq!(
            FactoryCounts::from_live(&serde_json::json!({"ok": true})),
            None
        );
    }

    #[test]
    fn elapsed_labels_stay_short() {
        assert_eq!(elapsed_label(42), "42s");
        assert_eq!(elapsed_label(125), "2m05");
        assert_eq!(elapsed_label(3_720), "1h02");
    }

    #[test]
    fn gib_formats_kib_with_one_decimal() {
        assert_eq!(gib(0), "0.0");
        assert_eq!(gib(1_048_576), "1.0");
        assert_eq!(gib(524_288), "0.5");
        assert_eq!(gib(1_048), "0.0");
        assert_eq!(gib(209_716), "0.2");
        assert_eq!(gib(16 * 1_048_576), "16.0");
        assert_eq!(gib(3 * 1_048_576 + 524_288), "3.5");
    }
}
