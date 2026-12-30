use crate::checks::{Facts, Judgment, Probes};
use crate::history::{self, History, Landing, Park};
use crate::state::{Journal, Problem, Store};
use crate::{Advance, advance, handoff, trees, upgrade, work};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::{Result, now};
use serde_json::{Value, json};

pub struct Plan {
    pub park: Park,
    pub landings: Vec<Landing>,
}

pub enum Decision {
    Idle,
    Declined(Problem),
    Ready(Plan),
}

impl Decision {
    pub fn report(&self, main: &str) -> Value {
        match self {
            Self::Idle => json!({"ok":true,"main":main,"will_park":false}),
            Self::Declined(problem) => json!({
                "ok":true, "main":main, "will_park":false, "problem":problem,
            }),
            Self::Ready(plan) => json!({
                "ok":true, "main":main, "will_park":true, "id":plan.park.id, "candidate":plan.park.commit,
                "parked":plan.park.parked,
                "upgrade":plan.park.upgrade,
                "paths":plan.landings.iter().flat_map(|landing| &landing.paths)
                    .collect::<std::collections::BTreeSet<_>>(),
            }),
        }
    }
}

fn decline(reason: &str, message: &str, data: Value) -> Result<Decision> {
    Ok(Decision::Declined(Problem::new(reason, message, data)))
}

pub fn plan(
    probes: &Probes<'_>,
    client: &Client,
    facts: &Facts,
    history: &History,
) -> Result<Decision> {
    let git = probes.git;
    let mut origins = facts.origins();
    origins.retain(|origin, _| {
        !history
            .parks
            .values()
            .any(|park| park.parked.iter().any(|oid| oid == origin))
    });
    // Restore compilation before asking any test case to run.
    if origins.values().flatten().any(|check| check.test.is_none()) {
        origins.retain(|_, checks| {
            checks.retain(|check| check.test.is_none());
            !checks.is_empty()
        });
    }
    let Some(mut origin) = origins.keys().next().copied() else {
        return Ok(Decision::Idle);
    };
    for &candidate in origins.keys() {
        if candidate != origin
            && (git.is_ancestor(candidate, origin)?
                || !git.is_ancestor(origin, candidate)?
                    && git.commit_time(candidate)? < git.commit_time(origin)?)
        {
            origin = candidate;
        }
    }
    let checks: Vec<_> = origins
        .remove(origin)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let center = client.request(&json!({"op":"main","on_disk":true}))?;
    let machine = center["machine"].as_str().unwrap_or_default();
    if !facts
        .shared
        .as_ref()
        .is_some_and(|runner| runner.state == "publishing")
        && (facts.shared.is_some() || git.config("aigit-multi.remote")?.is_some())
    {
        return decline(
            "remote_runner",
            "多机仓库的主干测试需要明确由本机运行",
            json!(origin),
        );
    }
    let landings = history::affected(git, origin, &facts.main, machine)?;
    let Some(first) = landings.first() else {
        return decline(
            "unknown_landing",
            "主干上找不到可停的来源落地",
            json!(origin),
        );
    };
    let id: String = first.oid.chars().take(12).collect();
    if git
        .read_ref(&format!("{}{id}", history::DROPPED))?
        .is_some()
    {
        return decline("dropped", "这次落地已明确放弃放回", json!(origin));
    }
    if let Some(blocked) = landings.iter().find(|landing| landing.refusal.is_some()) {
        let reason = blocked.refusal.unwrap_or_default();
        let text = match reason {
            "merge_resolution" => "集合碰到了手工合并的文件",
            "remote_merge_origin" => "错误来自跨机合并，无法确定哪台作者机负责放回",
            _ => "集合里有撤回、停下或放回提交",
        };
        return decline(reason, text, json!(blocked.oid));
    }
    if let Some(blocked) = crate::multi::unsupported(git, &landings)? {
        return decline(
            "remote_landing",
            "落地所在机器没有提供停放能力",
            json!(blocked.oid),
        );
    }

    let mut current = facts.main.clone();
    let mut tree = git.tree_of(&current)?;
    for landing in landings.iter().rev() {
        let merged = trees::transfer(git, &landing.oid, &current, &landing.parent, true)?;
        if !merged.conflicts.is_empty() {
            return Ok(Decision::Declined(Problem::conflict(
                "去掉落地时遇到冲突",
                &merged.conflicts,
            )));
        }
        tree = merged.tree;
        current = trees::commit(git, &facts.main, &tree, "aigit-park: 计算停下内容")?;
    }
    let upgrade = upgrade::declared(git, client, machine, origin, &facts.main, &checks)?;
    let failure = crate::checks::failure_label(&checks);
    let mut message = format!("停下{failure}的落地\n\nAigit-Park: {id}\n");
    if let Some(upgrade) = &upgrade {
        message.push_str(&format!(
            "Aigit-Park-Upgrade: {}\n",
            serde_json::to_string(upgrade)?
        ));
    }
    let machines: std::collections::BTreeSet<_> = landings
        .iter()
        .map(|landing| landing.remote.as_deref().unwrap_or(machine))
        .collect();
    for owner in machines {
        message.push_str(&format!("Aigit-Before-Advance: park {owner} {id}\n"));
    }
    for landing in &landings {
        message.push_str(&format!("Aigit-Parked: {}\n", landing.oid));
    }
    for check in &checks {
        message.push_str(&format!(
            "Aigit-Park-Check: {}\n",
            serde_json::to_string(check)?
        ));
    }
    let candidate = trees::commit(git, &facts.main, &tree, &message)?;
    match probes.evaluate(&candidate, &facts.main, &facts.main, &checks) {
        Ok(Judgment::Accepted) => Ok(Decision::Ready(Plan {
            park: Park {
                id,
                commit: candidate,
                parent: facts.main.clone(),
                parked: landings.iter().map(|landing| landing.oid.clone()).collect(),
                checks,
                upgrade,
                since: now(),
            },
            landings,
        })),
        Ok(Judgment::Rejected(judge)) => Ok(Decision::Declined(Problem::judge(
            "停下以后仍没有通过判定",
            judge,
        ))),
        Ok(Judgment::NotReproduced(_)) => {
            decline("not_confirmed", "最新主干上未确认原来的失败", json!(origin))
        }
        Err(err) => Ok(Decision::Declined(Problem::from_error(err))),
    }
}

