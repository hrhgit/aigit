//! 一次检查：对主干和所有还开着的改动做两种检查，命中并进记录；开关打开时经 `aigit agent tell` 说。

use crate::aigit::{self, OpenChange};
use crate::code::Trees;
use crate::diff::{self, FileDiff};
use crate::git::Repo;
use crate::resolve::{LangKey, PackageMap, lang_key};
use crate::state::{self, Hit};
use crate::{Result, main_uses, names, peer, signature, tell, unique};
use aigit_graph::{Graph, Lang, RefKind, SignatureChange, diff_signatures};
use serde::Serialize;
use std::cell::OnceCell;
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
    Ok(run_inner(repo, false)?.expect("unconditional check returns report"))
}

/// 仅在插件仍登记于 `aigit.onEvent` 时持锁检查并记下，避免与并发 `uninstall` 竞态重发提醒。
pub fn run_if_installed(repo: &Repo) -> Result<Option<CheckReport>> {
    run_inner(repo, true)
}

fn run_inner(repo: &Repo, require_installed: bool) -> Result<Option<CheckReport>> {
    let _lock = state::lock(repo)?;
    if require_installed && !repo.on_event(crate::NAME)? {
        return Ok(None);
    }
    let (mut st, quarantined) = state::load(repo, true)?;
    let initial_main = repo.main_commit()?;
    let changes = if initial_main.is_some() {
        aigit::open_changes(repo)?
    } else {
        vec![]
    };
    // 列出改动之后再读一次主干，避免并发落地使某个改动的起点新于 `main`。
    let main = if changes.is_empty() {
        initial_main
    } else {
        repo.main_commit()?
    };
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
    Ok(Some(CheckReport {
        ok: true,
        main,
        changes: changes.len(),
        active: st.hits.iter().filter(|h| h.active).count(),
        new: new.len(),
        problems,
    }))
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
    peer::attach_dirs(&mut hits, changes);
    Ok((hits, problems))
}

/// 一个改动的 diff 形态摘要：用于跳过不必要的基线/最新一版/起点建图与 diff。
#[derive(Clone, Copy)]
struct DiffShape {
    has_graph_files: bool,
    has_added: bool,
    has_removed: bool,
    may_change_sig: bool,
}

impl DiffShape {
    fn of(files: &[FileDiff]) -> Self {
        let mut s = Self {
            has_graph_files: false,
            has_added: false,
            has_removed: false,
            may_change_sig: false,
        };
        for f in files {
            let known_lang = Lang::from_path(&f.path).is_some();
            s.has_graph_files |= known_lang;
            s.has_added |= !f.added.is_empty();
            s.has_removed |= !f.removed.is_empty();
            s.may_change_sig |= known_lang && !f.added_file && !f.deleted_file;
        }
        s
    }
}

/// 名字和签名交叉检查的按需上下文：图、主干 diff 和 `PackageMap` 都在真正用到时才算。
struct CheckEnv<'a> {
    repo: &'a Repo,
    main: &'a str,
    main_graph: Rc<Graph>,
    trees: &'a mut Trees,
    pkgs: OnceCell<PackageMap>,
    main_diffs: HashMap<String, Vec<FileDiff>>,
}

impl<'a> CheckEnv<'a> {
    fn new(repo: &'a Repo, main: &'a str, trees: &'a mut Trees) -> Result<Self> {
        let main_graph = trees.get(main)?;
        Ok(Self {
            repo,
            main,
            main_graph,
            trees,
            pkgs: OnceCell::new(),
            main_diffs: HashMap::new(),
        })
    }

    fn pkgs(&self) -> &PackageMap {
        self.pkgs
            .get_or_init(|| PackageMap::build(self.repo, self.main, &self.main_graph))
    }

    fn main_diff(&mut self, origin: &str) -> Result<&[FileDiff]> {
        if !self.main_diffs.contains_key(origin) {
            let parsed = diff::parse(&self.repo.diff(origin, self.main)?);
            self.main_diffs.insert(origin.to_string(), parsed);
        }
        Ok(self.main_diffs[origin].as_slice())
    }

    fn base_graph(&mut self, c: &OpenChange) -> Result<Rc<Graph>> {
        self.trees.get(&c.base)
    }

    /// 改动没碰任何图支持语言的文件时，最新一版与基线在图上等价，复用基线图即可。
    fn tip_graph(&mut self, c: &OpenChange, shape: DiffShape) -> Result<Rc<Graph>> {
        if !shape.has_graph_files {
            return self.trees.get(&c.base);
        }
        self.trees.get_from(&c.commit, &c.base)
    }

