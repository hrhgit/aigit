//! 经 `aigit agent tell` 按 `(文件, todo)` 拆分键向工作目录交话与撤话：
//! - `aigit-crosscheck:todo:<path>`：另一方已在主干，需一并处理的 `--todo`；
//! - `aigit-crosscheck:note:<path>`：另一并行工作目录未落地时的附注；
//! - 提交段持 `check.lock` 先把拟通知的 `(dir, key)` 持久化并推进各目录序号，随即放锁；
//! - 投递段在 `tell/deliver.rs` 中不持 `check.lock`，按目录锁串行执行并条件写回回执。

mod deliver;
pub use deliver::deliver;

use crate::aigit::OpenChange;
use crate::check::should_tell;
use crate::locks;
use crate::peer::{collect_dirs, hit_main_label, hit_peer_label};
use crate::state::{HeldNotice, Hit, State, Writer};
use crate::{Result, names, signature, unique};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const KEY_PREFIX: &str = "aigit-crosscheck:";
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

/// 从键里取回对应的文件路径。
pub(super) fn key_file(key: &str) -> Option<&str> {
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

pub(super) struct SendItem {
    pub(super) change: String,
    pub(super) dir: String,
    pub(super) key: String,
    pub(super) todo: bool,
    pub(super) path: String,
    pub(super) text: String,
    pub(super) version: String,
}

struct PendingDir {
    raw_dirs: BTreeSet<String>,
    to_send: Vec<SendItem>,
    prev_told: BTreeMap<String, BTreeSet<String>>,
}

/// 在修改磁盘状态之前纯内存生成的投递草案，用于先做重入自锁检查。
pub struct Draft {
    now: i64,
    non_dir_held: Vec<HeldNotice>,
    prev_held: HashMap<(String, String, String), i64>,
    dirs: BTreeMap<String, PendingDir>,
}

impl Draft {
    /// 基于当前内存状态、本次收件改动与（若有）损坏恢复查到的孤儿键构造投递草案。
    pub fn prepare(
        st: &State,
        changes: &[OpenChange],
        orphans: Option<&[(String, String)]>,
    ) -> Self {
        let prev_held: HashMap<(String, String, String), i64> = st
            .held
            .iter()
            .map(|h| ((h.change.clone(), h.key.clone(), h.reason.clone()), h.since))
            .collect();
        let now = crate::now();
        let (to_send, non_dir_held) = build_desired(st, changes, &prev_held, now);

        let mut dirs: BTreeMap<String, PendingDir> = BTreeMap::new();
        for (dir, keys) in &st.told_keys {
            if keys.is_empty() {
                continue;
            }
            let entry = pending_entry(&mut dirs, dir);
            entry
                .prev_told
                .entry(dir.clone())
                .or_default()
                .extend(keys.iter().cloned());
        }
        if let Some(items) = orphans {
            for (dir, key) in items {
                let entry = pending_entry(&mut dirs, dir);
                entry
                    .prev_told
                    .entry(dir.clone())
                    .or_default()
                    .insert(key.clone());
            }
        }
        for (dir, items) in to_send {
            pending_entry(&mut dirs, &dir).to_send.extend(items);
        }

        Self {
            now,
            non_dir_held,
            prev_held,
            dirs,
        }
    }
}

fn pending_entry<'a>(dirs: &'a mut BTreeMap<String, PendingDir>, dir: &str) -> &'a mut PendingDir {
    let lock_key = locks::dir_lock_key(dir);
    let entry = dirs.entry(lock_key).or_insert_with(|| PendingDir {
        raw_dirs: BTreeSet::new(),
        to_send: Vec::new(),
        prev_told: BTreeMap::new(),
    });
    entry.raw_dirs.insert(dir.to_string());
    entry
}

pub(super) struct DirPlan {
    pub(super) lock_key: String,
    pub(super) seq: u64,
    pub(super) raw_dirs: BTreeSet<String>,
    pub(super) to_send: Vec<SendItem>,
    pub(super) prev_told: BTreeMap<String, BTreeSet<String>>,
}

/// 持 `check.lock` 提交后的按目录投递计划；放锁后交给 [`deliver`] 执行。
pub struct DeliveryPlan {
    pub(super) generation: u64,
    pub(super) require_installed: bool,
    pub(super) now: i64,
    pub(super) prev_held: HashMap<(String, String, String), i64>,
    pub(super) dirs: Vec<DirPlan>,
}

/// 在持 `check.lock` 的短临界区内预持久化拟发送键、推进各目标目录序号并原子落盘 `state.json`。
pub fn commit(
    writer: &Writer,
    st: &mut State,
    draft: Draft,
    orphans: Option<&[(String, String)]>,
    require_installed: bool,
    force_save: bool,
) -> Result<DeliveryPlan> {
    let had_orphans = orphans.is_some_and(|items| !items.is_empty());
    if let Some(items) = orphans {
        for (dir, key) in items {
            st.told_keys
                .entry(dir.clone())
                .or_default()
                .insert(key.clone());
        }
    }
    st.told_keys.retain(|_, keys| !keys.is_empty());

    let mut sending_lock_keys: HashSet<String> = HashSet::new();
    let mut dir_plans = Vec::with_capacity(draft.dirs.len());
    for (lock_key, pending) in draft.dirs {
        // 崩溃安全：放开 `check.lock` 调外部 `agent tell` 前先把拟通知的 `(dir, key)` 落盘。
        if !pending.to_send.is_empty() {
            sending_lock_keys.insert(lock_key.clone());
            for item in &pending.to_send {
                st.told_keys
                    .entry(item.dir.clone())
                    .or_default()
                    .insert(item.key.clone());
            }
        }
        let seq = writer.advance_dir_seq(&lock_key)?;
        dir_plans.push(DirPlan {
            lock_key,
            seq,
            raw_dirs: pending.raw_dirs,
            to_send: pending.to_send,
            prev_told: pending.prev_told,
        });
    }

    // 正在发送中的目录先保留其旧 held 至回执写回；不再发送或无目录的 held 在提交段即刻收敛。
    let prev_held_len = st.held.len();
    let mut next_held = Vec::new();
    for h in st.held.drain(..) {
        if let Some(dir) = &h.dir
            && sending_lock_keys.contains(&locks::dir_lock_key(dir))
        {
            next_held.push(h);
        }
    }
    next_held.extend(draft.non_dir_held);
    let held_changed = next_held.len() != prev_held_len || !next_held.is_empty();
    st.held = next_held;

    if force_save || had_orphans || !dir_plans.is_empty() || held_changed {
        writer.save(st)?;
    }

    Ok(DeliveryPlan {
        generation: writer.generation,
        require_installed,
        now: draft.now,
        prev_held: draft.prev_held,
        dirs: dir_plans,
    })
}

/// 构造本次每个工作目录按 `(path, todo)` 分组的待发提醒；远端目录静默跳过，本地缺目录记入 `held`。
fn build_desired(
    st: &State,
    changes: &[OpenChange],
    prev_held: &HashMap<(String, String, String), i64>,
    now: i64,
) -> (BTreeMap<String, Vec<SendItem>>, Vec<HeldNotice>) {
    let all_dirs = collect_dirs(&st.hits, changes);
    let mut to_send: BTreeMap<String, Vec<SendItem>> = BTreeMap::new();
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
                Ok(dir) => to_send.entry(dir.clone()).or_default().push(SendItem {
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
