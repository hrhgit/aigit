//! Assign one repair per confirmed failure source. The ordinary test workers
//! only publish evidence and wake this worker; repair probes have their own checkout.

mod author;
mod handoff;
mod probe;

pub(crate) use handoff::owns_failure;
pub use handoff::{close, open};

use crate::config::{Config, Mode};
use crate::git::{Repo, short_id, trailers};
use crate::item::Item;
use crate::state::{StateDb, WorkerLock};
use crate::status::AlarmInfo;
use crate::{Result, now, worker};
use aigit_plugin_kit::{card, fsutil};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, path::PathBuf};

const PREFIX: &str = "aigit-test:repair:";
const LIMIT: i64 = 600;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Check {
    block: String,
    item: Item,
}

#[derive(Deserialize, Serialize)]
struct Repair {
    origin: String,
    flaky: bool,
    #[serde(default)]
    observed_at: i64,
    checks: BTreeSet<Check>,
    other_landing: Option<String>,
    interaction_checked: bool,
    checked: Option<Observation>,
    tell_dir: Option<String>,
    #[serde(default)]
    tell_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    told_handoff: Option<String>,
    address: Option<String>,
    card: Option<String>,
    deadline: Option<i64>,
    resolved: bool,
    #[serde(default)]
    abandoned: bool,
    no_host: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handoff: Option<handoff::Handoff>,
}

impl Repair {
    fn new(origin: String, flaky: bool, observed_at: i64) -> Self {
        Self {
            origin,
            flaky,
            observed_at,
            checks: BTreeSet::new(),
            other_landing: None,
            interaction_checked: false,
            checked: None,
            tell_dir: None,
            tell_pending: false,
            told_handoff: None,
            address: None,
            card: None,
            deadline: None,
            resolved: false,
            abandoned: false,
            no_host: false,
            handoff: None,
        }
    }
}

type Repairs = BTreeMap<String, Repair>;

#[derive(Deserialize, Serialize)]
struct Observation {
    main: String,
    definition: String,
    verdict: probe::Verdict,
}

fn directory(repo: &Repo) -> PathBuf {
    repo.data_dir.join("test").join("repair")
}

fn load(repo: &Repo) -> Result<Repairs> {
    match fs::read(directory(repo).join("repairs.json")) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Repairs::new()),
        Err(e) => Err(e.into()),
    }
}

/// Whether this task card is mending a failure of the trunk.
pub(crate) fn works_on(repo: &Repo, card: &str) -> Result<bool> {
    Ok(load(repo)?
        .values()
        .any(|job| !job.resolved && !job.abandoned && job.card.as_deref() == Some(card)))
}

fn save(repo: &Repo, repairs: &Repairs) -> Result<()> {
    fsutil::write_private_atomic(
        &directory(repo).join("repairs.json"),
        &serde_json::to_vec(repairs)?,
        false,
        true,
    )?;
    Ok(())
}

pub(crate) fn enabled(repo: &Repo, config: &Config) -> Result<bool> {
    Ok(config.mode != Mode::Off && !config.receives() && card::dispatch_enabled(repo)?)
}

fn group_id(origin: &str, check: &Check, flaky: bool) -> String {
    if flaky {
        let item = check.item.key();
        aigit_plugin_kit::hash::sha256_hex(
            format!("flaky\n{origin}\n{}\n{item}", check.block).as_bytes(),
        )
    } else {
        origin.to_owned()
    }
}

fn collect(repo: &Repo, db: &StateDb, config: &Config) -> Result<Repairs> {
    let mut groups = Repairs::new();
    for row in db.list_failures()? {
        if !config.has_any_unit_key(&row.block_key) {
            continue;
        }
        let (origin, flaky) = match (row.state.as_str(), row.culprit_commit) {
            ("failing", Some(origin)) => (origin, false),
            ("flaky", _) if probe::can_repeat(config, &row.block_key, &row.item) => {
                (row.since_commit, true)
            }
            _ => continue,
        };
        let check = Check {
            block: row.block_key,
            item: row.item,
        };
        let group = groups
            .entry(group_id(&origin, &check, flaky))
            .or_insert_with(|| Repair::new(origin, flaky, row.updated_at));
        group.checks.insert(check);
        group.observed_at = group.observed_at.max(row.updated_at);
    }
    if config.runner.is_some() {
        // The machine that owns the landing can reach its author. Its received
        // test facts still use the normal notification path.
        let origins = groups
            .values()
            .filter(|job| !job.flaky)
            .map(|job| job.origin.as_str());
        let owners = crate::deliver::Owners::load(repo, origins)?;
        groups.retain(|_, job| job.flaky || !owners.is_remote(config, &job.origin));
    }
    Ok(groups)
}