    fn origin_graph(&mut self, c: &OpenChange) -> Result<Rc<Graph>> {
        self.trees.get_from(&c.origin, &c.base)
    }
}

/// 名字和签名两种交叉检查，都看依赖图；各改动的基线/最新一版/起点图与主干 diff 均按需构建。
pub fn name_hits(
    repo: &Repo,
    main: &str,
    trees: &mut Trees,
    changes: &[OpenChange],
    diffs: &[Vec<FileDiff>],
) -> Result<Vec<Hit>> {
    let mut env = CheckEnv::new(repo, main, trees)?;
    let shapes: Vec<DiffShape> = diffs.iter().map(|d| DiffShape::of(d)).collect();
    let uses = collect_uses(&mut env, changes, diffs, &shapes)?;
    let user_count = uses.iter().filter(|u| !u.is_empty()).count();
    let sigs = collect_sigs(&mut env, changes, &shapes, &uses, user_count)?;

    let mut hits = collect_main_user_hits(&mut env, changes, diffs, &shapes, &sigs)?;
    if user_count == 0 {
        return Ok(hits);
    }
    hits.extend(collect_in_flight_user_hits(
        &mut env, changes, diffs, &shapes, &sigs, &uses, user_count,
    )?);
    Ok(hits)
}

fn other_has_uses(user_count: usize, self_uses: &HashMap<String, Vec<names::Use>>) -> bool {
    user_count > usize::from(!self_uses.is_empty())
}

fn collect_uses(
    env: &mut CheckEnv<'_>,
    changes: &[OpenChange],
    diffs: &[Vec<FileDiff>],
    shapes: &[DiffShape],
) -> Result<Vec<HashMap<String, Vec<names::Use>>>> {
    let mut uses = Vec::with_capacity(changes.len());
    for ((c, d), &shape) in changes.iter().zip(diffs).zip(shapes) {
        if !shape.has_added {
            uses.push(HashMap::new());
            continue;
        }
        if !shape.has_graph_files {
            // 非图文件全部走文本切分，直接借主干图（不触发基线/最新一版建图）。
            uses.push(names::uses_all(&env.main_graph, d));
            continue;
        }
        // 滞后改动若后续也需要 base 图，先建 base 再由 base 增量算 tip，避免从主干重复 diff。
        if c.base != env.main
            && (shape.has_removed
                || (shape.may_change_sig && (c.origin != env.main || changes.len() > 1)))
        {
            env.base_graph(c)?;
        }
        let tip = env.tip_graph(c, shape)?;
        uses.push(names::uses_all(&tip, d));
    }
    Ok(uses)
}

fn collect_sigs(
    env: &mut CheckEnv<'_>,
    changes: &[OpenChange],
    shapes: &[DiffShape],
    uses: &[HashMap<String, Vec<names::Use>>],
    user_count: usize,
) -> Result<Vec<Vec<SignatureChange>>> {
    let mut sigs = Vec::with_capacity(changes.len());
    for ((c, &shape), u) in changes.iter().zip(shapes).zip(uses) {
        if !shape.may_change_sig || (c.origin == env.main && !other_has_uses(user_count, u)) {
            sigs.push(Vec::new());
            continue;
        }
        let base = env.base_graph(c)?;
        let tip = env.tip_graph(c, shape)?;
        sigs.push(diff_signatures(&base, &tip));
    }
    Ok(sigs)
}

fn collect_main_user_hits(
    env: &mut CheckEnv<'_>,
    changes: &[OpenChange],
    diffs: &[Vec<FileDiff>],
    shapes: &[DiffShape],
    sigs: &[Vec<SignatureChange>],
) -> Result<Vec<Hit>> {
    let mut hits = Vec::new();
    for (i, c) in changes.iter().enumerate() {
        if c.origin == env.main {
            continue;
        }
        let shape = shapes[i];
        let has_removed_names = if !shape.has_removed {
            false
        } else if shape.has_graph_files {
            let base = env.base_graph(c)?;
            let tip = env.tip_graph(c, shape)?;
            !names::removed_names(&base, &tip, &diffs[i]).is_empty()
        } else {
            !names::removed_names(&env.main_graph, &env.main_graph, &diffs[i]).is_empty()
        };
        if !has_removed_names && sigs[i].is_empty() {
            continue;
        }
        let (base, tip) = if has_removed_names {
            (Some(env.base_graph(c)?), Some(env.tip_graph(c, shape)?))
        } else {
            (None, None)
        };
        let md = env.main_diff(&c.origin)?.to_vec();
        let main_graph = env.main_graph.clone();
        let pkgs = env.pkgs();
        if let (Some(base), Some(tip)) = (base, tip) {
            let side = main_uses::Side {
                change: c,
                base: &base,
                tip: &tip,
                diff: &diffs[i],
            };
            hits.extend(main_uses::check(
                env.repo,
                pkgs,
                env.main,
                &main_graph,
                &side,
                &md,
            )?);
        }
        if !sigs[i].is_empty() {
            hits.extend(signature::main_user_hits(
                env.repo,
                pkgs,
                env.main,
                &main_graph,
                c,
                &sigs[i],
                &diffs[i],
                &md,
            )?);
        }
    }
    Ok(hits)
}

