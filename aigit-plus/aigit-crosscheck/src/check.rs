//! 一次检查：对主干和所有还开着的改动做两种检查，命中并进记录；开关打开时经 `aigit agent tell` 说。

use crate::aigit::{self, OpenChange};
use crate::code::Trees;
use crate::diff::{self, FileDiff};
use crate::git::Repo;
use crate::resolve::PackageMap;
use crate::state::{self, Hit};
use crate::{Result, main_uses, names, signature, tell, unique};
use aigit_graph::{Graph, SignatureChange, diff_signatures};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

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
    let (mut st, quarantined) = state::load(repo, true)?;
    let has_main = repo.main_commit()?.is_some();
    let changes = if has_main {
        aigit::open_changes(repo)?
    } else {
        vec![]
    };
    // 列出改动之后再读一次主干，避免并发落地使某个改动的起点新于 `main`。
    let main = if has_main { repo.main_commit()? } else { None };
    let (found, problems) = match &main {
        Some(m) => find(repo, m, &changes)?,
        None => (vec![], vec![]),
    };
    let new = state::merge(&mut st, found);
    let now = crate::now();
    st.checked_main = main.clone();
    st.checked_at = Some(now);
    let active_problems: HashSet<&str> = problems.iter().map(String::as_str).collect();
    st.problem_since
        .retain(|p, _| active_problems.contains(p.as_str()));
    for p in &problems {
        st.problem_since.entry(p.clone()).or_insert(now);
    }
    st.problems = problems.clone();
    let tell_enabled = repo.config_bool("aigit-crosscheck.tell", true)?;
    tell::sync(repo, &mut st, &changes, quarantined, tell_enabled)?;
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

