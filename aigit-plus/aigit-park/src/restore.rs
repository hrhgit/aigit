use crate::checks::{self, Facts};
use crate::history::Park;
use crate::state::{Attempt, Problem, Store};
use crate::{Advance, advance, trees, work};
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Result, now};
use serde_json::{Value, json};

pub enum Restore {
    Wait,
    Advance(Advance),
}

pub fn reconcile(
    git: &Git,
    client: &Client,
    store: &Store,
    facts: &Facts,
    park: &Park,
) -> Result<Restore> {
    let id = &park.id;
    let name = format!("{id}.json");
    let main = &facts.main;
    let mut journal = match store.read(&name)? {
        Some(journal) => journal,
        None => {
            let mut journal = work::reconstruct(git, client, park)?;
            let versions = work::versions(client)?;
            work::touched(git, &versions, &mut journal)?;
            work::dependents(git, main, &park.checks, &versions, &mut journal)?;
            journal
        }
    };
    if now() - journal.renewed >= 60 {
        work::occupy(store, id, &mut journal)?;
    }
    let tests = facts.tests_caused_by(&park.commit);
    if tests != journal.tests && (facts.last_tested.as_deref() == Some(main) || !tests.is_empty()) {
        journal.tests = tests;
        store.save(&name, &journal)?;
    }
    let versions = work::versions(client)?;
    let version = versions
        .iter()
        .find(|(dir, _)| journal.author.as_ref() == Some(dir))
        .map(|(_, version)| version);
    if version.is_none() && main == &park.commit {
        work::tell(git, id, &park.parked[0], &park.checks, &mut journal, None);
        store.save(&name, &journal)?;
        return Ok(Restore::Wait);
    }
    let commit = version.map(|version| version.commit.as_str());
    let problem = if let Some(last) = &journal.attempt
        && last.main == *main
        && last.version.as_deref() == commit
    {
        last.problem.clone()
    } else {
        match candidate(git, main, park, version)? {
            Ok(candidate) => match advance(git, client, &candidate)? {
                Advance::Landed => {
                    work::release(git, id, &journal, true)?;
                    store.forget(&name)?;
                    return Ok(Restore::Advance(Advance::Landed));
                }
                Advance::Moved => return Ok(Restore::Advance(Advance::Moved)),
            },
            Err(problem) => {
                journal.attempt = Some(Attempt {
                    main: main.clone(),
                    version: commit.map(str::to_owned),
                    problem: problem.clone(),
                });
                problem
            }
        }
    };
    work::tell(
        git,
        id,
        &park.parked[0],
        &park.checks,
        &mut journal,
        Some(&problem),
    );
    store.save(&name, &journal)?;
    Ok(Restore::Wait)
}

fn candidate(
    git: &Git,
    main: &str,
    park: &Park,
    version: Option<&work::Version>,
) -> Result<std::result::Result<String, Problem>> {
    let restored = trees::transfer(git, &park.commit, main, &park.parent, false)?;
    if !restored.conflicts.is_empty() {
        return Ok(Err(Problem::new(
            "conflict",
            "停下的内容和现在的主干有冲突",
            json!(restored.conflicts),
        )));
    }
    let mut tree = restored.tree;
    if let Some(version) = version {
        let restored = trees::commit(git, main, &tree, "aigit-park: 计算放回内容")?;
        // Transfer the recorded delta. The held author may never have
        // followed the other landings that made up the pre-park main.
        let merged = trees::transfer(git, &version.base, &restored, &version.commit, false)?;
        if !merged.conflicts.is_empty() {
            return Ok(Err(Problem::new(
                "conflict",
                "作者的新版本和放回内容有冲突",
                json!(merged.conflicts),
            )));
        }
        tree = merged.tree;
    }
    let message = format!("放回已修好的落地\n\nAigit-Unpark: {}\n", park.id);
    let candidate = trees::commit(git, main, &tree, &message)?;
    match checks::rejects(git, &candidate, &park.checks) {
        Ok(None) => Ok(Ok(candidate)),
        Ok(Some(judge)) => Ok(Err(Problem::new(
            "judge",
            "放回以后编译仍没有通过判定",
            judge,
        ))),
        Err(err) => Ok(Err(Problem::new(&err.code, err.message, Value::Null))),
    }
}