type RemovedMap = HashMap<(LangKey, String), names::RemovedName>;

struct InFlightRemoved {
    base: Rc<Graph>,
    tip: Rc<Graph>,
    removed: RemovedMap,
}

#[allow(clippy::too_many_arguments)]
fn collect_in_flight_user_hits(
    env: &mut CheckEnv<'_>,
    changes: &[OpenChange],
    diffs: &[Vec<FileDiff>],
    shapes: &[DiffShape],
    sigs: &[Vec<SignatureChange>],
    uses: &[HashMap<String, Vec<names::Use>>],
    user_count: usize,
) -> Result<Vec<Hit>> {
    let removed = collect_in_flight_removed(env, changes, diffs, shapes, uses, user_count)?;
    let (main_removed, main_sigs) = collect_main_deletions_and_sigs(env, changes, uses)?;
    let main_graph = env.main_graph.clone();
    let mut hits = Vec::new();
    for (i, u) in changes.iter().enumerate() {
        if uses[i].is_empty() {
            continue;
        }
        let mut deleters = Vec::new();
        if let Some((og, rem)) = main_removed.get(u.origin.as_str()) {
            deleters.push(names::Deleter {
                change: None,
                main_range: Some((&u.origin, env.main)),
                base_graph: og,
                tip_graph: &main_graph,
                tip_commit: env.main,
                removed: rem,
            });
        }
        let mut changers = vec![signature::Changer {
            change: None,
            sigs: main_sigs.get(u.origin.as_str()).map_or(&[], Vec::as_slice),
        }];
        for (j, d) in changes.iter().enumerate() {
            if j != i {
                if let Some(ir) = &removed[j] {
                    deleters.push(names::Deleter {
                        change: Some(&d.id),
                        main_range: None,
                        base_graph: &ir.base,
                        tip_graph: &ir.tip,
                        tip_commit: &d.commit,
                        removed: &ir.removed,
                    });
                }
                changers.push(signature::Changer {
                    change: Some(d),
                    sigs: &sigs[j],
                });
            }
        }
        let has_name_cand = deleters.iter().any(|d| {
            d.removed.keys().any(|(lang, k)| {
                uses[i]
                    .get(k)
                    .is_some_and(|list| list.iter().any(|u| lang_key(&u.place.file) == *lang))
            })
        });
        if has_name_cand {
            let origin_graph = env.origin_graph(u)?;
            let pkgs = env.pkgs();
            let user = names::User {
                change: &u.id,
                origin: &u.origin,
                origin_graph: &origin_graph,
                uses: &uses[i],
            };
            hits.extend(names::check(env.repo, pkgs, &user, &deleters)?);
        }
        let has_sig_cand = changers
            .iter()
            .any(|ch| ch.sigs.iter().any(|sc| uses[i].contains_key(&sc.name)));
        if has_sig_cand {
            let tip = env.tip_graph(u, shapes[i])?;
            let pkgs = env.pkgs();
            let user = signature::User {
                change: u,
                uses: &uses[i],
                tip: &tip,
            };
            hits.extend(signature::user_hits(
                env.repo, pkgs, env.main, &user, &changers,
            )?);
        }
    }
    Ok(hits)
}