pub(crate) fn wake(repo: &Repo, config: &Config) -> Result<()> {
    if crate::state::is_worker_locked(&directory(repo))? {
        return Ok(());
    }
    let dispatch = enabled(repo, config)?;
    let open = load(repo)?
        .values()
        .any(|job| !job.resolved && (dispatch || job.handoff.is_some()));
    let due = if !open
        && dispatch
        && let Some(db) = StateDb::open_if_exists(&repo.data_dir.join("test"))?
    {
        !collect(repo, &db, config)?.is_empty()
    } else {
        false
    };
    if open || due {
        worker::spawn_background(repo, &directory(repo), "_repair")?;
    }
    Ok(())
}

/// Recheck unresolved work even when main did not move, since the author's
/// turn may have ended. A failed enqueue is retried with the same card key.
pub fn run(repo: &Repo) -> Result<()> {
    let dir = directory(repo);
    fs::create_dir_all(&dir)?;
    let Some(_lock) = WorkerLock::try_acquire(&dir)? else {
        return Ok(());
    };
    let config = Config::load(repo)?;
    let dispatch = enabled(repo, &config)?;
    let mut jobs = load(repo)?;
    if dispatch && let Some(db) = StateDb::open_if_exists(&repo.data_dir.join("test"))? {
        merge_collected(&mut jobs, collect(repo, &db, &config)?);
    }
    let mut probes = if dispatch
        && jobs
            .values()
            .any(|job| !job.resolved && job.handoff.is_none())
    {
        Some(probe::Probes::new(repo, config)?)
    } else {
        None
    };
    let ids = jobs.keys().cloned().collect::<Vec<_>>();
    for id in ids {
        if let Err(e) = reconcile(repo, probes.as_mut(), dispatch, &mut jobs, &id) {
            aigit_plugin_kit::warn!(code = e.code, "aigit-test：修复 {id}：{e}");
        }
    }
    Ok(())
}

fn merge_collected(jobs: &mut Repairs, collected: Repairs) {
    for (id, new) in collected {
        // One passing suite can briefly remove a flaky row. Keep the open
        // incident until the current main passes the targeted repetition.
        let id = if new.flaky {
            jobs.iter()
                .find(|(_, old)| old.flaky && !old.resolved && old.checks == new.checks)
                .map_or(id, |(id, _)| id.clone())
        } else {
            id
        };
        match jobs.entry(id) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(new);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                // Newly diagnosed checks attach to the same repair card.
                let job = entry.get_mut();
                let count = job.checks.len();
                job.checks.extend(new.checks);
                if job.flaky && job.address.is_none() && new.observed_at > job.observed_at {
                    job.observed_at = new.observed_at;
                    job.checked = None;
                    job.resolved = false;
                }
                if job.handoff.is_none() && job.checks.len() != count {
                    job.checked = None;
                    job.interaction_checked = false;
                    job.resolved = false;
                }
            }
        }
    }
}

fn reconcile(
    repo: &Repo,
    probes: Option<&mut probe::Probes>,
    dispatch: bool,
    jobs: &mut Repairs,
    id: &str,
) -> Result<()> {
    let job = jobs.get_mut(id).unwrap();
    if job.resolved {
        return Ok(());
    }
    let Some(main) = repo.main_commit()? else {
        return Ok(());
    };
    let key = format!("{PREFIX}{id}");
    if let Some(handoff) = &job.handoff {
        if !handoff.active(repo, &main)? {
            return Ok(());
        }
        if handoff.verifying {
            return Ok(());
        }
        if job.card.is_some() {
            handoff::update_card(repo, job, &key)?;
            return save(repo, jobs);
        }
        if !dispatch {
            handoff::tell_author(repo, job, &key)?;
            return save(repo, jobs);
        }
    } else {
        let Some(probes) = probes else {
            return Ok(());
        };
        let verdict = probes.observe(job, &main)?;
        if repo.main_commit()?.as_deref() != Some(&main) {
            return Ok(());
        }
        if verdict == probe::Verdict::Good {
            author::withdraw(repo, job, &key)?;
            job.resolved = true;
            return save(repo, jobs);
        }
        if verdict != probe::Verdict::Bad || job.card.is_some() || expired(job) {
            return save(repo, jobs);
        }
        if job.address.is_none() && !job.flaky && !job.interaction_checked {
            job.other_landing = probes.interaction(job)?;
            job.interaction_checked = true;
        }
    }
    assign(repo, jobs, id, &key, &main)
}

