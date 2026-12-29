use crate::checks::{Facts, Probes};
use crate::history::Park;
use crate::state::{Attempt, Journal, Problem, Repair, Store};
use crate::{Advance, advance, handoff, trees, work};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::{Result, now};
use serde_json::Value;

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
            work::dependents(probes, main, &park.checks, &versions, &mut journal)?;
            journal
        }
    };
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
    match candidate(probes, main, park, &journal, &versions)? {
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

fn candidate(
    probes: &Probes<'_>,
    main: &str,
    park: &Park,
    journal: &Journal,
    versions: &[(String, work::Version)],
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
        let base = if journal.joined.contains(dir) {
            // The join already reintroduced the parked contents. Recreate that
            // base so their reintroduction is not counted as part of the fix.
            match trees::joined_base(git, park, &version.base)? {
                Ok(base) => base,
                Err(problem) => return Ok(Err(problem)),
            }
        } else {
            version.base.clone()
        };
        let merged = trees::transfer(git, &base, &restored, &version.commit, false)?;
        if !merged.conflicts.is_empty() {
            return Ok(Err(Problem::conflict(
                &format!("目录 {dir} 的修复和放回内容有冲突"),
                &merged.conflicts,
            )));
        }
        tree = merged.tree;
    }
    let message = format!("放回已修好的落地\n\nAigit-Unpark: {}\n", park.id);
    let candidate = trees::commit(git, main, &tree, &message)?;
    match probes.rejects(&candidate, &park.checks) {
        Ok(None) => Ok(Ok(candidate)),
        Ok(Some(judge)) => Ok(Err(Problem::judge("放回以后编译仍没有通过判定", judge))),
        Err(err) => Ok(Err(Problem::new(&err.code, err.message, Value::Null))),
    }
}
