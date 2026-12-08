//! 名字交叉检查对称的一种：还在途的改动把名字整个删掉，主干上这个改动开始以后新写、现在还在的
//! 行在用它。这个改动一落地主干就坏，是它要办的事。
//!
//! “整个删掉”照改动这一边看：删掉的行里有、加的行里没有，最新一版的整棵树里除了主干上这些新写的
//! 行，别处再也没有它（没跟上主干时树里根本没有那几行，跟上了主干就是还没改到那几行）。
//! 主干上的那一行要是这个改动跟上主干后自己删了或改了，就不算还在用。

use crate::Result;
use crate::aigit::OpenChange;
use crate::diff::FileDiff;
use crate::git::Repo;
use crate::names::{clip, names_in, removed_names, within};
use crate::state::{Hit, Place};
use std::collections::{BTreeMap, HashMap, HashSet};

/// 对一个还在途的改动 `change`（它自己的改动 `diff`），看主干从它开始时的基线到现在（`main_diff`）
/// 新写的行，给出命中。
pub fn check(
    repo: &Repo,
    main: &str,
    change: &OpenChange,
    diff: &[FileDiff],
    main_diff: &[FileDiff],
) -> Result<Vec<Hit>> {
    // 这个改动删掉、没再写的名字，各记第一次删在哪个文件、哪一行。
    let removed_at = removed_names(diff);
    if removed_at.is_empty() {
        return Ok(vec![]);
    }
    let removed_lines: HashSet<(&str, &str)> = diff
        .iter()
        .flat_map(|f| f.removed.iter().map(|t| (f.path.as_str(), t.as_str())))
        .collect();
    // 主干新写的行里用到这些名字的：每个名字的这些行，和其中这个改动没删掉的。
    let mut main_lines: HashMap<&str, HashSet<(&str, &str)>> = HashMap::new();
    let mut live: BTreeMap<&str, (&str, u32, &str)> = BTreeMap::new();
    for f in main_diff {
        for (line, t) in &f.added {
            for n in names_in(t) {
                if !removed_at.contains_key(n) {
                    continue;
                }
                main_lines.entry(n).or_default().insert((&f.path, t));
                if !removed_lines.contains(&(f.path.as_str(), t.as_str())) {
                    live.entry(n).or_insert((&f.path, *line, t));
                }
            }
        }
    }
    if live.is_empty() {
        return Ok(vec![]);
    }
    // 最新一版的树里，名字只出现在主干新写的那些行上。
    let names: Vec<&str> = live.keys().copied().collect();
    let mut elsewhere = HashSet::new();
    for (path, text) in repo.lines_with(&change.commit, &names)? {
        for n in names_in(&text) {
            let on_main = main_lines
                .get(n)
                .is_some_and(|ls| ls.contains(&(path.as_str(), text.as_str())));
            if live.contains_key(n) && !on_main {
                elsewhere.insert(n.to_string());
            }
        }
    }
    let mut hits = Vec::new();
    for (n, (path, line, text)) in live {
        if elsewhere.contains(n) {
            continue;
        }
        let who = repo.who_on_main(&change.origin, main, Some(n), Some(path))?;
        let (file, gone_line) = removed_at[n];
        hits.push(Hit {
            kind: "name".into(),
            key: n.to_string(),
            change: change.id.clone(),
            other: who.and_then(|(_, c)| c),
            other_landed: true,
            at: Place {
                file: file.to_string(),
                line: 0,
                text: clip(gone_line),
            },
            other_at: Place {
                file: path.to_string(),
                line,
                text: clip(text),
            },
            within: Some(within(text, n).to_string()),
            deletes: true,
            ..Hit::default()
        });
    }
    Ok(hits)
}
