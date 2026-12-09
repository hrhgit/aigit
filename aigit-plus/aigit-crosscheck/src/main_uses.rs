//! 名字交叉检查对称的一种：还在途的改动把名字整个删掉，主干上这个改动开始以后新写、现在还在的
//! 行在用它。这个改动一落地主干就坏，是它要办的事。
//!
//! “整个删掉”照改动这一边看：删掉的行里有、加的行里没有，最新一版的整棵树里除了主干上这些新写的
//! 行，别处再也没有它（没跟上主干时树里根本没有那几行，跟上了主干就是还没改到那几行）。
//! 主干上的那一行要是这个改动跟上主干后自己删了或改了，就不算还在用。

//! 名字看依赖图：图知道的文件只算代码里的定义和引用，不知道的文件按文本切（见 `code`）。
//! 主干上用它的是这个改动自己早先落地的版本时不算（一个改动分几次落地）。

use crate::Result;
use crate::aigit::OpenChange;
use crate::code;
use crate::diff::FileDiff;
use crate::git::Repo;
use crate::names::{clip, deleted_defs_in, matches_deleted_defs, removed_names, use_rank};
use crate::resolve::{PackageMap, RefInfo};
use crate::state::{Hit, Place};
use aigit_graph::Graph;
use std::collections::{BTreeMap, HashMap, HashSet};

/// 一个改动和它前后两棵树的图。
pub struct Side<'a> {
    pub change: &'a OpenChange,
    pub base: &'a Graph,
    pub tip: &'a Graph,
    pub diff: &'a [FileDiff],
}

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
    // 这个改动删掉、没再写的名字，各记第一次删在哪个文件、哪一行，以及改前图里被删的定义。
    let removed_at = removed_names(side.base, side.tip, diff);
    if removed_at.is_empty() {
        return Ok(vec![]);
    }
    let (main_lines, live) = collect_main_uses(pkgs, main_graph, side, main_diff, &removed_at);
    if live.is_empty() {
        return Ok(vec![]);
    }
    // 最新一版的树的代码里，名字只出现在主干新写的那些行上。
    let names: Vec<&str> = live.keys().map(String::as_str).collect();
    let mut elsewhere = HashSet::new();
    for cl in code::code_lines(repo, side.tip, &change.commit, &names)? {
        for n in cl.names {
            let on_main = main_lines
                .get(&n)
                .is_some_and(|ls| ls.contains(&(cl.path.as_str(), cl.text.as_str())));
            if !on_main {
                elsewhere.insert(n);
            }
        }
    }
    let mut hits = Vec::new();
    for (n, (_, path, line, text, within)) in live {
        if elsewhere.contains(&n) {
            continue;
        }
        // 主干上新写这一行的是这个改动自己早先落地的版本：不算。
        let Some(other) =
            repo.who_on_main_ident_except(&change.origin, main, &n, Some(path), &change.id)?
        else {
            continue;
        };
        let gone = &removed_at[&n];
        hits.push(Hit {
            kind: "name".into(),
            key: n.clone(),
            change: change.id.clone(),
            other,
            other_landed: true,
            at: Place {
                file: gone.file.clone(),
                line: 0,
                text: clip(&gone.text),
            },
            other_at: Place {
                file: path.to_string(),
                line,
                text: clip(text),
            },
            within: Some(within.to_string()),
            deletes: true,
            ..Hit::default()
        });
    }
    Ok(hits)
}

type MainLines<'a> = HashMap<String, HashSet<(&'a str, &'a str)>>;
type LiveUses<'a> = BTreeMap<String, (u8, &'a str, u32, &'a str, &'static str)>;

fn collect_main_uses<'a>(
    pkgs: &PackageMap,
    main_graph: &Graph,
    side: &Side,
    main_diff: &'a [FileDiff],
    removed_at: &HashMap<String, Place>,
) -> (MainLines<'a>, LiveUses<'a>) {
    let diff = side.diff;
    let touched: HashSet<&str> = diff.iter().map(|f| f.path.as_str()).collect();
    let deleted_defs: HashMap<&str, Vec<_>> = removed_at
        .keys()
        .map(|n| (n.as_str(), deleted_defs_in(side.base, &touched, n)))
        .collect();
    let removed_lines: HashSet<(&str, &str)> = diff
        .iter()
        .flat_map(|f| f.removed.iter().map(|t| (f.path.as_str(), t.as_str())))
        .collect();
    // 主干新写的行里用到这些名字的：每个名字的这些行，和其中这个改动没删掉且与被删定义相容的。
    let mut main_lines: MainLines<'a> = HashMap::new();
    let mut live: LiveUses<'a> = BTreeMap::new();
    for f in main_diff {
        for (line, t, names) in code::added_names(main_graph, f, false) {
            for n in names {
                let Some(defs) = deleted_defs.get(n.name.as_str()) else {
                    continue;
                };
                main_lines
                    .entry(n.name.clone())
                    .or_default()
                    .insert((&f.path, t));
                if !removed_lines.contains(&(f.path.as_str(), t)) {
                    let rinfo = RefInfo {
                        path: &f.path,
                        kind: n.kind,
                        form: n.form,
                        qualifier: n.qualifier.as_deref(),
                    };
                    if !matches_deleted_defs(pkgs, side.base, &n.name, defs, &rinfo) {
                        continue;
                    }
                    let rank = use_rank(&f.path, n.within, n.kind);
                    let replace = live.get(&n.name).is_none_or(|cur| rank > cur.0);
                    if replace {
                        live.insert(n.name, (rank, &f.path, line, t, n.within));
                    }
                }
            }
        }
    }
    (main_lines, live)
}
