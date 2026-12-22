//! Read the persisted session indexes exposed by the bundled host adapters.

use crate::{extension, hosts};
use aigit_plugin_kit::git::{Git, normalize_repo_path};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Query every bundled host. One unavailable host does not hide records from
/// the other hosts, while the structured error remains visible to callers.
pub fn command(cwd: &Path) -> Value {
    let roots = match Git::discover(cwd, false).and_then(|git| git.worktrees()) {
        Ok(worktrees) => worktrees
            .into_iter()
            .map(|worktree| normalize_repo_path(worktree.path))
            .collect::<Vec<_>>(),
        Err(error) => {
            return json!({"ok":false,"error":error.code,"message":error.message,"sessions":[],"errors":[]});
        }
    };
    let mut sessions = Vec::new();
    let mut errors = Vec::new();
    for id in hosts::names() {
        match extension::sessions(cwd, id) {
            Ok(reply) => {
                if let Some(items) = reply["sessions"].as_array() {
                    for item in items {
                        let Some(object) = item.as_object() else {
                            errors.push(json!({"agent": id, "error": "会话历史条目不是对象"}));
                            continue;
                        };
                        let Some(session) = object.get("session").and_then(Value::as_str) else {
                            errors.push(json!({"agent": id, "error": "会话历史缺少 session"}));
                            continue;
                        };
                        let Some(dir) = object.get("dir").and_then(Value::as_str) else {
                            errors.push(json!({"agent": id, "error": "会话历史缺少 dir"}));
                            continue;
                        };
                        if session.is_empty() || dir.is_empty() {
                            errors.push(
                                json!({"agent": id, "error": "会话历史的 session 或 dir 为空"}),
                            );
                            continue;
                        }
                        if in_worktree(Path::new(dir), &roots) {
                            sessions.push(json!({
                                "agent": id,
                                "session": session,
                                "dir": dir,
                                "title": item["title"].as_str(),
                                "updated_at": item["updated_at"].as_i64(),
                                "ended_at": item["ended_at"].as_i64(),
                                "archived": item["archived"].as_bool().unwrap_or(false),
                                "idle_since": item["idle_since"].as_i64(),
                            }));
                        }
                    }
                }
            }
            Err(error) => errors.push(json!({"agent": id, "error": error})),
        }
    }
    json!({"ok": true, "sessions": sessions, "errors": errors})
}

fn in_worktree(path: &Path, roots: &[PathBuf]) -> bool {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return false;
    }
    let path = normalize_repo_path(path.to_owned());
    roots.iter().any(|root| path.starts_with(root))
}
