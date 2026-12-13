//! Center-wide shared context for cooperating agents.
//!
//! This is deliberately separate from per-directory `DirState`. It provides
//! a small, explicit fact store that any agent in the same center can read.
//! Hook delivery does not inject it automatically yet. The first experiment
//! is the stable command and storage boundary.

use super::place::Place;
use super::run::now;
use super::tell::failure;
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const CONTEXT_USAGE: &str = "用法：aigit agent context [--show] | --key <键> (--text <内容> | --clear) [--expect <该键的序号，0 表示不存在>]";

const FORMAT: u32 = 1;
const MAX_ENTRIES: usize = 64;
const MAX_KEY_BYTES: usize = 128;
const MAX_TEXT_BYTES: usize = 16 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct ContextFile {
    format: u32,
    next_seq: u64,
    entries: BTreeMap<String, SharedEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SharedEntry {
    seq: u64,
    updated: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<String>,
    text: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Show,
    Edit {
        key: String,
        /// None only for an explicit --clear.
        text: Option<String>,
        expect: Option<u64>,
    },
}

fn context_path(data: &Path) -> PathBuf {
    data.join("agent").join("shared-context.json")
}

fn lock_path(data: &Path) -> PathBuf {
    data.join("agent").join("shared-context.lock")
}

fn parse(args: &[String]) -> Result<Action, Value> {
    let mut show = false;
    let mut clear = false;
    let mut key = None;
    let mut text = None;
    let mut expect = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        match (name, inline) {
            ("--json", None) => {}
            ("--show", None) => show = true,
            ("--clear", None) => clear = true,
            ("--key" | "--text" | "--expect", _) => {
                let value = match inline {
                    Some(value) => value.to_string(),
                    None => iter
                        .next()
                        .cloned()
                        .ok_or_else(|| failure("usage", format!("{name} 后面要给值")))?,
                };
                match name {
                    "--key" if key.is_none() => key = Some(value),
                    "--text" if text.is_none() => text = Some(value),
                    "--expect" if expect.is_none() => {
                        expect = Some(
                            value
                                .parse::<u64>()
                                .map_err(|_| failure("usage", "--expect 后面要给非负整数"))?,
                        );
                    }
                    _ => return Err(failure("usage", format!("{name} 只能给一次"))),
                }
            }
            _ => return Err(failure("usage", CONTEXT_USAGE)),
        }
    }
    if !clear && key.is_none() && text.is_none() && expect.is_none() {
        return Ok(Action::Show);
    }
    let key = key.ok_or_else(|| failure("usage", CONTEXT_USAGE))?;
    if show || clear == text.is_some() {
        return Err(failure("usage", CONTEXT_USAGE));
    }
    validate_key(&key)?;
    if let Some(value) = &text {
        validate_text(value)?;
    }
    Ok(Action::Edit { key, text, expect })
}

fn validate_key(key: &str) -> Result<(), Value> {
    if key.trim().is_empty() || key.len() > MAX_KEY_BYTES {
        return Err(failure(
            "usage",
            format!("共享上下文键不能为空，且不能超过 {MAX_KEY_BYTES} 字节"),
        ));
    }
    if key.chars().any(|c| c.is_control()) {
        return Err(failure("usage", "共享上下文键不能包含控制字符"));
    }
    Ok(())
}

fn validate_text(text: &str) -> Result<(), Value> {
    if text.trim().is_empty() {
        return Err(failure("usage", "共享上下文内容不能为空"));
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(failure(
            "usage",
            format!("共享上下文内容不能超过 {MAX_TEXT_BYTES} 字节"),
        ));
    }
    Ok(())
}

