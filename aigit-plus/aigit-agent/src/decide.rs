//! Between the adapters and the core.
//!
//! Two switches for the adapters' tests:
//! - `AIGIT_AGENT_LOG` names a file: each event is appended to it as one
//!   JSON line.
//! - `AIGIT_AGENT_REPLY` holds a `Reply` as JSON: it is the reply to every
//!   event instead of the core's, so a test can check how the adapter
//!   renders it.

use crate::contract::{HookEvent, HookInput, HookResolvers, Host, HostHookResolvers, Reply};
use std::io::Write;
use std::path::Path;

pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    if let Some(path) = std::env::var_os("AIGIT_AGENT_LOG") {
        append_log(Path::new(&path), event);
    }
    if let Some(reply) = override_reply() {
        return reply;
    }
    let input = host.normalize(event);
    let resolvers = HostHookResolvers::new(host, event);
    crate::core::decide_input(&input, &resolvers)
}

/// Decision entry point taking normalized [`HookInput`] and optional lazy
/// [`HookResolvers`] directly (without requiring a native [`Host`]).
pub fn decide_input(input: &HookInput, resolvers: &dyn HookResolvers) -> Reply {
    if let Some(path) = std::env::var_os("AIGIT_AGENT_LOG") {
        append_log(Path::new(&path), &input.event);
    }
    if let Some(reply) = override_reply() {
        return reply;
    }
    crate::core::decide_input(input, resolvers)
}

fn override_reply() -> Option<Reply> {
    std::env::var("AIGIT_AGENT_REPLY")
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
}

fn write_event_line(writer: &mut impl Write, event: &HookEvent) -> std::io::Result<()> {
    let mut line = serde_json::to_string(event)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    writer.write_all(line.as_bytes())
}

fn append_log(path: &Path, event: &HookEvent) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = write_event_line(&mut file, event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::Moment;
    use serde_json::json;
    use std::collections::BTreeSet;
    use std::fs;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn sample_event(tag: &str, pad_len: usize) -> HookEvent {
        HookEvent {
            host: "claude".into(),
            moment: Moment::AfterTool,
            hook_name: "PostToolUse".into(),
            session: Some(tag.into()),
            subagent: None,
            cwd: None,
            tool: None,
            turn_end: None,
            raw: json!({"tag": tag, "pad": "x".repeat(pad_len)}),
        }
    }

    #[test]
    fn write_event_line_uses_a_single_write_with_trailing_newline() {
        struct CountingWriter {
            writes: Vec<Vec<u8>>,
        }
        impl Write for CountingWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.writes.push(buf.to_vec());
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut w = CountingWriter { writes: Vec::new() };
        write_event_line(&mut w, &sample_event("single", 128)).unwrap();
        assert_eq!(w.writes.len(), 1, "must write whole JSON line in one call");
        assert!(w.writes[0].ends_with(b"\n"));
        let line = std::str::from_utf8(&w.writes[0]).unwrap();
        assert_eq!(line.matches('\n').count(), 1);
        let parsed: HookEvent = serde_json::from_str(line.trim_end_matches('\n')).unwrap();
        assert_eq!(parsed.session.as_deref(), Some("single"));
    }

    #[test]
    fn concurrent_append_log_produces_only_complete_json_lines() {
        let dir = std::env::temp_dir().join(format!("aigit-agent-log-conc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log_path = Arc::new(dir.join("hooks.jsonl"));

        let threads = 16usize;
        let per_thread = 80usize;
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::with_capacity(threads);
        for t in 0..threads {
            let log_path = Arc::clone(&log_path);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                for i in 0..per_thread {
                    let tag = format!("t{t}-i{i}");
                    let pad = ((t + i) % 8) * 512 + 64;
                    append_log(&log_path, &sample_event(&tag, pad));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let content = fs::read_to_string(&*log_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), threads * per_thread);
        let mut seen = BTreeSet::new();
        for (idx, line) in lines.iter().enumerate() {
            assert!(!line.is_empty(), "unexpected empty line at {idx}");
            let parsed: HookEvent = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("corrupt JSON line {idx}: {e}\nline={line}"));
            let tag = parsed.session.expect("session tag");
            assert!(seen.insert(tag.clone()), "duplicate tag {tag}");
        }
        assert_eq!(seen.len(), threads * per_thread);

        let _ = fs::remove_dir_all(&dir);
    }
}