fn collect_in_flight_removed(
    env: &mut CheckEnv<'_>,
    changes: &[OpenChange],
    diffs: &[Vec<FileDiff>],
    shapes: &[DiffShape],
    uses: &[HashMap<String, Vec<names::Use>>],
    user_count: usize,
) -> Result<Vec<Option<InFlightRemoved>>> {
    let mut out = Vec::with_capacity(changes.len());
    for (j, c) in changes.iter().enumerate() {
        if !shapes[j].has_removed || !other_has_uses(user_count, &uses[j]) {
            out.push(None);
            continue;
        }
        let wanted: HashSet<(LangKey, &str)> = uses
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != j)
            .flat_map(|(_, u)| {
                u.iter().flat_map(|(k, list)| {
                    list.iter()
                        .map(move |it| (lang_key(&it.place.file), k.as_str()))
                })
            })
            .collect();
        if !removed_mentions_any_in_lang(&diffs[j], &wanted) {
            out.push(None);
            continue;
        }
        let base = env.base_graph(c)?;
        let tip = env.tip_graph(c, shapes[j])?;
        let mut removed = names::removed_names(&base, &tip, &diffs[j]);
        removed.retain(|(lang, name), _| wanted.contains(&(lang.clone(), name.as_str())));
        if removed.is_empty() {
            out.push(None);
        } else {
            out.push(Some(InFlightRemoved { base, tip, removed }));
        }
    }
    Ok(out)
}

type MainOriginData = (
    HashMap<String, (Rc<Graph>, RemovedMap)>,
    HashMap<String, Vec<SignatureChange>>,
);

/// 只对确有在途改动作为使用方的非主干 `origin`，按需计算主干删除的名字与签名变化。
fn collect_main_deletions_and_sigs(
    env: &mut CheckEnv<'_>,
    changes: &[OpenChange],
    uses: &[HashMap<String, Vec<names::Use>>],
) -> Result<MainOriginData> {
    let mut by_origin: HashMap<&str, (&str, Vec<usize>)> = HashMap::new();
    for (i, c) in changes.iter().enumerate() {
        if uses[i].is_empty() || c.origin == env.main {
            continue;
        }
        by_origin
            .entry(c.origin.as_str())
            .or_insert_with(|| (c.base.as_str(), Vec::new()))
            .1
            .push(i);
    }
    let main_graph = env.main_graph.clone();
    let mut main_removed = HashMap::new();
    let mut main_sigs = HashMap::new();
    for (origin, (near_base, idxs)) in by_origin {
        let mut wanted_by_lang: HashSet<(LangKey, &str)> = HashSet::new();
        let mut has_sig_candidate = false;
        for &i in &idxs {
            for (name, list) in &uses[i] {
                for u in list {
                    wanted_by_lang.insert((lang_key(&u.place.file), name.as_str()));
                }
                if !has_sig_candidate
                    && main_graph.has_def(name)
                    && list
                        .iter()
                        .any(|u| matches!(u.kind, Some(k) if k != RefKind::Import))
                {
                    has_sig_candidate = true;
                }
            }
        }
        let mut origin_graph: Option<Rc<Graph>> = None;
        if !wanted_by_lang.is_empty() {
            let md = env.main_diff(origin)?.to_vec();
            if removed_mentions_any_in_lang(&md, &wanted_by_lang) {
                let og = env.trees.get_from(origin, near_base)?;
                let mut rem = names::removed_names(&og, &main_graph, &md);
                rem.retain(|(lang, name), _| {
                    wanted_by_lang.contains(&(lang.clone(), name.as_str()))
                });
                if !rem.is_empty() {
                    main_removed.insert(origin.to_string(), (og.clone(), rem));
                }
                origin_graph = Some(og);
            }
        }
        if has_sig_candidate {
            let og = match origin_graph {
                Some(g) => g,
                None => env.trees.get_from(origin, near_base)?,
            };
            let s = diff_signatures(&og, &main_graph);
            if !s.is_empty() {
                main_sigs.insert(origin.to_string(), s);
            }
        }
    }
    Ok((main_removed, main_sigs))
}

fn removed_mentions_any_in_lang(files: &[FileDiff], wanted: &HashSet<(LangKey, &str)>) -> bool {
    files.iter().any(|f| {
        if f.removed.is_empty() {
            return false;
        }
        let lang = lang_key(&f.path);
        f.removed
            .iter()
            .any(|line| names::names_in(line).any(|tok| wanted.contains(&(lang.clone(), tok))))
    })
}

/// 给人和 agent 看的一句话。
pub fn describe(h: &Hit) -> String {
    describe_with(h, &[])
}

/// 给人和 agent 看的一句话，按全量目录表消除重名目录歧义。
pub fn describe_with(h: &Hit, all_dirs: &[&str]) -> String {
    if h.kind == "unique" {
        unique::describe(h, all_dirs)
    } else if h.kind == "signature" {
        signature::describe(h, all_dirs)
    } else {
        names::describe(h, all_dirs)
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