fn assign(repo: &Repo, jobs: &mut Repairs, id: &str, key: &str, main: &str) -> Result<()> {
    let job = jobs.get_mut(id).unwrap();
    if expired(job) || repo.main_commit()?.as_deref() != Some(main) {
        return save(repo, jobs);
    }
    if job.address.is_none() {
        if !job.flaky && job.other_landing.is_none() {
            let text = instructions(job, id);
            match author::route(repo, job, key, main, &text)? {
                author::Route::Wait => return save(repo, jobs),
                author::Route::Told { dir, pending, sent } => {
                    job.tell_dir = Some(dir);
                    job.tell_pending = pending;
                    if sent && job.handoff.is_some() {
                        job.told_handoff = Some(text);
                    }
                    job.deadline.get_or_insert_with(|| now() + LIMIT);
                    return save(repo, jobs);
                }
                author::Route::Resume(address) => {
                    job.tell_dir = None;
                    job.address = Some(address);
                }
                author::Route::Unavailable => job.tell_dir = None,
            }
        }
        if job.address.is_none() {
            job.address = fixer(repo, job)?;
            job.no_host = job.address.is_none();
            if job.no_host {
                return save(repo, jobs);
            }
        }
        job.deadline = Some(now() + LIMIT);
    }
    // Persist the selected address before invoking the idempotent card command.
    // If its reply is lost, the next worker uses the same address and key.
    save(repo, jobs)?;
    if repo.main_commit()?.as_deref() != Some(main) {
        return Ok(());
    }
    let job = jobs.get_mut(id).unwrap();
    let text = instructions(job, id);
    let address = job.address.as_deref().unwrap();
    job.card = card::follow_up(&repo.common_dir, address, key, &text)?;
    if job.card.is_none() && address.contains('/') {
        job.address = fixer(repo, job)?;
        job.no_host = job.address.is_none();
        // The absent original session created no card. Persist the fallback
        // address before submitting it, just as for the original address.
        save(repo, jobs)?;
        let job = jobs.get_mut(id).unwrap();
        if let Some(address) = &job.address {
            job.card = card::follow_up(&repo.common_dir, address, key, &text)?;
        }
    }
    save(repo, jobs)
}

fn fixer(repo: &Repo, job: &Repair) -> Result<Option<String>> {
    Ok(fixer_config(repo)?
        .map(|config| config[0].clone())
        .or_else(|| {
            author_address(repo, &job.origin)?
                .split_once('/')
                .map(|(host, _)| host.to_owned())
        }))
}

fn fixer_config(repo: &Repo) -> Result<Option<Vec<String>>> {
    let Some(raw) = repo.config("aigit-test.fixer")? else {
        return Ok(None);
    };
    let fields = raw
        .split_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if !matches!(fields.len(), 1 | 3) || fields[0].contains('/') {
        return crate::err(
            "config",
            "aigit-test.fixer 要写宿主，或写宿主、模型和思考强度",
        );
    }
    Ok(Some(fields))
}

fn author_address(repo: &Repo, commit: &str) -> Option<String> {
    trailers(&repo.commit_message(commit).ok()?, "Aigit-Agent").pop()
}

