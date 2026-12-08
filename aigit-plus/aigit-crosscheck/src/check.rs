//! 一次检查：对主干和所有还开着的改动做两种检查，命中并进记录；开关打开时经 `aigit agent tell` 说。

use crate::aigit::{self, OpenChange};
use crate::diff::{self, FileDiff};
use crate::git::Repo;
use crate::state::{self, Hit, State};
use crate::{Result, main_uses, names, unique};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};

/// 哪些事件之后要检查一遍：有新版本、主干动了、改动结束。
pub const TRIGGERS: &[&str] = &["version", "landed", "main_advanced", "reverted", "closed"];

/// 一次检查的结果。
#[derive(Debug, Serialize)]
pub struct CheckReport {
    pub ok: bool,
    pub main: Option<String>,
    pub changes: usize,
    pub active: usize,
    /// 这次新出现的命中数。
    pub new: usize,
    pub problems: Vec<String>,
}

/// 检查一遍并记下。
pub fn run(repo: &Repo) -> Result<CheckReport> {
    let _lock = state::lock(repo)?;
    let mut st = state::load(repo);
    let main = repo.main_commit()?;
    let changes = match &main {
        Some(_) => aigit::open_changes(repo)?,
        None => vec![],
    };
    let (found, problems) = match &main {
        Some(m) => find(repo, m, &changes)?,
        None => (vec![], vec![]),
    };
    let new = state::merge(&mut st, found);
    st.checked_main = main.clone();
    st.checked_at = Some(crate::now());
    st.problems = problems.clone();
    if repo.config_bool("aigit-crosscheck.tell", true)? {
        tell_all(repo, &mut st, &changes);
    }
    state::save(repo, &st)?;
    Ok(CheckReport {
        ok: true,
        main,
        changes: changes.len(),
        active: st.hits.iter().filter(|h| h.active).count(),
        new: new.len(),
        problems,
    })
}

/// 两种检查，给出这一次找到的全部命中。
fn find(repo: &Repo, main: &str, changes: &[OpenChange]) -> Result<(Vec<Hit>, Vec<String>)> {
    let diffs: Vec<Vec<FileDiff>> = changes
        .iter()
        .map(|c| Ok(diff::parse(&repo.diff(&c.base, &c.commit)?)))
        .collect::<Result<_>>()?;
    let mut hits = name_hits(repo, main, changes, &diffs)?;

    let (rules, problems) = unique::load_rules(repo)?;
    for rule in &rules {
        let main_keys = unique::keys_in_tree(repo, main, rule)?;
        let sides = changes
            .iter()
            .zip(&diffs)
            .map(|(c, d)| {
                Ok(unique::Side {
                    change: &c.id,
                    origin: &c.origin,
                    created: c.created,
                    keys: unique::keys_in_change(repo, d, &c.base, &c.commit, rule)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        hits.extend(unique::check(repo, rule, main, &main_keys, &sides)?);
    }
    Ok((hits, problems))
}

fn name_hits(
    repo: &Repo,
    main: &str,
    changes: &[OpenChange],
    diffs: &[Vec<FileDiff>],
) -> Result<Vec<Hit>> {
    // 主干从每个改动开始时的基线到现在的改动，同一个基线只算一次。
    let mut main_diffs: HashMap<&str, Vec<FileDiff>> = HashMap::new();
    for c in changes {
        if c.origin != main && !main_diffs.contains_key(c.origin.as_str()) {
            main_diffs.insert(&c.origin, diff::parse(&repo.diff(&c.origin, main)?));
        }
    }
    // 还在途的改动删掉的名字，主干上它开始以后新写的行还在用。
    let mut hits = Vec::new();
    for (c, d) in changes.iter().zip(diffs) {
        if let Some(md) = main_diffs.get(c.origin.as_str()) {
            hits.extend(main_uses::check(repo, main, c, d, md)?);
        }
    }
    let uses: Vec<_> = diffs.iter().map(|d| names::uses(d)).collect();
    if uses.iter().all(HashMap::is_empty) {
        return Ok(hits);
    }
    // 每个还开着的改动整个删掉的名字。
    let gone: Vec<_> = changes
        .iter()
        .zip(diffs)
        .map(|(c, d)| names::gone(repo, d, &c.commit))
        .collect::<Result<_>>()?;
    // 主干从每个改动开始时的基线到现在整个删掉的名字。
    let mut main_gone: HashMap<&str, HashMap<String, String>> = HashMap::new();
    for (origin, d) in &main_diffs {
        main_gone.insert(origin, names::gone(repo, d, main)?);
    }
    let empty = HashMap::new();
    for (i, u) in changes.iter().enumerate() {
        if uses[i].is_empty() {
            continue;
        }
        let mut deleters = vec![names::Deleter {
            change: None,
            main_range: Some((&u.origin, main)),
            gone: main_gone.get(u.origin.as_str()).unwrap_or(&empty),
        }];
        for (j, d) in changes.iter().enumerate() {
            if j != i {
                deleters.push(names::Deleter {
                    change: Some(&d.id),
                    main_range: None,
                    gone: &gone[j],
                });
            }
        }
        let user = names::User {
            change: &u.id,
            origin: &u.origin,
            uses: &uses[i],
        };
        hits.extend(names::check(repo, &user, &deleters)?);
    }
    Ok(hits)
}

/// 给人和 agent 看的一句话。
pub fn describe(h: &Hit) -> String {
    if h.kind == "unique" {
        unique::describe(h)
    } else {
        names::describe(h)
    }
}

/// 开关打开时：每个有命中的目录说一遍（另一方已经落地就是要办的事，否则附注），没有了就撤掉。
/// 同样的话再说一次不会重复送（见 `aigit agent tell`）。
fn tell_all(repo: &Repo, st: &mut State, changes: &[OpenChange]) {
    let mut told = Vec::new();
    for c in changes {
        let Some(dir) = &c.dir else { continue };
        let mine: Vec<&Hit> = st
            .hits
            .iter()
            .filter(|h| h.active && h.change == c.id)
            .collect();
        if mine.is_empty() {
            continue;
        }
        let todo = mine.iter().any(|h| h.other_landed);
        let paths: Vec<String> = mine
            .iter()
            .map(|h| h.at.file.clone())
            .filter(|f| !f.is_empty())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut text =
            String::from("aigit-crosscheck：你的改动可能和别人的撞上了（没碰同一个文件）：");
        for h in &mine {
            text.push_str("\n- ");
            text.push_str(&describe(h));
        }
        // 话是看这个改动最新一版得出的：目录又记了新版本、这里还没重新查过时，aigit-agent 先不说。
        let words = aigit::Words {
            text: &text,
            version: &c.commit,
            todo,
            paths: &paths,
        };
        if aigit::tell(repo, dir, Some(words)) {
            told.push(dir.clone());
        }
    }
    for dir in &st.told {
        if !told.contains(dir) {
            aigit::tell(repo, dir, None);
        }
    }
    st.told = told;
}