fn author() -> Option<String> {
    std::env::var("AIGIT_AGENT")
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn read_file(path: &Path) -> Result<ContextFile, Value> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ContextFile {
                format: FORMAT,
                next_seq: 1,
                entries: BTreeMap::new(),
            });
        }
        Err(error) => {
            return Err(failure(
                "io",
                format!("没能读取共享上下文 {}：{error}", path.display()),
            ));
        }
    };
    let file: ContextFile = serde_json::from_slice(&bytes)
        .map_err(|error| failure("corrupt", format!("共享上下文格式损坏：{error}")))?;
    if file.format != FORMAT {
        return Err(failure(
            "corrupt",
            format!("共享上下文格式号不支持：{}", file.format),
        ));
    }
    let mut seen = BTreeSet::new();
    if file.next_seq == 0
        || file.entries.len() > MAX_ENTRIES
        || file.entries.iter().any(|(k, v)| {
            v.seq == 0
                || v.seq >= file.next_seq
                || !seen.insert(v.seq)
                || validate_key(k).is_err()
                || validate_text(&v.text).is_err()
        })
    {
        return Err(failure(
            "corrupt",
            "共享上下文的序号或条目无效，已保留原文件",
        ));
    }
    Ok(file)
}

fn write_file(path: &Path, file: &ContextFile) -> Result<(), Value> {
    let bytes = serde_json::to_vec(file)
        .map_err(|error| failure("state", format!("没能编码共享上下文：{error}")))?;
    fsutil::write_private_atomic(path, &bytes, true, true)
        .map_err(|error| failure("io", format!("没能保存共享上下文：{error}")))
}

fn show(file: &ContextFile, data: &Path) -> Value {
    json!({
        "ok": true,
        "scope": "center",
        "path": context_path(data),
        "seq": file.next_seq.saturating_sub(1),
        "entries": file.entries,
    })
}

fn mutate(data: &Path, action: Action) -> Result<Value, Value> {
    let path = context_path(data);
    let Action::Edit { key, text, expect } = action else {
        return Ok(show(&read_file(&path)?, data));
    };
    // One atomic file owns both the entries and their monotonically increasing
    // sequence. Check the requested *entry* after acquiring its writer lock.
    let _lock = fsutil::lock_exclusive_checked(&lock_path(data))
        .map_err(|error| failure("state", format!("没能锁住共享上下文：{error}")))?;
    let mut file = read_file(&path)?;
    let current = file.entries.get(&key);
    let actual = current.map_or(0, |entry| entry.seq);
    if let Some(expected) = expect
        && expected != actual
    {
        let mut error = failure("stale", "共享上下文已变，请重新读取该键后再决定是否修改");
        error["data"] = json!({"key": key, "expected": expected, "actual": actual});
        return Err(error);
    }
    if current.map(|entry| &entry.text) == text.as_ref() {
        return Ok(if text.is_some() {
            json!({"ok": true, "scope": "center", "key": key, "seq": actual})
        } else {
            json!({"ok": true, "scope": "center", "key": key, "cleared": false, "seq": null})
        });
    }
    if current.is_none() && file.entries.len() == MAX_ENTRIES {
        return Err(failure(
            "full",
            format!("共享上下文已满（{MAX_ENTRIES} 个键），请先清除不再需要的条目"),
        ));
    }
    let seq = file.next_seq;
    file.next_seq = seq
        .checked_add(1)
        .ok_or_else(|| failure("state", "共享上下文序号已用尽"))?;
    let mut result = json!({"ok": true, "scope": "center", "key": key, "seq": seq});
    if let Some(text) = text {
        file.entries.insert(
            key,
            SharedEntry {
                seq,
                updated: now(),
                author: author(),
                text,
            },
        );
    } else {
        file.entries.remove(&key);
        result["cleared"] = json!(true);
    }
    write_file(&path, &file)?;
    Ok(result)
}

