//! Shared work-directory input/output types (`Describe`, `Outcome`, queue-state
//! predicates, and JSON value helpers).
use super::WorkDir;
use aigit_core::error::{Result, err};
use aigit_core::names;
use serde_json::Value;
use std::collections::BTreeMap;

/// Every read-time queue entry state that has not ended.
pub const IN_LINE: &[&str] = &["queued", "waiting"];

/// Whether read-time queue entry `state` is still active (`queued` or `waiting`).
pub fn is_in_line(state: &str) -> bool {
    IN_LINE.contains(&state)
}

/// Explicit `--title` / `--label` flags passed to the current command.
/// Parsed at the command entry and applied only when a version is actually
/// recorded, so rejected or clean commands never mutate `aigit-work.json`.
#[derive(Default, Clone)]
pub struct Describe {
    /// `Some(Some(t))`: explicit non-empty title; `Some(None)`: explicit
    /// `--title ""` (clear title back to default); `None`: unchanged.
    pub title: Option<Option<String>>,
    pub labels: BTreeMap<String, String>,
    /// Attribution policy, not a request to change metadata.
    pub agent_on_change: bool,
    /// Backfill versions deliberately omit the current hook identity.
    pub suppress_agent: bool,
}

impl Describe {
    pub fn parse(title: Option<&str>, labels: &[String]) -> Result<Self> {
        let mut out = Self {
            title: title.map(|t| {
                let t = clean(t);
                (!t.is_empty()).then_some(t)
            }),
            ..Self::default()
        };
        for label in labels {
            // Kept as written. It becomes one line of a commit message, so it has to be one line.
            let Some((k, v)) = names::parse_label(label) else {
                let shown = label.escape_debug();
                return err("usage", format!("标签要写成一行 键=值，键不能空：{shown}"));
            };
            out.labels.insert(k.to_string(), v.to_string());
        }
        Ok(out)
    }

    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.labels.is_empty()
    }

    pub(crate) fn backfill() -> Self {
        Self {
            labels: BTreeMap::from([("recorded-by".to_string(), "backfill".to_string())]),
            suppress_agent: true,
            ..Self::default()
        }
    }

    pub(super) fn apply_to(
        &self,
        title: &mut Option<String>,
        labels: &mut BTreeMap<String, String>,
    ) {
        if let Some(t) = &self.title {
            *title = t.clone();
        }
        for (k, v) in &self.labels {
            labels.insert(k.clone(), v.clone());
        }
    }
}

/// What one run did, for the report.
#[derive(Default)]
pub struct Outcome {
    pub merged: bool,
    pub published: Option<String>,
    /// Fresh status-like change object returned by `op: "publish"` so
    /// `ReportMode::Publish` avoids a duplicate `op: "changes"` read.
    pub(super) published_item: Option<Value>,
    /// Paths that conflict; nothing was changed because of them (JSON `"pending"`).
    pub conflicts: Vec<String>,
    pub closed: Option<(String, String)>,
}

impl Outcome {
    pub(super) fn from_workdir(wd: &mut WorkDir) -> Self {
        Self {
            closed: wd.closed_change.take(),
            ..Self::default()
        }
    }
}

/// The items of a JSON array; none when it is not one.
pub(crate) fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

pub(crate) fn strings(v: &Value) -> Vec<String> {
    items(v)
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

pub(super) fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// A title is one line. Nothing else is done to what the author wrote.
pub fn clean(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::Describe;
    use std::collections::BTreeMap;

    #[test]
    fn only_queued_and_waiting_are_in_line() {
        assert_eq!(super::IN_LINE, &["queued", "waiting"]);
        assert!(!super::is_in_line("running"));
    }

    #[test]
    fn describe_parse_normalizes_empty_title_and_applies_cleanly() {
        let empty = Describe::parse(None, &[]).unwrap();
        assert!(empty.is_empty());

        let cleared = Describe::parse(Some("   \nsecond line"), &[]).unwrap();
        assert!(!cleared.is_empty());
        assert_eq!(cleared.title, Some(None));
        let mut title = Some("old".to_string());
        let mut labels = BTreeMap::from([("k".to_string(), "v".to_string())]);
        cleared.apply_to(&mut title, &mut labels);
        assert_eq!(title, None);
        assert_eq!(labels.get("k").map(String::as_str), Some("v"));

        let set = Describe::parse(Some("new\nignored"), &["a=1".to_string()]).unwrap();
        assert_eq!(set.title, Some(Some("new".to_string())));
        set.apply_to(&mut title, &mut labels);
        assert_eq!(title.as_deref(), Some("new"));
        assert_eq!(labels.get("a").map(String::as_str), Some("1"));

        assert!(Describe::parse(None, &["=bad".to_string()]).is_err());
    }
}
