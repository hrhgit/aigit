use crate::checks::{Facts, Judgment, Probes};
use crate::history::Park;
use crate::state::{Attempt, Journal, Problem, Repair, Store};
use crate::{Advance, advance, handoff, trees, upgrade, work};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Result, now};
use serde_json::{Value, json};

pub enum Restore {
    Wait,
    Advance(Advance),
}

pub fn reconcile(
    probes: &Probes<'_>,
    client: &Client,
    store: &Store,
    facts: &Facts,
    park: &Park,
) -> Result<Restore> {
    let git = probes.git;
    let id = &park.id;
    let name = format!("{id}.json");
    let main = &facts.main;
    let mut journal = match store.read(&name)? {
        Some(journal) => journal,
        None => {
            let mut journal = work::reconstruct(git, client, park)?;
            let versions = work::versions(client)?;
            work::touched(git, &versions, &mut journal)?;
            work::dependents(probes, main, park, &versions, &mut journal)?;
            journal
        }
    };
    upgrade::notify(git, store, park, &mut journal)?;
    if journal.incoming {
        crate::multi::settle(probes, client, store, park, main, &mut journal)?;
    }
    let dirs = handoff::open(git, park, &journal)?;
    let before = journal.dirs.len();
    journal.dirs.extend(dirs);
    if journal.dirs.len() != before || now() - journal.renewed >= 60 {
        work::occupy(store, id, &mut journal)?;
    }
    if let Some(repair) = &journal.repair
        && git.commit(&format!("{}^1", repair.candidate))?.as_deref() == Some(main.as_str())
    {
        return land(probes, client, store, id, &journal);
    }
    let tests = facts.tests_caused_by(&park.commit);
    if tests != journal.tests && (facts.last_tested.as_deref() == Some(main) || !tests.is_empty()) {
        journal.tests = tests;
        store.save(&name, &journal)?;
    }
    if journal.remote_origin {
        return Ok(Restore::Wait);
    }
    let mut versions = work::versions(client)?;
    versions
        .retain(|(dir, _)| journal.author.as_ref() == Some(dir) || journal.joined.contains(dir));
    versions.sort_by_key(|(dir, _)| (journal.author.as_ref() != Some(dir), dir.clone()));
    if versions.is_empty() && main == &park.commit {
        return Ok(Restore::Wait);
    }
    let commits = versions
        .iter()
        .map(|(dir, version)| (dir.clone(), version.commit.clone()))
        .collect();
    if let Some(last) = &journal.attempt
        && last.main == *main
        && last.versions == commits
    {
        return Ok(Restore::Wait);
    }
    let previous_waiting = journal.waiting.clone();
    let author_updated = versions.iter().any(|(dir, version)| {
        journal.author.as_ref() == Some(dir)
            && journal.author_version.as_ref() != Some(&version.commit)
    });
    let result = match prepare(git, park, &mut journal, &mut versions)? {
        Some(problem) => Err(problem),
        None if !journal.waiting.is_empty() => {
            if journal.attempt.take().is_some() || previous_waiting != journal.waiting {
                store.save(&name, &journal)?;
            }
            return Ok(Restore::Wait);
        }
        None => candidate(probes, main, park, &versions, author_updated)?,
    };
    match result {
        Ok(candidate) => {
            journal.repair = Some(Repair {
                candidate,
                versions: commits,
            });
            store.save(&name, &journal)?;
            land(probes, client, store, id, &journal)
        }
        Err(problem) => {
            journal.attempt = Some(Attempt {
                main: main.clone(),
                versions: commits,
                problem,
            });
            store.save(&name, &journal)?;
            handoff::open(git, park, &journal)?;
            Ok(Restore::Wait)
        }
    }
}

fn land(
    probes: &Probes<'_>,
    client: &Client,
    store: &Store,
    id: &str,
    journal: &Journal,
) -> Result<Restore> {
    let repair = journal
        .repair
        .as_ref()
        .expect("a restore candidate has been recorded");
    let outcome = advance(probes.git, client, &repair.candidate)?;
    if matches!(outcome, Advance::Landed) {
        work::release(probes.git, id, journal, true)?;
        store.forget(&format!("{id}.json"))?;
    }
    Ok(Restore::Advance(outcome))
}

fn prepare(
    git: &Git,
    park: &Park,
    journal: &mut Journal,
    versions: &mut [(String, work::Version)],
) -> Result<Option<Problem>> {
    let mut waiting = park.adapters();
    for (dir, version) in versions.iter_mut() {
        if !journal.joined.contains(dir) {
            continue;
        }
        // Compare and merge against the same base. Joining alone only brings
        // back the parked files and must not count as adapting a caller.
        version.base = match trees::joined_base(git, park, &version.base)? {
            Ok(base) => base,
            Err(problem) => return Ok(Some(problem)),
        };
        if let Some(paths) = park
            .upgrade
            .as_ref()
            .and_then(|upgrade| upgrade.targets.get(dir))
            && paths.is_subset(&trees::paths(git, &version.base, &version.commit)?)
        {
            waiting.remove(dir);
        }
    }
    journal.waiting = waiting;
    Ok(None)
}

fn candidate(
    probes: &Probes<'_>,
    main: &str,
    park: &Park,
    versions: &[(String, work::Version)],
    author_updated: bool,
) -> Result<std::result::Result<String, Problem>> {
    let git = probes.git;
    let restored = trees::restored(git, park, main)?;
    if !restored.conflicts.is_empty() {
        return Ok(Err(Problem::conflict(
            "停下的内容和现在的主干有冲突",
            &restored.conflicts,
        )));
    }
    let mut tree = restored.tree;
    for (dir, version) in versions {
        let restored = trees::commit(git, main, &tree, "aigit-park: 计算放回内容")?;
        let merged = trees::transfer(git, &version.base, &restored, &version.commit, false)?;
        if !merged.conflicts.is_empty() {
            return Ok(Err(Problem::conflict(
                &format!("目录 {dir} 的修复和放回内容有冲突"),
                &merged.conflicts,
            )));
        }
        tree = merged.tree;
    }
    let make_candidate = |note: &str| {
        let message = format!("放回已修好的落地{note}\n\nAigit-Unpark: {}\n", park.id);
        trees::commit(git, main, &tree, &message)
    };
    let judge = |commit: &str| probes.evaluate(commit, &park.parent, main, &park.checks);
    let mut candidate = make_candidate("")?;
    let mut result = judge(&candidate);
    if let Ok(Judgment::NotReproduced(keys)) = &result {
        if !author_updated {
            return Ok(Err(Problem::new(
                "author_version_required",
                "本机没能复现原来的失败，等作者记下新版本后再试",
                json!(keys),
            )));
        }
        // The explanatory message changes the commit ID. Judge the exact
        // commit that will be handed to advance, even for the same tree.
        candidate = make_candidate(&format!("，本机没能复现 {}", keys.join("、")))?;
        result = judge(&candidate);
    }
    match result {
        Ok(Judgment::Accepted | Judgment::NotReproduced(_)) => Ok(Ok(candidate)),
        Ok(Judgment::Rejected(judge)) => Ok(Err(Problem::judge("放回以后仍没有通过判定", judge))),
        Err(err) => Ok(Err(Problem::new(&err.code, err.message, Value::Null))),
    }
}