pub fn command(cwd: &Path, args: &[String]) -> Value {
    let action = match parse(args) {
        Ok(action) => action,
        Err(error) => return error,
    };
    let Some(place) = Place::locate(cwd) else {
        return failure(
            "not_aigit",
            format!("{} 不是用着 aigit 的仓库里的工作目录", cwd.display()),
        );
    };
    mutate(&place.data(), action).unwrap_or_else(|error| error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn action(args: &[&str]) -> Result<Action, Value> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parse_show_and_mutations() {
        assert_eq!(action(&[]).unwrap(), Action::Show);
        assert_eq!(action(&["--show", "--json"]).unwrap(), Action::Show);
        assert_eq!(
            action(&["--key", "build", "--text=green", "--expect=0"]).unwrap(),
            Action::Edit {
                key: "build".into(),
                text: Some("green".into()),
                expect: Some(0)
            }
        );
        assert_eq!(
            action(&["--key=build", "--clear"]).unwrap(),
            Action::Edit {
                key: "build".into(),
                text: None,
                expect: None
            }
        );
    }

    #[test]
    fn parse_rejects_mixed_or_incomplete_actions() {
        for args in [
            &["--show", "--key", "x"][..],
            &["--key", "x"],
            &["--text", "x"],
            &["--expect=1"],
            &["--key=x", "--clear", "--expect=-1"],
            &["--key=x", "--text=y", "--clear"],
            &["--key=x", "--clear", "--key=y"],
            &["--key=x", "--clear", "--expect=0", "--expect=1"],
            &["--key=x", "--text= "],
            &["--key=\n", "--clear"],
        ] {
            assert_eq!(action(args).unwrap_err()["error"], "usage", "{args:?}");
        }
    }

    fn with_context(test: impl FnOnce(&Path)) {
        let data = std::env::temp_dir().join(format!(
            "aigit-agent-context-{}-{:016x}",
            std::process::id(),
            getrandom::u64().unwrap()
        ));
        fs::create_dir(&data).unwrap();
        test(&data);
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn compare_only_this_entry_and_never_reuse_sequences() {
        with_context(|data| {
            let run = |args: &[&str]| mutate(data, action(args).unwrap());
            let create = ["--key=a", "--text=one", "--expect=0"];
            assert_eq!(run(&create).unwrap()["seq"], 1);
            assert_eq!(run(&create).unwrap_err()["error"], "stale");
            assert_eq!(run(&["--key=b", "--text=two"]).unwrap()["seq"], 2);
            assert_eq!(
                run(&["--key=a", "--text=one", "--expect=1"]).unwrap()["seq"],
                1
            );
            let clear = ["--key=a", "--clear", "--expect", "1"];
            assert_eq!(run(&clear).unwrap()["seq"], 3);
            assert_eq!(run(&clear).unwrap_err()["data"]["actual"], 0);
            assert_eq!(run(&["--key=a", "--clear"]).unwrap()["cleared"], false);
            assert_eq!(run(&create).unwrap()["seq"], 4);
            assert_eq!(run(&clear).unwrap_err()["data"]["actual"], 4);
            assert_eq!(run(&[]).unwrap()["entries"]["a"]["text"], "one");
        });
    }

    #[test]
    fn full_store_preserves_entries_and_allows_replacement() {
        with_context(|data| {
            let run = |args: &[&str]| mutate(data, action(args).unwrap());
            for i in 0..MAX_ENTRIES {
                run(&[&format!("--key=k{i}"), "--text=x"]).unwrap();
            }
            let before = run(&[]).unwrap();
            let insert = ["--key=new", "--text=y"];
            assert_eq!(run(&insert).unwrap_err()["error"], "full");
            assert_eq!(run(&[]).unwrap(), before);
            run(&["--key=k0", "--text=y", "--expect=1"]).unwrap();
            run(&["--key=k1", "--clear"]).unwrap();
            run(&insert).unwrap();
            let shown = run(&[]).unwrap();
            assert_eq!(shown["entries"].as_object().unwrap().len(), MAX_ENTRIES);
            assert_eq!(shown["entries"]["k0"]["text"], "y");
        });
    }

    #[test]
    fn refuse_incomplete_or_invalid_sequence_state_without_overwriting() {
        with_context(|data| {
            let path = context_path(data);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            for file in [
                json!({"format":1,"next_seq":1}),
                json!({"format":1,"next_seq":1,"entries":{"a":{"text":"x","seq":1,"updated":0}}}),
                json!({"format":1,"next_seq":u64::MAX,"entries":{}}),
            ] {
                let bytes = serde_json::to_vec(&file).unwrap();
                fs::write(&path, &bytes).unwrap();
                let error = mutate(data, action(&["--key=x", "--text=y"]).unwrap()).unwrap_err();
                assert_eq!(
                    error["error"],
                    if file["next_seq"] == u64::MAX {
                        "state"
                    } else {
                        "corrupt"
                    }
                );
                assert_eq!(fs::read(&path).unwrap(), bytes);
            }
        });
    }
}
