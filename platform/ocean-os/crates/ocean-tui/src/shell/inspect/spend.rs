//! `/spend`: what this chat, today and the last seven days used, and what is left of
//! each login's limits.

use chrono::{Local, NaiveTime, Utc};
use ocean_agent_sdk::AgentSessionId;
use ocean_core::{
    clients::HELPER,
    usage_answers::{LimitWindow, LoginLimits, UsageBy, UsageGroup, UsageReport, UsageSums},
};
use ratatui::text::{Line, Span};

use super::{bold, colored, count, since, theme, Answer, Page};
use crate::shell::{
    client::DaemonClient,
    components::session_tray::{compact_tokens, TokenUnits},
    sessions::{age, group_digits},
};

const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

#[derive(Debug, Clone)]
pub struct Spend {
    /// `None` before the chat has a session.
    pub chat: Option<UsageReport>,
    pub today: UsageReport,
    pub week: UsageReport,
    /// The part of the week that helpers used, whatever chat sent them.
    pub helpers: UsageSums,
    /// `None` while the daemon asks for them, which can take seconds.
    pub limits: Option<Result<Vec<LoginLimits>, String>>,
}

/// Asks the daemon, and calls `show` for what is used and once more with the limits.
pub async fn ask(
    client: &DaemonClient,
    session: Option<AgentSessionId>,
    show: impl Fn(Result<Answer, String>),
) {
    let now = Utc::now().timestamp_millis();
    let by_login = |since_ms, session| client.usage(UsageBy::Login, since_ms, session);
    let chat = async {
        match session {
            Some(_) => by_login(0, session).await.map(Some),
            None => Ok(None),
        }
    };
    let used = tokio::try_join!(
        chat,
        by_login(midnight_ms().unwrap_or(now), None),
        by_login(now - WEEK_MS, None),
        client.usage(UsageBy::Client, now - WEEK_MS, None)
    );
    let mut spend = match used {
        Ok((chat, today, week, clients)) => Spend {
            chat,
            today,
            week,
            helpers: of_helpers(clients),
            limits: None,
        },
        Err(error) => return show(Err(error)),
    };
    show(Ok(Answer::Spend(Box::new(spend.clone()))));
    spend.limits = Some(client.limits().await);
    show(Ok(Answer::Spend(Box::new(spend))));
}

fn of_helpers(clients: UsageReport) -> UsageSums {
    let mut groups = clients.groups.into_iter();
    let helpers = groups.find(|group| group.client.as_deref() == Some(HELPER));
    helpers.map(|group| group.sums).unwrap_or_default()
}

/// When today began where the user is.
fn midnight_ms() -> Option<i64> {
    let midnight = Local::now().with_time(NaiveTime::MIN).earliest()?;
    Some(midnight.timestamp_millis())
}

impl Page {
    pub(super) fn spend(&mut self, spend: &Spend) {
        self.sums("", "cost", "tokens", "requests", theme::COMMENT);
        let chat = spend.chat.as_ref().map(|report| &report.total);
        let helpers = Some(&spend.helpers).filter(|sums| sums.requests > 0);
        for (label, total) in [
            ("This chat", chat),
            ("Today", Some(&spend.today.total)),
            ("Seven days", Some(&spend.week.total)),
            ("· helpers", helpers),
        ] {
            let Some(total) = total else {
                continue;
            };
            let requests = group_digits(total.requests as usize);
            self.sums(label, &cost(total), &tokens(total), &requests, theme::FG);
        }
        self.blank();
        for group in &spend.week.groups {
            let head = colored(&format!("{:>10}  ", cost(&group.sums)), theme::FG);
            self.hang(vec![head], vec![colored(&login(group), theme::COMMENT)]);
        }
        if !spend.week.groups.is_empty() {
            self.blank();
        }
        let mut remark =
            "Costs are at the providers' list prices. A plan does not bill them.".to_owned();
        let unknown = spend.week.total.unknown_cost;
        if unknown > 0 {
            remark += &format!(
                " Of the seven days, {} left no known cost.",
                count(unknown, "request")
            );
        }
        self.say(&remark, theme::COMMENT);
        self.blank();

        self.hang(vec![], vec![bold("What is left")]);
        match &spend.limits {
            None => self.say("asking…", theme::COMMENT),
            Some(Err(error)) => self.say(error, theme::RED),
            Some(Ok(logins)) if logins.is_empty() => self.say(
                "No login has said yet. Providers say it when they answer.",
                theme::COMMENT,
            ),
            Some(Ok(logins)) => {
                for login in logins {
                    self.limits(login);
                }
            }
        }
    }

    fn sums(
        &mut self,
        label: &str,
        cost: &str,
        tokens: &str,
        requests: &str,
        color: ratatui::style::Color,
    ) {
        let row = format!("{label:<10}{cost:>10}{tokens:>9}{requests:>10}");
        self.rows.push(Line::from(colored(&row, color)));
    }

    fn limits(&mut self, login: &LoginLimits) {
        let name = login.login.as_deref().unwrap_or_default();
        let name = format!("{} {name}", login.provider);
        self.hang(vec![], vec![colored(name.trim_end(), theme::FG)]);
        let indent = || Span::raw("  ");
        for window in &login.windows {
            let share = colored(
                &format!("{:>4.0}% used  ", window.used_percent),
                shade(window),
            );
            let text = format!("{}, {}", window.name, reset(window));
            self.hang(vec![indent(), share], vec![colored(&text, theme::COMMENT)]);
        }
        if let Some(problem) = &login.problem {
            self.hang(vec![indent()], vec![colored(problem, theme::YELLOW)]);
        }
    }
}

fn login(group: &UsageGroup) -> String {
    let names = [&group.provider, &group.login].map(|name| name.as_deref().unwrap_or_default());
    let pays = match group.pays.as_deref() {
        Some("plan") => ", plan",
        Some("key") => ", billed by token",
        Some("local") => ", your own machines",
        _ => "",
    };
    format!("{}{pays}", names.join(" ").trim_end())
}

/// Zero requests cost nothing, but requests without a price are not free.
fn cost(sums: &UsageSums) -> String {
    match sums.nano_usd {
        Some(1..10_000_000) => "<$0.01".into(),
        None if sums.requests > 0 => "no price".into(),
        nano_usd => format!("${:.2}", nano_usd.unwrap_or(0) as f64 / 1e9),
    }
}

fn tokens(sums: &UsageSums) -> String {
    match sums.tokens {
        None if sums.requests > 0 => "unknown".into(),
        tokens => {
            let tokens = tokens.unwrap_or_default();
            compact_tokens(tokens.prompt() + tokens.output, TokenUnits::Decimal)
        }
    }
}

fn shade(window: &LimitWindow) -> ratatui::style::Color {
    match window.used_percent {
        90.0.. => theme::RED,
        75.0.. => theme::YELLOW,
        _ => theme::FG,
    }
}

fn reset(window: &LimitWindow) -> String {
    let read = since(window.read_at_ms);
    let Some(resets_at_ms) = window.resets_at_ms else {
        return format!("said {read}");
    };
    let left = (resets_at_ms - Utc::now().timestamp_millis()) / 1_000;
    let left = match u64::try_from(left) {
        Ok(left @ 60..) => format!("in {}", age(left)),
        _ => "in a moment".into(),
    };
    format!("resets {left}, said {read}")
}