pub fn apply(
    probes: &Probes<'_>,
    client: &Client,
    store: &Store,
    main: &str,
    plan: &Plan,
) -> Result<Advance> {
    let git = probes.git;
    if git.main_commit()?.as_deref() != Some(main) {
        return Ok(Advance::Moved);
    }
    let park = &plan.park;
    let id = &park.id;
    let name = format!("{id}.json");
    let mut journal = Journal::new(park);
    work::authors(client, &plan.landings, &mut journal)?;
    let versions = work::versions(client)?;
    work::remember_author(&mut journal, &versions);
    work::touched(git, &versions, &mut journal)?;
    let result = (|| {
        store.save(&name, &journal)?;
        let dirs = handoff::open(git, park, &journal)?;
        journal.dirs.extend(dirs);
        work::occupy(store, id, &mut journal)?;
        let before = journal.dirs.len();
        work::dependents(probes, &park.commit, park, &versions, &mut journal)?;
        if journal.dirs.len() != before {
            work::occupy(store, id, &mut journal)?;
        }
        journal.stop = Some(park.commit.clone());
        store.save(&name, &journal)?;
        advance(git, client, &park.commit)
    })();
    match &result {
        Ok(Advance::Landed) => {
            upgrade::notify(git, store, park, &mut journal)?;
            if let Err(error) = handoff::open(git, park, &journal) {
                aigit_plugin_kit::warn!(code = error.code, "aigit-park：修复交接 {id}：{error}");
            }
        }
        Ok(Advance::Moved) => {
            work::release(git, id, &journal, false)?;
            store.forget(&name)?;
        }
        // An advance with no reply might already be in flight. Preserve the
        // journal so the next worker reconciles against the actual main.
        Err(_) if journal.stop.is_some() => {}
        Err(_) => {
            work::release(git, id, &journal, false)?;
            store.forget(&name)?;
        }
    }
    result
}