/// 三种检查（名字、签名、唯一编号），给出这一次找到的全部命中。
fn find(repo: &Repo, main: &str, changes: &[OpenChange]) -> Result<(Vec<Hit>, Vec<String>)> {
    let diffs: Vec<Vec<FileDiff>> = changes
        .iter()
        .map(|c| Ok(diff::parse(&repo.diff(&c.base, &c.commit)?)))
        .collect::<Result<_>>()?;
    let mut hits = if changes.is_empty() {
        vec![]
    } else {
        let mut trees = Trees::new(repo, main)?;
        name_hits(repo, main, &mut trees, changes, &diffs)?
    };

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

/// 一个在途改动的三棵树的图：基线、最新一版、开始时的基线。
struct Graphs {
    base: Rc<Graph>,
    tip: Rc<Graph>,
    origin: Rc<Graph>,
}

/// 名字和签名两种交叉检查，都看依赖图。
fn name_hits(
    repo: &Repo,
    main: &str,
    trees: &mut Trees,
    changes: &[OpenChange],
    diffs: &[Vec<FileDiff>],
) -> Result<Vec<Hit>> {
    let main_graph = trees.get(main)?;
    let pkgs = PackageMap::build(repo, main, &main_graph);
    let graphs: Vec<Graphs> = changes
        .iter()
        .map(|c| {
            Ok(Graphs {
                base: trees.get(&c.base)?,
                tip: trees.get(&c.commit)?,
                origin: trees.get(&c.origin)?,
            })
        })
        .collect::<Result<_>>()?;
    // 主干从每个改动开始时的基线到现在的改动，同一个基线只算一次。
    let mut main_diffs: HashMap<&str, Vec<FileDiff>> = HashMap::new();
    for c in changes {
        if c.origin != main && !main_diffs.contains_key(c.origin.as_str()) {
            main_diffs.insert(&c.origin, diff::parse(&repo.diff(&c.origin, main)?));
        }
    }
    // 每个在途改动改了签名的定义。
    let sigs: Vec<Vec<SignatureChange>> = graphs
        .iter()
        .map(|g| diff_signatures(&g.base, &g.tip))
        .collect();
    let mut hits = collect_main_user_hits(
        repo,
        &pkgs,
        main,
        &main_graph,
        changes,
        &graphs,
        diffs,
        &main_diffs,
        &sigs,
    )?;
    let uses: Vec<_> = diffs
        .iter()
        .zip(&graphs)
        .map(|(d, g)| names::uses_all(&g.tip, d))
        .collect();
    if uses.iter().all(HashMap::is_empty) {
        return Ok(hits);
    }
    hits.extend(collect_in_flight_user_hits(
        repo,
        &pkgs,
        main,
        &main_graph,
        trees,
        changes,
        &graphs,
        diffs,
        &main_diffs,
        &sigs,
        &uses,
    )?);
    Ok(hits)
}

#[allow(clippy::too_many_arguments)]
fn collect_main_user_hits(
    repo: &Repo,
    pkgs: &PackageMap,
    main: &str,
    main_graph: &Graph,
    changes: &[OpenChange],
    graphs: &[Graphs],
    diffs: &[Vec<FileDiff>],
    main_diffs: &HashMap<&str, Vec<FileDiff>>,
    sigs: &[Vec<SignatureChange>],
) -> Result<Vec<Hit>> {
    let mut hits = Vec::new();
    for (i, c) in changes.iter().enumerate() {
        let Some(md) = main_diffs.get(c.origin.as_str()) else {
            continue;
        };
        let side = main_uses::Side {
            change: c,
            base: &graphs[i].base,
            tip: &graphs[i].tip,
            diff: &diffs[i],
        };
        hits.extend(main_uses::check(repo, pkgs, main, main_graph, &side, md)?);
        hits.extend(signature::main_user_hits(
            repo, pkgs, main, main_graph, c, &sigs[i], &diffs[i], md,
        )?);
    }
    Ok(hits)
}

#[allow(clippy::too_many_arguments)]
fn collect_in_flight_user_hits(
    repo: &Repo,
    pkgs: &PackageMap,
    main: &str,
    main_graph: &Graph,
    trees: &mut Trees,
    changes: &[OpenChange],
    graphs: &[Graphs],
    diffs: &[Vec<FileDiff>],
    main_diffs: &HashMap<&str, Vec<FileDiff>>,
    sigs: &[Vec<SignatureChange>],
    uses: &[HashMap<String, Vec<names::Use>>],
) -> Result<Vec<Hit>> {
    let gone: Vec<_> = changes
        .iter()
        .zip(diffs)
        .zip(graphs)
        .map(|((c, d), g)| names::gone(repo, &g.base, &g.tip, d, &c.commit))
        .collect::<Result<_>>()?;
    let mut main_gone: HashMap<&str, HashMap<String, names::GoneName>> = HashMap::new();
    let mut main_sigs: HashMap<&str, Vec<SignatureChange>> = HashMap::new();
    for (origin, d) in main_diffs {
        let og = trees.get(origin)?;
        main_gone.insert(origin, names::gone(repo, &og, main_graph, d, main)?);
        main_sigs.insert(origin, diff_signatures(&og, main_graph));
    }
    let empty = HashMap::new();
    let mut hits = Vec::new();
    for (i, u) in changes.iter().enumerate() {
        if uses[i].is_empty() {
            continue;
        }
        let mut deleters = vec![names::Deleter {
            change: None,
            main_range: Some((&u.origin, main)),
            gone: main_gone.get(u.origin.as_str()).unwrap_or(&empty),
        }];
        let mut changers = vec![signature::Changer {
            change: None,
            sigs: main_sigs.get(u.origin.as_str()).map_or(&[], Vec::as_slice),
        }];
        for (j, d) in changes.iter().enumerate() {
            if j != i {
                deleters.push(names::Deleter {
                    change: Some(&d.id),
                    main_range: None,
                    gone: &gone[j],
                });
                changers.push(signature::Changer {
                    change: Some(d),
                    sigs: &sigs[j],
                });
            }
        }
        let user = names::User {
            change: &u.id,
            origin: &u.origin,
            origin_graph: &graphs[i].origin,
            uses: &uses[i],
        };
        hits.extend(names::check(repo, pkgs, &user, &deleters)?);
        let user = signature::User {
            change: u,
            uses: &uses[i],
            tip: &graphs[i].tip,
        };
        hits.extend(signature::user_hits(repo, pkgs, main, &user, &changers)?);
    }
    Ok(hits)
}

/// 给人和 agent 看的一句话。
pub fn describe(h: &Hit) -> String {
    if h.kind == "unique" {
        unique::describe(h)
    } else if h.kind == "signature" {
        signature::describe(h)
    } else {
        names::describe(h)
    }
}

/// 哪些路径是纯文档/散文，不拿名字交叉检查去打断 agent。
pub(crate) fn is_doc_path(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "md" | "markdown" | "rst" | "adoc" | "asciidoc" | "txt" | "org"
    )
}

/// 一条命中是否应该经 `aigit agent tell` 提醒 agent：
/// 唯一编号命中总是提醒；名字命中过滤掉注释、字符串和文档文件，避免把 `--todo` 发给误报。
pub fn should_tell(h: &Hit) -> bool {
    if h.kind != "name" {
        return true;
    }
    if matches!(h.within.as_deref(), Some("comment" | "string")) {
        return false;
    }
    let use_file = if h.deletes {
        &h.other_at.file
    } else {
        &h.at.file
    };
    !is_doc_path(use_file)
}
