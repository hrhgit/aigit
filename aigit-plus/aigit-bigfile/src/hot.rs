//! 热点：撞上时再试合一次，看冲突标记落在哪一段，归类；按文件数热度。

use crate::config::Config;
use crate::git::Repo;
use crate::outline;
use crate::state::{Hit, State, pair_key};
use std::collections::{BTreeMap, BTreeSet};

pub const TAIL: &str = "tail";
pub const SAME: &str = "same";
pub const SCATTERED: &str = "scattered";

/// 每一类的改法。
pub fn advice(kind: &str) -> &'static str {
    match kind {
        TAIL => {
            "按主题拆，新东西各进各的文件。只往末尾加的清单文件（更新记录这类），也可以在 `.gitattributes` 里写 `merge=union`，aigit 合并时照用"
        }
        SAME => "拆文件没用。清单一项一行、按名字排，能按目录收集就不手写；大函数拆开",
        _ => "按主题拆文件",
    }
}

struct Hunk {
    start: usize,
    end: usize,
    base_len: usize,
}

/// 从 diff3 样子的合并结果归类：（类，段落，是不是两边都只插了几行）。
pub fn classify(merged: &str, doc: bool) -> (String, Option<String>, bool) {
    let lines: Vec<&str> = merged.lines().collect();
    let mut hunks = Vec::new();
    let mut inside = vec![false; lines.len()];
    let mut open: Option<(usize, usize, bool)> = None; // (开始，基础那段的行数，正在基础那段)
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("<<<<<<<") {
            open = Some((i, 0, false));
        } else if let Some((start, base_len, in_base)) = open.as_mut() {
            if line.starts_with("|||||||") {
                *in_base = true;
            } else if line.starts_with("=======") {
                *in_base = false;
            } else if line.starts_with(">>>>>>>") {
                hunks.push(Hunk {
                    start: *start,
                    end: i,
                    base_len: *base_len,
                });
                inside[*start..=i].iter_mut().for_each(|x| *x = true);
                open = None;
            } else if *in_base {
                *base_len += 1;
            }
        }
    }
    let Some(last) = hunks.last() else {
        return ("unknown".into(), None, false);
    };
    let inserts = hunks.iter().all(|h| h.base_len == 0);
    let at_end = lines[last.end + 1..].iter().all(|l| l.trim().is_empty());
    if inserts && at_end {
        return (TAIL.into(), None, true);
    }
    let region_of = |h: &Hunk| -> String {
        (0..h.start)
            .rev()
            .find(|&i| !inside[i] && outline::is_item(lines[i], lines.get(i + 1).copied(), doc))
            .map_or_else(
                || "（文件开头）".to_string(),
                |i| outline::shorten(lines[i]),
            )
    };
    let regions: BTreeSet<String> = hunks.iter().map(region_of).collect();
    if regions.len() == 1 {
        (SAME.into(), regions.into_iter().next(), inserts)
    } else {
        (SCATTERED.into(), None, inserts)
    }
}

/// 收到 `conflict_found`：新撞上的文件各记一次；两边各发一次的只算一次。
pub fn conflict_found(
    repo: &Repo,
    cfg: &Config,
    state: &mut State,
    change: &str,
    with: Option<&str>,
    paths: &[String],
    day: i64,
) {
    let key = pair_key(change, with);
    let now: BTreeSet<String> = paths.iter().cloned().collect();
    let before = state.pairs.insert(key, now.clone()).unwrap_or_default();
    let ours = state.changes.get(change).map(|c| c.version.clone());
    let theirs = match with {
        Some(other) => state.changes.get(other).map(|c| c.version.clone()),
        None => repo.commit(crate::git::MAIN_REF).ok().flatten(),
    };
    for path in now.difference(&before) {
        let (kind, region, inserts) = match (&ours, &theirs) {
            (Some(a), Some(b)) => retry_merge(repo, cfg, a, b, path),
            _ => ("unknown".into(), None, false),
        };
        state.files.entry(path.clone()).or_default().hits.push(Hit {
            day,
            kind,
            region,
            inserts,
            main: with.is_none(),
        });
    }
}

