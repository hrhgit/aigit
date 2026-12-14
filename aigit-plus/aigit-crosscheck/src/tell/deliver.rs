//! 释放 `check.lock` 后的按目录串行投递与条件回执写回。
//!
//! 两轮调度：第一轮非阻塞试拿空闲目录锁使其立刻送达并落回执；第二轮对忙目录在无锁状态下
//! 等待前一个外部调用结束，再回到短 `check.lock` 复核代数、登记与目录序号后继续。

use super::{DeliveryPlan, DirPlan, key_file};
use crate::Result;
use crate::aigit;
use crate::git::Repo;
use crate::locks::{self, DirLock};
use crate::state::{self, HeldNotice, Writer};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

/// 在已释放 `check.lock` 后按目标目录分别串行投递。
pub fn deliver(repo: &Repo, plan: &DeliveryPlan, extra_locks: &[&Path]) -> Result<()> {
    if plan.dirs.is_empty() {
        return Ok(());
    }
    let mut states: Vec<DirDelivery<'_>> = plan.dirs.iter().map(DirDelivery::new).collect();
    for state in &mut states {
        step_dir(repo, plan, state, extra_locks, false)?;
    }
    for state in &mut states {
        if !state.done {
            step_dir(repo, plan, state, extra_locks, true)?;
        }
    }
    Ok(())
}

struct DirDelivery<'a> {
    plan: &'a DirPlan,
    send_idx: usize,
    clears: Option<Vec<(String, String)>>,
    clear_idx: usize,
    desired_keys: HashSet<String>,
    failed_files: HashSet<String>,
    next_told: BTreeMap<String, BTreeSet<String>>,
    failed_held: Vec<HeldNotice>,
    done: bool,
}

impl<'a> DirDelivery<'a> {
    fn new(plan: &'a DirPlan) -> Self {
        Self {
            plan,
            send_idx: 0,
            clears: None,
            clear_idx: 0,
            desired_keys: HashSet::new(),
            failed_files: HashSet::new(),
            next_told: BTreeMap::new(),
            failed_held: Vec::new(),
            done: false,
        }
    }
}

enum NextOp {
    Send(usize),
    Clear(usize),
}

enum Acquire {
    Locked(DirLock),
    Invalidated,
    Busy,
}

fn step_dir(
    repo: &Repo,
    plan: &DeliveryPlan,
    state: &mut DirDelivery<'_>,
    extra_locks: &[&Path],
    blocking: bool,
) -> Result<()> {
    loop {
        let op = if state.send_idx < state.plan.to_send.len() {
            NextOp::Send(state.send_idx)
        } else {
            if state.clears.is_none() {
                state.clears = Some(build_clears(state));
            }
            let clear_len = state.clears.as_ref().map_or(0, Vec::len);
            if state.clear_idx < clear_len {
                NextOp::Clear(state.clear_idx)
            } else {
                commit_dir_receipt(repo, plan, state)?;
                state.done = true;
                return Ok(());
            }
        };

        let dir_lock = match acquire_for_call(repo, plan, state.plan, blocking)? {
            Acquire::Locked(lock) => lock,
            Acquire::Invalidated => {
                state.done = true;
                return Ok(());
            }
            Acquire::Busy => return Ok(()),
        };

        let mut held_locks: Vec<&Path> = Vec::with_capacity(extra_locks.len() + 1);
        held_locks.extend_from_slice(extra_locks);
        held_locks.push(dir_lock.path());

        match op {
            NextOp::Send(idx) => {
                run_send(repo, plan, state, idx, &held_locks);
                state.send_idx += 1;
            }
            NextOp::Clear(idx) => {
                run_clear(repo, state, idx, &held_locks);
                state.clear_idx += 1;
            }
        }
        drop(dir_lock);
    }
}

