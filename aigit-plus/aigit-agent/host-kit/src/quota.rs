//! Read-only host queries. All timestamps are Unix seconds.
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
pub struct QuotaFrame {
    pub version: u32,
    pub id: String,
    pub model: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaState {
    Available,
    Exhausted,
    Unknown,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct QuotaWindow {
    pub duration_secs: u64,
    pub remaining_percent: Option<f64>,
    pub reset_at: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Quota {
    pub state: QuotaState,
    pub reset_at: Option<u64>,
    pub read_at: u64,
    pub source: String,
    pub reason: String,
    pub windows: Vec<QuotaWindow>,
    /// All eligible routes and applicable limits have been accounted for.
    pub complete: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", try_from = "TurnFields")]
pub enum TurnSelector {
    Turn(String),
    /// Start time in the local agent turns record. An ambiguous match is unknown.
    Start(u64),
}

// A flattened enum alone would silently take the first selector when both are supplied.
#[derive(Deserialize)]
struct TurnFields {
    turn: Option<String>,
    start: Option<u64>,
}

impl TryFrom<TurnFields> for TurnSelector {
    type Error = &'static str;

    fn try_from(fields: TurnFields) -> Result<Self, Self::Error> {
        match (fields.turn, fields.start) {
            (Some(id), None) if !id.trim().is_empty() => Ok(Self::Turn(id)),
            (None, Some(start)) => Ok(Self::Start(start)),
            _ => Err("请指定回合号或开始时间，两者选一"),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct StopReasonFrame {
    pub version: u32,
    pub id: String,
    pub session: String,
    #[serde(flatten)]
    pub selector: TurnSelector,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Quota,
    RateLimit,
    Network,
    Billing,
    Auth,
    Other,
    Unknown,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct TurnStop {
    pub reason: StopReason,
    pub reset_at: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stop_request_selects_exactly_one_turn() {
        let mut request = json!({"version":1,"id":"demo","session":"s1"});
        let read =
            |value: &serde_json::Value| serde_json::from_value::<StopReasonFrame>(value.clone());
        assert!(read(&request).is_err());
        request["start"] = json!(123);
        assert!(matches!(
            read(&request).unwrap().selector,
            TurnSelector::Start(123)
        ));
        request["turn"] = json!("t2");
        assert!(read(&request).is_err());
        request.as_object_mut().unwrap().remove("start");
        assert!(matches!(read(&request).unwrap().selector, TurnSelector::Turn(id) if id == "t2"));
    }
}
