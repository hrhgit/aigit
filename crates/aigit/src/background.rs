//! What the runners started in the background (`queue run`, `plugin run`) say.
//!
//! Their output is `queue.log` and `plugin.log` in the data directory: one JSON
//! row a line, in the format the plugins' own logs use (`docs/plugins/logs.md`),
//! so `aigit logs` reads all of them. A run that found nothing to do leaves no
//! row. In the foreground everything is said as plain text, as always.

use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static ON: AtomicBool = AtomicBool::new(false);

pub(crate) fn enter() {
    ON.store(true, Ordering::Relaxed);
}

pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub(crate) fn row(level: &str, program: &str, code: &str, text: &str) -> String {
    let time_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    json!({
        "time_ms": time_ms, "level": level, "program": program,
        "code": code, "text": text, "pid": std::process::id(),
    })
    .to_string()
}

/// Leave a row when this is a background run, and say nothing otherwise.
pub(crate) fn note(level: &str, program: &str, code: &str, text: &str) {
    if on() && !text.trim().is_empty() {
        eprintln!("{}", row(level, program, code, text.trim()));
    }
}

/// Use through [`complain!`].
pub(crate) fn complain(text: &str) {
    if on() {
        let text = text.strip_prefix("aigit: ").unwrap_or(text);
        note("warn", "aigit", "aigit", text);
    } else {
        eprintln!("{text}");
    }
}

/// A problem that does not stop the command: standard error, or a row.
macro_rules! complain {
    ($($arg:tt)+) => { $crate::background::complain(&format!($($arg)+)) };
}

pub(crate) mod wake;

/// The row for what a finished run did. `None` when there was nothing to do.
pub(crate) fn summary(value: &Value, text: &str) -> Option<String> {
    let told = value["told"].as_object().into_iter().flatten();
    let did = value["processed"].as_u64().unwrap_or(0) > 0
        || value["brought"]
            .as_array()
            .is_some_and(|dirs| !dirs.is_empty())
        || told.into_iter().any(|(_, n)| n.as_u64().unwrap_or(0) > 0);
    let code = match (did, value["running"] == true) {
        (true, _) => "done",
        (false, true) => "busy",
        (false, false) => return None,
    };
    Some(row("info", "aigit", code, text))
}

#[cfg(test)]
mod tests {
    use super::summary;
    use serde_json::{Value, json};

    #[test]
    fn a_run_with_nothing_to_do_leaves_no_row() {
        let code = |value: Value| {
            summary(&value, "说明").map(|row| {
                let row: Value = serde_json::from_str(&row).unwrap();
                assert_eq!(
                    (&row["program"], &row["text"]),
                    (&json!("aigit"), &json!("说明"))
                );
                assert!(row["time_ms"].as_u64().unwrap() > 0);
                row["code"].as_str().unwrap().to_owned()
            })
        };
        let idle = json!({"running": false, "processed": 0, "brought": []});
        assert_eq!(code(idle), None);
        assert_eq!(
            code(json!({"running": false, "told": {"aigit-a": 0}})),
            None
        );
        let busy = json!({"running": true, "told": {}});
        assert_eq!(code(busy).as_deref(), Some("busy"));
        let told = json!({"running": true, "told": {"aigit-a": 3}});
        assert_eq!(code(told).as_deref(), Some("done"));
        let brought = json!({"running": false, "processed": 0, "brought": ["/w"]});
        assert_eq!(code(brought).as_deref(), Some("done"));
    }
}
