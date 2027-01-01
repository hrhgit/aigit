//! 按改动、文件和处理方式归并当前问题，交给 aigit-fix。
use crate::aigit::OpenChange;
use crate::check::should_tell;
use crate::peer::{collect_dirs, hit_main_label, hit_peer_label};
use crate::state::{Hit, State};
use crate::{names, signature, unique};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const TODO_PREFIX: &str = "aigit-crosscheck:todo:";
const NOTE_PREFIX: &str = "aigit-crosscheck:note:";
const TODO_FALLBACK_KEY: &str = "aigit-crosscheck:todo";

pub fn todo_key(path: &str) -> String {
    if path.is_empty() {
        TODO_FALLBACK_KEY.to_string()
    } else {
        format!("{TODO_PREFIX}{path}")
    }
}

pub fn note_key(path: &str) -> String {
    format!("{NOTE_PREFIX}{path}")
}

/// 给正在干活的 agent 看的一句话（指明对方目录名与改动短号，或主干提交短号）。
pub fn describe_for_agent(h: &Hit, all_dirs: &[&str]) -> String {
    if h.kind == "unique" {
        unique::describe_for_agent(h, all_dirs)
    } else if h.kind == "signature" {
        signature::describe_for_agent(h, all_dirs)
    } else {
        names::describe_for_agent(h, all_dirs)
    }
}

pub fn issues(st: &State, changes: &[OpenChange]) -> Vec<Value> {
    let mut items = Vec::new();
    let all_dirs = collect_dirs(&st.hits, changes);
    for c in changes {
        let mut groups: BTreeMap<(String, bool), (BTreeSet<String>, Vec<String>)> = BTreeMap::new();
        for h in st
            .hits
            .iter()
            .filter(|h| h.active && h.change == c.id && should_tell(h))
        {
            if !h.other_landed && h.at.file.is_empty() {
                continue;
            }
            let entry = groups
                .entry((h.at.file.clone(), h.other_landed))
                .or_default();
            if h.other_landed {
                if h.other_commit.is_some() {
                    entry.0.insert(hit_main_label(h));
                }
            } else {
                entry.0.insert(hit_peer_label(h, &all_dirs));
            }
            entry.1.push(describe_for_agent(h, &all_dirs));
        }
        for (file, notes) in signature::widen_notes_for_agent(&st.hits, &c.id, &all_dirs) {
            if !file.is_empty() {
                let entry = groups.entry((file, false)).or_default();
                for (labels, line) in notes {
                    entry.0.extend(labels);
                    entry.1.push(line);
                }
            }
        }
        if groups.is_empty() {
            continue;
        }
        for ((path, todo), (sources, lines)) in groups {
            let key = if todo {
                todo_key(&path)
            } else {
                note_key(&path)
            };
            let head = group_header(todo, &sources);
            let mut text = head;
            for line in lines {
                text.push_str("\n- ");
                text.push_str(&line);
            }
            items.push(json!({
                "key":key, "about":{"change":c.id}, "version":c.commit,
                "need":if todo {"act"} else {"know"}, "text":text,
                "paths":if path.is_empty(){vec![]} else {vec![path]}
            }));
        }
    }
    items
}

fn group_header(todo: bool, sources: &BTreeSet<String>) -> String {
    if todo {
        if sources.len() == 1
            && let Some(only) = sources.iter().next()
        {
            return format!("aigit-crosscheck：{only} 和这个文件有关，需要一并处理：");
        }
        return "aigit-crosscheck：主干 `aigit/main` 的新内容和这个文件有关，需要一并处理："
            .to_string();
    }
    if sources.is_empty() {
        return "aigit-crosscheck：另一个并行工作目录的修改和这个文件有关：".to_string();
    }
    let joined: Vec<&str> = sources.iter().map(String::as_str).collect();
    format!(
        "aigit-crosscheck：{}的修改和这个文件有关：",
        joined.join("、")
    )
}