fn instructions(job: &Repair, id: &str) -> String {
    if let Some(handoff) = &job.handoff {
        return handoff.text.clone();
    }
    let origin = &job.origin;
    let reason = if job.flaky {
        "同一提交上的复跑有通过也有失败"
    } else if job.other_landing.is_some() {
        "两次落地分别通过，合在一起才失败"
    } else {
        "主干检查失败"
    };
    let checks = job
        .checks
        .iter()
        .map(|c| {
            let check = c.item.display_name(&c.block);
            match c.item.path() {
                Some(path) => format!("{} · {check} · {path}", c.block),
                None if c.item == Item::Block => c.block.clone(),
                None => format!("{} · {check}", c.block),
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let other = job
        .other_landing
        .as_ref()
        .map_or_else(String::new, |other| {
            format!("另一次落地 {other}。用任务卡和提交记录核对两边的意图，并复验两边相关测试。\n")
        });
    format!(
        "{reason}，请修复。来源提交 {origin}。\n{other}{checks}\n\n\
         动手前和落地前运行 `aigit test repair-check {id} --json`。若 state 为 fixed，结束任务。有 handoff 时按其中的说明继续这张卡。\n\
         用 `aigit test status --json` 查失败。用 `aigit test history {origin} --json` 查执行编号，再用 `aigit test log <执行编号>` 看完整输出。\n\
         复验原失败后照常落地。只修改修复所需的内容。文件停放由系统决定。所有提交留在本机。"
    )
}

fn expired(job: &Repair) -> bool {
    !job.handoff.as_ref().is_some_and(|h| h.verifying)
        && job.deadline.is_some_and(|end| now() >= end)
}

/// For the dispatch runner: verify latest main at launch, or verify the
/// main and the exact candidate supplied by the pre-land hook.
pub fn check(repo: &Repo, id: &str, main: Option<&str>, candidate: Option<&str>) -> Result<Value> {
    let dir = directory(repo);
    let _lock = WorkerLock::acquire_blocking(&dir)?;
    let mut jobs = load(repo)?;
    let Some(job) = jobs.get_mut(id) else {
        return crate::err("repair_unknown", "找不到这项自动修复");
    };
    let Some(main) = main.map(str::to_owned).or(repo.main_commit()?) else {
        return crate::err("no_main", "主干不存在");
    };
    let mut probed = false;
    let state = if job.resolved {
        "fixed"
    } else if expired(job) {
        "expired"
    } else if let Some(handoff) = &job.handoff {
        if !handoff.active(repo, &main)? {
            "moved"
        } else if candidate.is_some() {
            "handed_off"
        } else if handoff.verifying {
            "verifying"
        } else {
            "broken"
        }
    } else {
        probed = true;
        let mut probes = probe::Probes::new(repo, Config::load(repo)?)?;
        let verdict = probes.observe(job, &main)?;
        match (verdict, candidate) {
            (probe::Verdict::Good, _) => "fixed",
            (probe::Verdict::Bad, None) => "broken",
            (probe::Verdict::Bad, Some(candidate)) => {
                if probes.judge(job, candidate, true)? == probe::Verdict::Good {
                    "ready"
                } else {
                    "unverified"
                }
            }
            (probe::Verdict::Unknown, _) => "unverified",
        }
    };
    let state = if job.abandoned {
        "abandoned"
    } else if job.resolved {
        "fixed"
    } else if expired(job) {
        "expired"
    } else if repo.main_commit()?.as_deref() == Some(&main) {
        state
    } else {
        "moved"
    };
    let deadline = job.deadline;
    let config = fixer_config(repo)?;
    let model = config.as_ref().and_then(|c| c.get(1));
    let effort = config.as_ref().and_then(|c| c.get(2));
    let mut reply = json!({"ok":true,"state":state,"main":main,"deadline":deadline,"model":model,"effort":effort});
    if matches!(state, "broken" | "handed_off" | "verifying" | "fixed")
        && let Some(handoff) = &job.handoff
    {
        reply["handoff"] = json!(handoff);
    }
    if probed {
        save(repo, &jobs)?;
    }
    Ok(reply)
}

pub(crate) fn alarms(repo: &Repo) -> Result<Vec<AlarmInfo>> {
    Ok(load(repo)?
        .into_values()
        .filter(|job| !job.resolved && (expired(job) || job.no_host))
        .map(|job| {
            let (kind, why) = if expired(&job) {
                ("repair_timeout", "自动修复超过 10 分钟")
            } else {
                (
                    "repair_no_host",
                    "自动修复找不到宿主，可设置 aigit-test.fixer",
                )
            };
            AlarmInfo {
                dir: None,
                kind: kind.to_owned(),
                text: format!("{why}（来源 {}）", short_id(&job.origin)),
                since: job.deadline.unwrap_or(job.observed_at),
                block: job
                    .checks
                    .iter()
                    .next()
                    .map(|c| c.block.clone())
                    .unwrap_or_default(),
                subsequent_failures: 0,
                culprit_commit: (!job.flaky).then_some(job.origin),
                gone_tests: Vec::new(),
                skipped_tests: Vec::new(),
                added_tests: Vec::new(),
                files: Vec::new(),
            }
        })
        .collect())
}
