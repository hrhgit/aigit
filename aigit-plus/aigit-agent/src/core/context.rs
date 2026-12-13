//! Center-wide shared context for cooperating agents.
//!
//! This is deliberately separate from per-directory `DirState`. It provides
//! a small, explicit fact store that any agent in the same center can read.
//! Hook delivery does not inject it automatically yet. The first experiment
//! is the stable command and storage boundary.

use super::place::Place;
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const FORMAT: u32 = 1;
const MAX_ENTRIES: usize = 64;
const MAX_KEY_BYTES: usize = 128;
const MAX_TEXT_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct ContextFile {
    format: u32,
    next_seq: u64,
    entries: BTreeMap<String, SharedEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct SharedEntry {
    seq: u64,
    updated: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<String>,
    text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Show,
    Set { key: String, text: String },
    Clear { key: String },
}

fn context_path(data: &Path) -> PathBuf {
    data.join("agent").join("shared-context.json")
}

fn lock_path(data: &Path) -> PathBuf {
    data.join("agent").join("shared-context.lock")
}

fn failure(code: &'static str, message: impl Into<String>) -> Value {
    aigit_plugin_kit::Error::new(code, message).to_json()
}

fn parse(args: &[String]) -> Result<Action, Value> {
    let mut show = false;
    let mut clear = false;
    let mut key = None;
    let mut text = None;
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
            ("--key" | "--text", _) => {
                let value = match inline {
                    Some(value) => value.to_string(),
                    None => iter
                        .next()
                        .cloned()
                        .ok_or_else(|| failure("usage", format!("{name} 后面要给值")))?,
                };
                if name == "--key" {
                    key = Some(value);
                } else {
                    text = Some(value);
                }
            }
            _ => {
                return Err(failure(
                    "usage",
                    "用法：aigit agent context [--show] | --key <键> --text <内容> | --key <键> --clear",
                ));
            }
        }
    }
    if show && (clear || key.is_some() || text.is_some()) {
        return Err(failure("usage", "--show 不能和写入参数一起用"));
    }
    match (show, clear, key, text) {
        (true, false, None, None) | (false, false, None, None) => Ok(Action::Show),
        (false, true, Some(key), None) => Ok(Action::Clear { key }),
        (false, false, Some(key), Some(text)) => Ok(Action::Set { key, text }),
        _ => Err(failure(
            "usage",
            "设置要同时给 --key 和 --text，清除要给 --key --clear",
        )),
    }
}

fn validate_key(key: &str) -> Result<(), Value> {
    if key.trim().is_empty() || key.as_bytes().len() > MAX_KEY_BYTES {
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
    if text.as_bytes().len() > MAX_TEXT_BYTES {
        return Err(failure(
            "usage",
            format!("共享上下文内容不能超过 {MAX_TEXT_BYTES} 字节"),
        ));
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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
                ..ContextFile::default()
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
    if action == Action::Show {
        return Ok(show(&read_file(&path)?, data));
    }
    let lock = fsutil::lock_exclusive(&lock_path(data))
        .map_err(|error| failure("state", format!("没能锁住共享上下文：{error}")))?;
    let mut file = read_file(&path)?;
    let result = match action {
        Action::Set { key, text } => {
            validate_key(&key)?;
            validate_text(&text)?;
            let seq = file.next_seq.max(1);
            file.next_seq = seq.saturating_add(1);
            file.entries.insert(
                key.clone(),
                SharedEntry {
                    seq,
                    updated: now(),
                    author: author(),
                    text,
                },
            );
            while file.entries.len() > MAX_ENTRIES {
                let victim = file
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.seq)
                    .map(|(key, _)| key.clone());
                if let Some(victim) = victim {
                    file.entries.remove(&victim);
                } else {
                    break;
                }
            }
            json!({"ok": true, "scope": "center", "key": key, "seq": seq})
        }
        Action::Clear { key } => {
            validate_key(&key)?;
            let cleared = file.entries.remove(&key).is_some();
            let seq = if cleared {
                let seq = file.next_seq.max(1);
                file.next_seq = seq.saturating_add(1);
                Some(seq)
            } else {
                None
            };
            json!({"ok": true, "scope": "center", "key": key, "cleared": cleared, "seq": seq})
        }
        Action::Show => unreachable!("handled before taking the lock"),
    };
    write_file(&path, &file)?;
    drop(lock);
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

    #[test]
    fn parse_show_and_mutations() {
        assert_eq!(parse(&[]).unwrap(), Action::Show);
        assert_eq!(parse(&["--show".into()]).unwrap(), Action::Show);
        assert_eq!(
            parse(&[
                "--key".into(),
                "build".into(),
                "--text".into(),
                "green".into()
            ])
            .unwrap(),
            Action::Set {
                key: "build".into(),
                text: "green".into()
            }
        );
        assert_eq!(
            parse(&["--key=build".into(), "--clear".into()]).unwrap(),
            Action::Clear {
                key: "build".into()
            }
        );
    }

    #[test]
    fn parse_rejects_mixed_or_incomplete_actions() {
        assert!(parse(&["--show".into(), "--key".into(), "x".into()]).is_err());
        assert!(parse(&["--key".into(), "x".into()]).is_err());
        assert!(parse(&["--text".into(), "x".into()]).is_err());
    }

    #[test]
    fn mutation_replaces_and_bounds_entries() {
        let root =
            std::env::temp_dir().join(format!("aigit-agent-shared-context-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let data = root.join("data");
        let first = mutate(
            &data,
            Action::Set {
                key: "build".into(),
                text: "green".into(),
            },
        )
        .unwrap();
        assert_eq!(first["seq"], 1);
        let second = mutate(
            &data,
            Action::Set {
                key: "build".into(),
                text: "yellow".into(),
            },
        )
        .unwrap();
        assert_eq!(second["seq"], 2);
        for i in 0..MAX_ENTRIES {
            mutate(
                &data,
                Action::Set {
                    key: format!("k{i}"),
                    text: "x".into(),
                },
            )
            .unwrap();
        }
        let shown = mutate(&data, Action::Show).unwrap();
        assert_eq!(shown["entries"].as_object().unwrap().len(), MAX_ENTRIES);
        assert!(!shown["entries"].as_object().unwrap().contains_key("build"));
        let _ = fs::remove_dir_all(root);
    }
}
