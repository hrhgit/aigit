use crate::checks::{Facts, Judgment, Probes};
use crate::history::Park;
use crate::state::{Attempt, Journal, Problem, Repair, Store};
use crate::{Advance, advance, handoff, resolution, trees, upgrade, work};
use aigit_plugin_kit::center::Client;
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
    // A candidate can be replayed only while its exact parent is still main.
    if let Some(repair) = &journal.repair
        && git.commit(&format!("{}^1", repair.candidate))?.as_deref() != Some(main.as_str())
    {
        journal.repair = None;
        store.save(&name, &journal)?;
    }
    let dirs = handoff::update(git, park, &journal, journal.repair.is_some())?;
    let before = journal.dirs.len();
    journal.dirs.extend(dirs);
    if journal.dirs.len() != before || now() - journal.renewed >= 60 {
        work::occupy(store, id, &mut journal)?;
    }
    let tests = facts.tests_caused_by(&park.commit);
    if tests != journal.tests && (facts.last_tested.as_deref() == Some(main) || !tests.is_empty()) {
        journal.tests = tests;
        store.save(&name, &journal)?;
    }
    if journal.remote_origin {
        return Ok(Restore::Wait);
    }
    let mut versions = resolution::participants(git, client, park, &journal)?;
    let commits = resolution::commits(&versions);
    let backfill = versions.iter().find(|(_, version)| version.is_backfill());
    if let Some(repair) = &journal.repair {
        if repair.versions == commits && backfill.is_none() {
            return land(probes, client, store, id, &journal);
        }
        journal.repair = None;
        store.save(&name, &journal)?;
    }
    if versions.is_empty() && main == &park.commit {
        return Ok(Restore::Wait);
    }
    if let Some(last) = &journal.attempt
        && last.main == *main
        && last.versions == commits
    {
        return Ok(Restore::Wait);
    }
    let previous_waiting = journal.waiting_paths.clone();
    let author_updated = match versions
        .iter()
        .find(|(dir, _)| journal.author.as_ref() == Some(dir))
    {
        Some((_, version)) if journal.author_version.as_ref() != Some(&version.commit) => {
            git.is_ancestor(&park.parked[0], &version.base)?
                && !journal
                    .paths
                    .is_disjoint(&trees::paths(git, &version.base, &version.commit)?)
        }
        _ => false,
    };
    let problem = match backfill {
        Some((dir, _)) => Some(Problem::new(
            "backfill",
            format!("目录 {dir} 只有后台补记的版本，请检查改动后发布修复"),
            json!({"dir":dir}),
        )),
        None => resolution::prepare(git, park, &mut journal, &mut versions)?,
    };
    let result = match problem {
        Some(problem) => Err(problem),
        None if !journal.waiting.is_empty() => {
            if journal.attempt.take().is_some() || previous_waiting != journal.waiting_paths {
                store.save(&name, &journal)?;
                handoff::open(git, park, &journal)?;
            }
            return Ok(Restore::Wait);
        }
        None => {
            handoff::update(git, park, &journal, true)?;
            match resolution::tree(git, park, main, &versions, journal.resolution.as_ref())? {
                Ok(tree) => candidate(probes, main, park, &tree, author_updated, &commits)?,
                Err(problem) => Err(problem),
            }
        }
    };
    match result {
        Ok(candidate) => {
            if commits
                != resolution::commits(&resolution::participants(git, client, park, &journal)?)
            {
                return Ok(Restore::Wait);
            }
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

fn candidate(
    probes: &Probes<'_>,
    main: &str,
    park: &Park,
    tree: &str,
    author_updated: bool,
    versions: &std::collections::BTreeMap<String, String>,
) -> Result<std::result::Result<String, Problem>> {
    let git = probes.git;
    let make_candidate = |note: &str| {
        let mut message = format!(
            "放回已修好的落地{note}\n\nAigit-Unpark: {0}\nAigit-Before-Advance-Done: park {0}\n",
            park.id
        );
        for (participant, version) in versions {
            if !std::path::Path::new(participant).is_absolute() {
                message.push_str(&format!("Aigit-Park-Repair: {participant} {version}\n"));
            }
        }
        trees::commit(git, main, tree, &message)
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