/// 两边再试合一次。
fn retry_merge(
    repo: &Repo,
    cfg: &Config,
    a: &str,
    b: &str,
    path: &str,
) -> (String, Option<String>, bool) {
    let unknown = || ("unknown".to_string(), None, false);
    let Ok(Some(base)) = repo.merge_base(a, b) else {
        return unknown();
    };
    let Ok(empty) = repo.empty_blob() else {
        return unknown();
    };
    let blob = |commit: &str| match repo.entry(commit, path) {
        Ok(Some(e)) if e.mode.starts_with("100") => e.oid,
        _ => empty.clone(),
    };
    match repo.merge_file(&blob(a), &blob(&base), &blob(b)) {
        Ok(Some(text)) => classify(&text, cfg.is_doc(path)),
        _ => unknown(),
    }
}

/// 一个文件在最近几天里的热度。
#[derive(Debug, Default, Clone)]
pub struct Heat {
    pub busy: u32,
    pub conflicts: u32,
    pub inserts: u32,
    pub with_main: u32,
    pub kind: Option<&'static str>,
    /// 撞得多的段落：（段落，次数），次数多的在前。
    pub regions: Vec<(String, u32)>,
}

/// 从 `since_day`（含）起的热度。
pub fn heat(state: &State, path: &str, since_day: i64) -> Heat {
    let Some(rec) = state.files.get(path) else {
        return Heat::default();
    };
    let hits: Vec<&Hit> = rec.hits.iter().filter(|h| h.day >= since_day).collect();
    let mut regions: BTreeMap<String, u32> = BTreeMap::new();
    let (mut tail, mut scattered) = (0u32, 0u32);
    for h in &hits {
        match h.kind.as_str() {
            TAIL => tail += 1,
            SAME => {
                *regions
                    .entry(h.region.clone().unwrap_or_default())
                    .or_default() += 1
            }
            SCATTERED => scattered += 1,
            _ => {}
        }
    }
    // 同一段只撞过一次的不算“反复撞在同一段”，算散的。
    let same: u32 = regions.values().filter(|&&n| n >= 2).sum();
    scattered += regions.values().filter(|&&n| n < 2).sum::<u32>();
    let kind = [(TAIL, tail), (SAME, same), (SCATTERED, scattered)]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .max_by_key(|(k, n)| (*n, [SCATTERED, SAME, TAIL].iter().position(|x| x == k)))
        .map(|(k, _)| k);
    let mut regions: Vec<(String, u32)> = regions.into_iter().collect();
    regions.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    Heat {
        busy: rec
            .busy
            .range(since_day..)
            .map(|(_, &n)| n)
            .max()
            .unwrap_or(0),
        conflicts: hits.len() as u32,
        inserts: hits.iter().filter(|h| h.inserts).count() as u32,
        with_main: hits.iter().filter(|h| h.main).count() as u32,
        kind,
        regions,
    }
}

/// 一个改动的新一版改过这些文件之后，记下每个文件同时有几个改动在改。
pub fn count_busy(state: &mut State, paths: &BTreeSet<String>, day: i64) {
    for path in paths {
        let n = state
            .changes
            .values()
            .filter(|c| c.paths.contains(path))
            .count() as u32;
        let slot = state
            .files
            .entry(path.clone())
            .or_default()
            .busy
            .entry(day)
            .or_default();
        *slot = (*slot).max(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunk(base: &str) -> String {
        format!("<<<<<<< a\nours\n||||||| b\n{base}=======\ntheirs\n>>>>>>> c\n")
    }

    #[test]
    fn classifies_hunks() {
        let tail = format!("fn a() {{}}\n{}", hunk(""));
        assert_eq!(classify(&tail, false), (TAIL.into(), None, true));
        let same = format!("fn a() {{\n{}}}\nfn b() {{}}\n", hunk("old\n"));
        assert_eq!(
            classify(&same, false),
            (SAME.into(), Some("fn a() {".into()), false)
        );
        let spread = format!(
            "fn a() {{\n{}}}\nfn b() {{\n{}}}\n",
            hunk("x\n"),
            hunk("y\n")
        );
        assert_eq!(classify(&spread, false).0, SCATTERED);
        let ins = format!("# T\n{}\nmore\n", hunk(""));
        assert_eq!(
            classify(&ins, true),
            (SAME.into(), Some("# T".into()), true)
        );
        assert_eq!(classify("clean\n", false).0, "unknown");
    }
}