fn run_send(
    repo: &Repo,
    plan: &DeliveryPlan,
    state: &mut DirDelivery<'_>,
    idx: usize,
    held_locks: &[&Path],
) {
    let item = &state.plan.to_send[idx];
    state.desired_keys.insert(item.key.clone());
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
    match aigit::tell(repo, held_locks, &item.dir, &item.key, Some(words)) {
        Ok(()) => {
            state
                .next_told
                .entry(item.dir.clone())
                .or_default()
                .insert(item.key.clone());
        }
        Err(reason) => {
            state.failed_files.insert(item.path.clone());
            let had_prior = state
                .plan
                .prev_told
                .values()
                .any(|keys| keys.contains(&item.key));
            if had_prior {
                state
                    .next_told
                    .entry(item.dir.clone())
                    .or_default()
                    .insert(item.key.clone());
            }
            let since = plan
                .prev_held
                .get(&(item.change.clone(), item.key.clone(), reason.to_string()))
                .copied()
                .unwrap_or(plan.now);
            state.failed_held.push(HeldNotice {
                change: item.change.clone(),
                dir: Some(item.dir.clone()),
                key: item.key.clone(),
                todo: item.todo,
                paths,
                text: item.text.clone(),
                reason: reason.to_string(),
                since,
            });
        }
    }
}

fn run_clear(repo: &Repo, state: &mut DirDelivery<'_>, idx: usize, held_locks: &[&Path]) {
    let Some((dir, key)) = state.clears.as_ref().and_then(|c| c.get(idx)) else {
        return;
    };
    if aigit::tell(repo, held_locks, dir, key, None).is_err() && Path::new(dir).exists() {
        state
            .next_told
            .entry(dir.clone())
            .or_default()
            .insert(key.clone());
    }
}

fn build_clears(state: &mut DirDelivery<'_>) -> Vec<(String, String)> {
    let mut clears = Vec::new();
    for (dir, keys) in &state.plan.prev_told {
        for key in keys {
            if state.desired_keys.contains(key) {
                continue;
            }
            // 同文件替换通知（如 note 升级成 todo）失败时，保留旧提醒不误撤。
            let keep_prior = key_file(key).is_some_and(|file| state.failed_files.contains(file));
            if keep_prior {
                state
                    .next_told
                    .entry(dir.clone())
                    .or_default()
                    .insert(key.clone());
                continue;
            }
            clears.push((dir.clone(), key.clone()));
        }
    }
    clears
}

/// 每次外部调用前短暂持 `check.lock` 核对卸载代数、插件登记与目录计划序号，并非阻塞试拿目录锁；
/// 遇忙时先释放 `check.lock`，在无锁状态下等目录锁空闲后再重新持 `check.lock` 复核。
fn acquire_for_call(
    repo: &Repo,
    plan: &DeliveryPlan,
    dir_plan: &DirPlan,
    blocking: bool,
) -> Result<Acquire> {
    loop {
        let writer = state::lock(repo)?;
        if !plan_still_valid(&writer, plan, dir_plan)? {
            return Ok(Acquire::Invalidated);
        }
        if let Some(dir_lock) = writer.try_lock_dir(&dir_plan.lock_key)? {
            return Ok(Acquire::Locked(dir_lock));
        }
        drop(writer);
        if !blocking {
            return Ok(Acquire::Busy);
        }
        locks::wait_dir_free(repo, &dir_plan.lock_key)?;
    }
}

fn plan_still_valid(writer: &Writer, plan: &DeliveryPlan, dir_plan: &DirPlan) -> Result<bool> {
    if writer.generation != plan.generation {
        return Ok(false);
    }
    if plan.require_installed && !crate::check::is_installed(writer.repo)? {
        return Ok(false);
    }
    Ok(writer.dir_seq(&dir_plan.lock_key)? == dir_plan.seq)
}

fn commit_dir_receipt(repo: &Repo, plan: &DeliveryPlan, state: &DirDelivery<'_>) -> Result<()> {
    let writer = state::lock(repo)?;
    if !plan_still_valid(&writer, plan, state.plan)? {
        return Ok(());
    }
    let state::Loaded::Valid(mut st) = state::inspect(repo)? else {
        // state.json 期间被删或损坏，留给下一次检查走完整隔离与孤儿清理，不覆写坏文件。
        return Ok(());
    };
    st.told_keys.retain(|d, _| {
        !state.plan.raw_dirs.contains(d) && locks::dir_lock_key(d) != state.plan.lock_key
    });
    for (dir, keys) in &state.next_told {
        if !keys.is_empty() {
            st.told_keys.insert(dir.clone(), keys.clone());
        }
    }
    st.held.retain(|h| {
        h.dir.as_deref().is_none_or(|d| {
            !state.plan.raw_dirs.contains(d) && locks::dir_lock_key(d) != state.plan.lock_key
        })
    });
    st.held.extend(state.failed_held.iter().cloned());
    writer.save(&st)
}
