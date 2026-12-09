//! 经 `aigit agent tell` 按 `(文件, todo)` 拆分键向工作目录交话与撤话：
//! - `aigit-crosscheck:todo:<path>`：另一方已在主干，需一并处理的 `--todo`；
//! - `aigit-crosscheck:note:<path>`：另一并行工作目录未落地时的附注；
//! - 发外部 `tell` 之前先把拟通知的 `(dir, key)` 持久化，避免中途崩溃残留孤儿 `--todo`；
//! - 损坏恢复时主动查 `aigit agent status` 与 `aigit dirs` 清掉无活跃命中的残留键。

use crate::aigit::{self, OpenChange};
use crate::check::should_tell;
use crate::git::Repo;
use crate::peer::{collect_dirs, hit_main_label, hit_peer_label};
use crate::state::{self, HeldNotice, Hit, State};
use crate::{Result, names, signature, unique};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

/// 过渡兼容旧单键；升级后对残留目录发一次 `--clear`。
/// 删除条件：所有部署迁移到按 `(文件, todo)` 分键并至少跑过一次 `check`/`uninstall` 后可删除。
pub const LEGACY_KEY: &str = "aigit-crosscheck";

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

/// 从键里取回对应的文件路径；旧单键返回 `None`。
fn key_file(key: &str) -> Option<&str> {
    if let Some(p) = key.strip_prefix(TODO_PREFIX) {
        Some(p)
    } else if let Some(p) = key.strip_prefix(NOTE_PREFIX) {
        Some(p)
    } else if key == TODO_FALLBACK_KEY {
        Some("")
    } else {
        None
    }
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

struct SendItem {
    change: String,
    dir: String,
    key: String,
    todo: bool,
    path: String,
    text: String,
    version: String,
}

/// 同步全部工作目录的提醒：发新话、撤旧话、记录未送出的 `held`。
pub fn sync(
    repo: &Repo,
    st: &mut State,
    changes: &[OpenChange],
    quarantined: bool,
    tell_enabled: bool,
) -> Result<()> {
    if !tell_enabled {
        st.held.clear();
        clear_all_told(repo, st, quarantined);
        return Ok(());
    }
    let prev_held: HashMap<(String, String, String), i64> = st
        .held
        .iter()
        .map(|h| ((h.change.clone(), h.key.clone(), h.reason.clone()), h.since))
        .collect();
    let now = crate::now();
    let (to_send, mut next_held) = build_desired(st, changes, &prev_held, now);

    let prev_told = st.told_keys.clone();
    let prev_legacy = st.told.clone();
    // 崩溃安全：调外部 `agent tell` 前先把拟通知的 `(dir, key)` 落盘，断电后下次检查或卸载也能撤回。
    if !to_send.is_empty() {
        for item in &to_send {
            st.told_keys
                .entry(item.dir.clone())
                .or_default()
                .insert(item.key.clone());
        }
        state::save(repo, st)?;
    }

    let mut next_told: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut desired_pairs: HashSet<(String, String)> = HashSet::new();
    let mut failed_dirs: HashSet<String> = HashSet::new();
    let mut failed_file_groups: HashSet<(String, String)> = HashSet::new();

    for item in to_send {
        desired_pairs.insert((item.dir.clone(), item.key.clone()));
        let paths = if item.path.is_empty() {
            vec![]
        } else {
            vec![item.path.clone()]
        };
        let words = aigit::Words {
            text: &item.text,
            version: &item.version,
            todo: item.todo,
            paths: &paths,
        };
        match aigit::tell(repo, &item.dir, &item.key, Some(words)) {
            Ok(()) => {
                next_told.entry(item.dir).or_default().insert(item.key);
            }
            Err(reason) => {
                failed_dirs.insert(item.dir.clone());
                failed_file_groups.insert((item.dir.clone(), item.path.clone()));
                if prev_told
                    .get(&item.dir)
                    .is_some_and(|keys| keys.contains(&item.key))
                {
                    next_told
                        .entry(item.dir.clone())
                        .or_default()
                        .insert(item.key.clone());
                }
                let since = prev_held
                    .get(&(item.change.clone(), item.key.clone(), reason.to_string()))
                    .copied()
                    .unwrap_or(now);
                next_held.push(HeldNotice {
                    change: item.change,
                    dir: Some(item.dir),
                    key: item.key,
                    todo: item.todo,
                    paths,
                    text: item.text,
                    reason: reason.to_string(),
                    since,
                });
            }
        }
    }

    clear_obsolete(
        repo,
        &prev_told,
        &prev_legacy,
        quarantined,
        &desired_pairs,
        &failed_dirs,
        &failed_file_groups,
        &mut next_told,
    );
    st.told.clear();
    st.told_keys = next_told;
    st.held = next_held;
    Ok(())
}

/// 关闭开关或卸载插件时，撤掉全部已发提醒与过渡旧键；单次 `--clear` 失败且目录仍存在时保留重试。
pub fn clear_all_told(repo: &Repo, st: &mut State, quarantined: bool) {
    let mut candidates = st.told_keys.clone();
    for dir in st.told.drain(..) {
        candidates
            .entry(dir)
            .or_default()
            .insert(LEGACY_KEY.to_string());
    }
    if quarantined {
        collect_orphan_keys(repo, &mut candidates);
    }
    let mut keep: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (dir, keys) in candidates {
        for key in keys {
            if aigit::tell(repo, &dir, &key, None).is_err() && Path::new(&dir).exists() {
                keep.entry(dir.clone()).or_default().insert(key);
            }
        }
    }
    st.told_keys = keep;
}

/// 构造本次每个工作目录按 `(path, todo)` 分组的待发提醒；远端目录静默跳过，本地缺目录记入 `held`。
fn build_desired(
    st: &State,
    changes: &[OpenChange],
    prev_held: &HashMap<(String, String, String), i64>,
    now: i64,
) -> (Vec<SendItem>, Vec<HeldNotice>) {
    let all_dirs = collect_dirs(&st.hits, changes);
    let mut to_send = Vec::new();
    let mut held = Vec::new();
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
            match &c.dir {
                Ok(dir) => to_send.push(SendItem {
                    change: c.id.clone(),
                    dir: dir.clone(),
                    key,
                    todo,
                    path,
                    text,
                    version: c.commit.clone(),
                }),
                Err("dir_remote") => {}
                Err(reason) => {
                    let paths = if path.is_empty() { vec![] } else { vec![path] };
                    let since = prev_held
                        .get(&(c.id.clone(), key.clone(), (*reason).to_string()))
                        .copied()
                        .unwrap_or(now);
                    held.push(HeldNotice {
                        change: c.id.clone(),
                        dir: None,
                        key,
                        todo,
                        paths,
                        text,
                        reason: (*reason).to_string(),
                        since,
                    });
                }
            }
        }
    }
    (to_send, held)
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

