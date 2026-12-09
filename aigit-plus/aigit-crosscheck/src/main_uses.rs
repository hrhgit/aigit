//! 名字交叉检查对称的一种：还在途的改动把名字整个删掉，主干上这个改动开始以后新写、现在还在的
//! 行在用它。这个改动一落地主干就坏，是它要办的事。
//!
//! “整个删掉”照改动这一边看：删掉的行里有、同语言加的行里没有，最新一版的整棵树里同语言范围内
//! 除了主干上这些新写的行，别处再也没有与之相容的定义或引用（没跟上主干时树里根本没有那几行，
//! 跟上了主干就是还没改到那几行）。主干上的那一行要是这个改动跟上主干后自己删了或改了，就不算还在用。
//!
//! 名字看依赖图：图知道的文件只算代码里的定义和引用，不知道的文件按同语言文本切（见 `code`）。
//! 主干上用它的是这个改动自己早先落地的版本时不算（一个改动分几次落地）。

use crate::Result;
use crate::aigit::OpenChange;
use crate::code;
use crate::diff::FileDiff;
use crate::git::Repo;
use crate::names::{RemovedName, clip, is_still_present, matches_removed, removed_names, use_rank};
use crate::resolve::{LangKey, PackageMap, RefInfo, lang_key};
use crate::state::{Hit, Place};
use aigit_graph::{Graph, RefForm, RefKind};
use std::collections::{BTreeMap, HashMap, HashSet};

/// 一个改动和它前后两棵树的图。
pub struct Side<'a> {
    pub change: &'a OpenChange,
    pub base: &'a Graph,
    pub tip: &'a Graph,
    pub diff: &'a [FileDiff],
}

/// 主干上新写的一处有效引用。
struct LiveUse<'a> {
    rank: u8,
    path: &'a str,
    line: u32,
    text: &'a str,
    within: &'static str,
    kind: Option<RefKind>,
    form: Option<RefForm>,
    qualifier: Option<String>,
}

type MainLines<'a> = HashMap<(LangKey, String), HashSet<(&'a str, &'a str)>>;
type LiveUses<'a> = BTreeMap<(String, String), (LangKey, LiveUse<'a>)>;

/// 对一个还在途的改动（它自己的改动 `side.diff`），看主干从它开始时的基线到现在（`main_diff`）
/// 新写的行，给出命中。
pub fn check(
    repo: &Repo,
    pkgs: &PackageMap,
    main: &str,
    main_graph: &Graph,
    side: &Side,
    main_diff: &[FileDiff],
) -> Result<Vec<Hit>> {
    let (change, diff) = (side.change, side.diff);
    let removed_at = removed_names(side.base, side.tip, diff);
    if removed_at.is_empty() {
        return Ok(vec![]);
    }
    let (main_lines, live) = collect_main_uses(pkgs, main_graph, side, main_diff, &removed_at);
    if live.is_empty() {
        return Ok(vec![]);
    }
    let mut hits = Vec::new();
    for ((_, n), (lang, u)) in live {
        let key = (lang, n.clone());
        let rem = &removed_at[&key];
        let rinfo = RefInfo {
            path: u.path,
            kind: u.kind,
            form: u.form,
            qualifier: u.qualifier.as_deref(),
        };
        let ignored = main_lines.get(&key);
        if is_still_present(
            repo,
            pkgs,
            side.base,
            side.tip,
            &change.commit,
            rem,
            &n,
            &rinfo,
            ignored,
        )? {
            continue;
        }
        // 主干上新写这一行的是这个改动自己早先落地的版本：不算。
        let Some(mut who) =
            repo.who_on_main_ident_except(&change.origin, main, &n, Some(u.path), &change.id)?
        else {
            continue;
        };
        if who.commit.is_none()
            && let Some(fallback) =
                repo.who_on_main_except(&change.origin, main, None, Some(u.path), &change.id)?
        {
            who = fallback;
        }
        let other_commit = who.commit.or_else(|| Some(main.to_string()));
        hits.push(Hit {
            kind: "name".into(),
            key: n,
            change: change.id.clone(),
            other: who.change,
            other_commit,
            other_landed: true,
            at: Place {
                file: rem.file.clone(),
                line: 0,
                text: clip(&rem.text),
            },
            other_at: Place {
                file: u.path.to_string(),
                line: u.line,
                text: clip(u.text),
            },
            within: Some(u.within.to_string()),
            deletes: true,
            ..Hit::default()
        });
    }
    Ok(hits)
}

fn collect_main_uses<'a>(
    pkgs: &PackageMap,
    main_graph: &Graph,
    side: &Side,
    main_diff: &'a [FileDiff],
    removed_at: &HashMap<(LangKey, String), RemovedName>,
) -> (MainLines<'a>, LiveUses<'a>) {
    let removed_lines: HashSet<(&str, &str)> = side
        .diff
        .iter()
        .flat_map(|f| f.removed.iter().map(|t| (f.path.as_str(), t.as_str())))
        .collect();
    let mut main_lines: MainLines<'a> = HashMap::new();
    let mut live: LiveUses<'a> = BTreeMap::new();
    for f in main_diff {
        let lang = lang_key(&f.path);
        for (line, t, names) in code::added_names(main_graph, f, false) {
            for n in names {
                let key = (lang.clone(), n.name.clone());
                let Some(rem) = removed_at.get(&key) else {
                    continue;
                };
                main_lines.entry(key).or_default().insert((&f.path, t));
                if !removed_lines.contains(&(f.path.as_str(), t)) {
                    let rinfo = RefInfo {
                        path: &f.path,
                        kind: n.kind,
                        form: n.form,
                        qualifier: n.qualifier.as_deref(),
                    };
                    if !matches_removed(pkgs, side.base, &n.name, rem, &rinfo) {
                        continue;
                    }
                    let rank = use_rank(&f.path, n.within, n.kind);
                    let live_key = (rem.file.clone(), n.name);
                    let replace = live.get(&live_key).is_none_or(|(_, cur)| rank > cur.rank);
                    if replace {
                        live.insert(
                            live_key,
                            (
                                lang.clone(),
                                LiveUse {
                                    rank,
                                    path: &f.path,
                                    line,
                                    text: t,
                                    within: n.within,
                                    kind: n.kind,
                                    form: n.form,
                                    qualifier: n.qualifier,
                                },
                            ),
                        );
                    }
                }
            }
        }
    }
    (main_lines, live)
}
