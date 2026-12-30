//! Which commands ended, from the thread's rollout file. Codex sends the late
//! `PostToolUse` of a backgrounded command only when the model polls it, but
//! records every command's end as it happens.

use serde::Deserialize;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const CHUNK: u64 = 64 * 1024;

#[derive(Deserialize)]
struct Record {
    payload: Payload,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: String,
    item: Item,
    completed_at_ms: Option<u64>,
}

#[derive(Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
}

/// The calls among `ids` whose end is recorded in `path`. Reads backwards and
/// stops once all are found or at an item that ended before `since`.
pub(super) fn among(path: &Path, ids: &[String], since: u64) -> Vec<String> {
    let since_ms = since.saturating_mul(1000);
    let mut ended: Vec<String> = Vec::new();
    // What was read before a failure still holds. The rest stays unknown.
    let _ = lines_from_end(path, |line| {
        let Some(payload) = completed_item(line) else {
            return true;
        };
        if payload.completed_at_ms.is_some_and(|at| at < since_ms) {
            return false;
        }
        if payload.item.kind == "CommandExecution"
            && let Some(id) = payload.item.id
            && ids.contains(&id)
            && !ended.contains(&id)
        {
            ended.push(id);
        }
        ended.len() < ids.len()
    });
    ended
}

fn completed_item(line: &[u8]) -> Option<Payload> {
    const MARK: &[u8] = b"\"item_completed\"";
    if !line.windows(MARK.len()).any(|part| part == MARK) {
        return None;
    }
    let payload = serde_json::from_slice::<Record>(line).ok()?.payload;
    (payload.kind == "item_completed").then_some(payload)
}

/// Visit the lines of a regular file from the last to the first until `visit`
/// returns false. The chunk doubles while one line is longer than it.
pub(super) fn lines_from_end(path: &Path, mut visit: impl FnMut(&[u8]) -> bool) -> io::Result<()> {
    // Opening a FIFO or socket can block.
    if !fs::metadata(path)?.is_file() {
        return Ok(());
    }
    let mut file = File::open(path)?;
    let mut start = file.metadata()?.len();
    let mut chunk = CHUNK;
    let mut tail = Vec::new();
    while start > 0 {
        let size = chunk.min(start);
        start -= size;
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::with_capacity(size as usize + tail.len());
        file.by_ref().take(size).read_to_end(&mut bytes)?;
        let first = bytes.iter().position(|b| *b == b'\n');
        bytes.append(&mut tail);
        let whole = match first {
            _ if start == 0 => 0,
            Some(newline) => newline + 1,
            None => {
                chunk = chunk.saturating_mul(2);
                tail = bytes;
                continue;
            }
        };
        for line in bytes[whole..].rsplit(|b| *b == b'\n') {
            if !line.is_empty() && !visit(line) {
                return Ok(());
            }
        }
        bytes.truncate(whole);
        tail = bytes;
        chunk = CHUNK;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(kind: &str, id: &str, at_ms: u64, output: &str) -> String {
        json!({"type":"event_msg","payload":{"type":"item_completed","item":{
            "type":kind,"id":id,"status":"completed","aggregated_output":output},
            "completed_at_ms":at_ms}})
        .to_string()
    }

    fn found(lines: &[String], ids: &[&str], since: u64) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rollout.jsonl");
        fs::write(&path, lines.join("\n")).unwrap();
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        let mut ended = among(&path, &ids, since);
        ended.sort();
        ended
    }

    #[test]
    fn finds_ends_across_chunks_and_long_lines() {
        let long = "x".repeat(CHUNK as usize * 5);
        let lines = [
            item("CommandExecution", "a", 10_000, ""),
            item("CommandExecution", "b", 11_000, &long),
            item("Reasoning", "c", 12_000, ""),
            json!({"type":"response_item","payload":{"type":"message","text":long}}).to_string(),
            json!({"type":"response_item","payload":{"type":"message","text":
                item("CommandExecution", "d", 12_500, "")}})
            .to_string(),
            item("CommandExecution", "e", 13_000, ""),
            r#"{"type":"event_msg","payload":{"type":"item_completed","item":{"ty"#.into(),
        ];
        assert_eq!(
            found(&lines, &["a", "b", "c", "d", "e", "f"], 10),
            ["a", "b", "e"]
        );
    }

    #[test]
    fn stops_at_items_that_ended_before_the_oldest_call_started() {
        let lines = [
            item("CommandExecution", "a", 9_000, ""),
            item("Reasoning", "r", 9_999, ""),
            item("CommandExecution", "b", 10_000, ""),
        ];
        assert_eq!(found(&lines, &["a", "b"], 10), ["b"]);
    }

    #[test]
    fn a_missing_file_tells_nothing() {
        assert!(among(Path::new("/nonexistent/rollout"), &["a".into()], 0).is_empty());
    }
}
