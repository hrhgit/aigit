//! The latest things said and done in one saved session. Every bundled host
//! keeps one JSON record per line; an adapter only says what a record means.

use crate::launch::LaunchError;
use aigit_plugin_kit::aigit::SessionRoute;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

const TAIL: u64 = 8 * 1024 * 1024;
const TEXT_CHARS: usize = 2000;
const TOOL_CHARS: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Who {
    User,
    Agent,
    Tool,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Said {
    /// Unix seconds.
    pub at: Option<i64>,
    pub who: Who,
    pub text: String,
}

#[derive(Deserialize, Serialize)]
pub struct RecentFrame {
    pub version: u32,
    pub id: String,
    pub session: String,
    pub last: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<MarkerWindow>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MarkerWindow {
    /// Unix milliseconds, on the machine holding the transcript.
    pub after: i64,
    pub route: Option<SessionRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
}

impl MarkerWindow {
    pub fn covers(&self, at: Option<i64>) -> bool {
        at.is_some_and(|at| at > self.after)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerMatch {
    Found,
    Missing,
    Unknown,
}

/// Scan the original records, without the limits applied to display text.
/// Absence requires a complete read and a record beyond the requested boundary.
pub fn find_marker(
    input: impl Read,
    marker: &str,
    contains: impl Fn(&Value, &str) -> bool,
    covers_window: impl Fn(&Value) -> bool,
) -> Result<MarkerMatch, LaunchError> {
    let mut complete = true;
    let mut covered = false;
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line).map_err(unreadable)? != 0 {
        match serde_json::from_slice(&line) {
            Ok(Value::Object(fields)) => {
                let record = Value::Object(fields);
                if contains(&record, marker) {
                    return Ok(MarkerMatch::Found);
                }
                covered |= covers_window(&record);
            }
            _ => complete = false,
        }
        line.clear();
    }
    Ok(if complete && covered {
        MarkerMatch::Missing
    } else {
        MarkerMatch::Unknown
    })
}

pub fn has_marker(text: &Value, marker: &str) -> bool {
    text.as_str()
        .is_some_and(|text| text.lines().any(|line| line.trim() == marker))
}

impl Said {
    pub fn text(at: Option<i64>, who: Who, text: &str) -> Option<Self> {
        Self::clipped(at, who, text, TEXT_CHARS)
    }

    /// A tool call: its name and the start of its arguments.
    pub fn tool(at: Option<i64>, name: &str, args: &Value) -> Option<Self> {
        let args = args
            .as_str()
            .map_or_else(|| args.to_string(), str::to_owned);
        Self::clipped(at, Who::Tool, &format!("{name} {args}"), TOOL_CHARS)
    }

    fn clipped(at: Option<i64>, who: Who, text: &str, limit: usize) -> Option<Self> {
        let text = text.trim();
        let mut kept: String = text.chars().take(limit).collect();
        if kept.len() < text.len() {
            kept.push('…');
        }
        (!kept.is_empty()).then_some(Self {
            at,
            who,
            text: kept,
        })
    }
}

/// The last `last` messages and the last `last` tool calls, oldest first. They
/// are counted apart, so a long run of tool calls does not hide what was said.
/// Records that do not parse, such as one still being written, are skipped.
pub fn read(input: impl Read, last: usize, meaning: impl Fn(&Value) -> Vec<Said>) -> Vec<Said> {
    let mut kept: VecDeque<Said> = VecDeque::new();
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
        if let Ok(record) = serde_json::from_slice(&line) {
            for said in meaning(&record) {
                let same = |old: &Said| (old.who == Who::Tool) == (said.who == Who::Tool);
                if kept.iter().filter(|old| same(old)).count() >= last
                    && let Some(oldest) = kept.iter().position(same)
                {
                    kept.remove(oldest);
                }
                kept.push_back(said);
            }
        }
        line.clear();
    }
    kept.into()
}

/// The end of a long plain-text log. The first line may be cut; `read` skips it.
pub fn tail(mut file: File) -> io::Result<File> {
    let start = file.metadata()?.len().saturating_sub(TAIL);
    file.seek(SeekFrom::Start(start))?;
    Ok(file)
}

pub fn unknown_session(session: &str) -> LaunchError {
    LaunchError::new("session_not_found", format!("找不到会话 {session} 的记录"))
}

pub fn unreadable(error: io::Error) -> LaunchError {
    LaunchError::new("session_unreadable", format!("读不了会话记录：{error}"))
}

/// Seconds of a UTC time like `2026-12-28T13:37:15.766Z`.
pub fn seconds(value: &Value) -> Option<i64> {
    let text = value.as_str()?.strip_suffix('Z')?;
    let part = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (part(0..4)?, part(5..7)?, part(8..10)?);
    // Days from the civil calendar, counting years from March.
    let year = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days =
        365 * year + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + day_of_year
            - 719_468;
    Some(days * 86_400 + part(11..13)? * 3600 + part(14..16)? * 60 + part(17..19)?)
}

pub fn millis(value: &Value) -> Option<i64> {
    let fraction = value.as_str()?.strip_suffix('Z')?.get(19..)?;
    let mut out = seconds(value)? * 1000;
    if !fraction.is_empty() {
        let fraction = fraction.strip_prefix('.')?;
        if fraction.is_empty() || !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
            return None;
        }
        for (digit, place) in fraction.chars().zip([100, 10, 1]) {
            out += i64::from(digit.to_digit(10)?) * place;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_the_latest_entries_and_skips_broken_lines() {
        let log = "cut\"}\n\"a\"\n\"b\"\n\"c\"\n\"x1\"\n\"x2\"\n\"x3\"\n\"half";
        let said = read(log.as_bytes(), 2, |record| {
            let text = record.as_str().unwrap();
            let who = if text.starts_with('x') {
                Who::Tool
            } else {
                Who::Agent
            };
            Said::text(None, who, text).into_iter().collect()
        });
        let texts: Vec<_> = said.iter().map(|said| said.text.as_str()).collect();
        assert_eq!(texts, ["b", "c", "x2", "x3"]);
    }

    #[test]
    fn reads_utc_times() {
        let at = |text| seconds(&json!(text));
        assert_eq!(at("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(at("2026-12-28T13:37:15.766Z"), Some(1_798_465_035));
        assert_eq!(at("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        assert_eq!(at("later"), None);
        assert_eq!(millis(&json!("1970-01-01T00:00:05.78Z")), Some(5780));
        assert_eq!(millis(&json!("1970-01-01T00:00:05.789321Z")), Some(5789));
    }

    #[test]
    fn marker_search_requires_a_complete_window_for_absence() {
        let marker = "[aigit-message:a:1]";
        let scan = |log: &str| {
            find_marker(
                log.as_bytes(),
                marker,
                |record, marker| has_marker(&record["text"], marker),
                |record| record["type"] == "end",
            )
            .unwrap()
        };
        assert_eq!(
            scan("{\"text\":\"something else\"}\n"),
            MarkerMatch::Unknown
        );
        assert_eq!(scan("{\"type\":\"end\"}\n"), MarkerMatch::Missing);
        assert_eq!(scan("{\"type\":\"end\"}\n{"), MarkerMatch::Unknown);
        let text = format!("{}\n{marker}\nrest", "x".repeat(3000));
        let full = format!("{{\n{}\n", json!({"text":text}));
        assert_eq!(scan(&full), MarkerMatch::Found);
        let quoted = format!(
            "{}\n",
            json!({"type":"end","text":format!("look at {marker}")})
        );
        assert_eq!(scan(&quoted), MarkerMatch::Missing);
    }
}
