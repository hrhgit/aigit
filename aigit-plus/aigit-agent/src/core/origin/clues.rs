//! Literal names from added files, read from the recorded tree. The working
//! copy might already have been edited by the time the annotation is shown.
use super::{Kind, Origin};
use crate::core::caught_up_diff::heading;
use crate::core::place::Place;

pub(super) fn details(place: &Place, group: &Origin) -> Vec<String> {
    let mut sources = group
        .paths
        .iter()
        .filter(|(path, kind)| {
            **kind == Kind::Added
                && (path.ends_with(".rs") || path.ends_with(".md") || path.ends_with(".markdown"))
        })
        .peekable();
    if sources.peek().is_none() {
        return Vec::new();
    }
    let Some(repo) = gix::open(&place.root).ok() else {
        return Vec::new();
    };
    let Some(tree) = gix::ObjectId::from_hex(group.id.as_bytes())
        .ok()
        .and_then(|id| repo.find_commit(id).ok())
        .and_then(|commit| commit.tree().ok())
    else {
        return Vec::new();
    };
    let mut details = Vec::new();
    for (path, _) in sources {
        let Some(blob) = tree
            .lookup_entry_by_path(path)
            .ok()
            .flatten()
            .filter(|entry| entry.mode().is_blob())
            .and_then(|entry| repo.find_blob(entry.id()).ok())
        else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&blob.data) else {
            continue;
        };
        if path.ends_with(".rs") {
            let names = rust_tests(text);
            if !names.is_empty() {
                details.push(format!("{path} 中的测试名 {}", names.join("、")));
            }
        } else if let Some(title) = text.lines().find_map(heading) {
            details.push(format!("{path} 的文档标题“{title}”"));
        }
    }
    details
}

/// Only quote explicit test declarations. Helpers in the same module are
/// ordinary functions, and a name by itself says nothing about a test result.
fn rust_tests(source: &str) -> Vec<&str> {
    let mut tests = Vec::new();
    let mut annotated = false;
    for line in source.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with("#[") {
            annotated |= line == "#[test]";
            continue;
        }
        if annotated
            && let Some(decl) = line.strip_prefix("fn ")
            && let Some((name, _)) = decl.split_once('(')
            && !name.is_empty()
            && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        {
            tests.push(name);
        }
        annotated = false;
    }
    tests
}