#[allow(clippy::too_many_arguments)]
fn clear_obsolete(
    repo: &Repo,
    prev_told: &BTreeMap<String, BTreeSet<String>>,
    prev_legacy: &[String],
    quarantined: bool,
    desired_pairs: &HashSet<(String, String)>,
    failed_dirs: &HashSet<String>,
    failed_file_groups: &HashSet<(String, String)>,
    next_told: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let mut candidates = prev_told.clone();
    for dir in prev_legacy {
        candidates
            .entry(dir.clone())
            .or_default()
            .insert(LEGACY_KEY.to_string());
    }
    if quarantined {
        collect_orphan_keys(repo, &mut candidates);
    }
    for (dir, keys) in candidates {
        for key in keys {
            if desired_pairs.contains(&(dir.clone(), key.clone())) {
                continue;
            }
            // 同文件替换通知（如 note 升级成 todo）失败时，保留旧提醒不误撤。
            let keep_prior = match key_file(&key) {
                Some(file) => failed_file_groups.contains(&(dir.clone(), file.to_string())),
                None => failed_dirs.contains(&dir),
            };
            if keep_prior {
                next_told.entry(dir.clone()).or_default().insert(key);
                continue;
            }
            if aigit::tell(repo, &dir, &key, None).is_err() && Path::new(&dir).exists() {
                next_told.entry(dir.clone()).or_default().insert(key);
            }
        }
    }
}

/// 损坏恢复时主动向 `aigit agent status` 和 `aigit dirs` 收集可能残留的本插件键。
fn collect_orphan_keys(repo: &Repo, out: &mut BTreeMap<String, BTreeSet<String>>) {
    for (dir, key) in aigit::agent_held_keys(repo, LEGACY_KEY) {
        out.entry(dir).or_default().insert(key);
    }
    for dir in aigit::known_dirs(repo) {
        out.entry(dir).or_default().insert(LEGACY_KEY.to_string());
    }
}
