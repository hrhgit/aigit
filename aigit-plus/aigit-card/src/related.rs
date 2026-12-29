use crate::card::{Card, Cards};
use serde::Serialize;

#[derive(Serialize)]
pub struct Related<'a> {
    id: &'a str,
    agent: Option<&'a str>,
    dir: &'a str,
    goal: Option<&'a str>,
    auto: bool,
    machine: Option<&'a str>,
    last: i64,
    why: &'static str,
    file: Option<&'a str>,
    text: Option<&'a str>,
    #[serde(skip)]
    headline: Option<&'a str>,
    #[serde(skip)]
    priority: u8,
}

fn line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Related<'_> {
    pub fn display(&self) -> String {
        let author = self
            .agent
            .map_or_else(|| format!("会话未知（{}）", self.dir), str::to_owned);
        let reason = match self.why {
            "files" => format!("文件重合 {}", self.file.unwrap_or_default()),
            "alters" => format!("约定变化 {}", self.text.unwrap_or_default()),
            _ => format!(
                "{} 的教训 {}",
                self.file.unwrap_or_default(),
                self.text.unwrap_or_default()
            ),
        };
        let where_ = self.machine.map_or_else(String::new, |id| {
            format!(" 在 {} 上", aigit_plugin_kit::short_id(id))
        });
        line(&format!(
            "{} {} {}{} · {}",
            self.id,
            author,
            if self.auto { "自动 " } else { "" },
            self.headline.unwrap_or("原话未知"),
            format_args!("{reason}{where_}")
        ))
    }
}

fn overlap<'a>(a: &str, b: &'a str) -> Option<&'a str> {
    (a == b || a.ends_with('/') && b.starts_with(a) || b.ends_with('/') && a.starts_with(b))
        .then_some(b)
}

fn module(path: &str) -> (&str, Option<&str>) {
    let mut parts = path.trim_end_matches('/').split('/');
    (parts.next().unwrap_or_default(), parts.next())
}

fn relation<'a>(current: &Card, other: &'a Card) -> Option<Related<'a>> {
    if other.id == current.id && other.machine == current.machine || other.away() {
        return None;
    }
    let mut row = Related {
        id: &other.id,
        agent: other.agent.as_deref(),
        dir: &other.dir,
        goal: other.plan.goal.as_deref(),
        headline: other.plan.headline(),
        auto: other.auto,
        machine: other.machine.as_deref(),
        last: other.last,
        why: "files",
        file: None,
        text: None,
        priority: 0,
    };
    if other.active() {
        if !other.fresh()
            || (other.machine.is_none()
                && current.machine.is_none()
                && (other.owns(current.agent.as_deref(), &current.dir)
                    || current.owns(other.agent.as_deref(), &other.dir)))
        {
            return None;
        }
        for a in current.paths() {
            if let Some(file) = other.paths().find_map(|b| overlap(a, b)) {
                row.file = Some(file);
                return Some(row);
            }
        }
        row.text = Some(
            other
                .plan
                .alters
                .first()
                .or_else(|| other.plan.tests.first())?,
        );
        row.why = "alters";
        row.priority = if current
            .paths()
            .any(|a| other.paths().any(|b| module(a) == module(b)))
        {
            1
        } else {
            3
        };
    } else {
        row.text = Some(other.lessons.first()?);
        row.why = "lesson";
        row.priority = 2;
        row.file = Some(
            current
                .paths()
                .find_map(|a| other.actual.iter().find_map(|b| overlap(a, b)))?,
        );
    }
    Some(row)
}

pub fn related(cards: &Cards, index: usize, all: bool) -> (Vec<Related<'_>>, usize) {
    let mut rows = cards
        .items
        .iter()
        .filter_map(|other| {
            relation(&cards.items[index], other).map(|row| (row, other.end.unwrap_or(other.start)))
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|(row, time)| (row.priority, std::cmp::Reverse(*time)));
    let total = rows.len();
    let visible = rows
        .into_iter()
        .map(|(row, _)| row)
        .filter(|row| all || row.priority < 3)
        .take(if all { usize::MAX } else { 3 })
        .collect::<Vec<_>>();
    let more = total - visible.len();
    (visible, more)
}

pub fn opening(cards: &Cards, index: usize, since: i64) -> String {
    let card = &cards.items[index];
    let mut text = format!(
        "当前任务卡 {}：{}。接着做不用管它，换了一件事就写新卡，做完写一句结果：`aigit card done --result …`。",
        card.id,
        line(card.plan.goal.as_deref().unwrap_or_default())
    );
    if let Some(row) = cards
        .items
        .iter()
        .filter(|other| other.start > since && other.active())
        .filter_map(|other| relation(card, other))
        .find(|row| row.why == "files")
    {
        text.push('\n');
        text.push_str(&row.display());
    }
    text
}
