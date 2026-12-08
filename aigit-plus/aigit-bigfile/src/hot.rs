//! 热点：撞上时再试合一次，看冲突标记落在哪一段，归类；按文件数热度。

use crate::aigit;
use crate::config::Config;
use crate::files::is_regular;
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

/// 挑一个不会和三份内容里任何行首冲突标记字符碰撞的标记宽度（至少 7）。
pub fn safe_marker_size(buffers: &[&[u8]]) -> usize {
    let mut max_run = 0usize;
    for buf in buffers {
        for line in buf.split(|&b| b == b'\n') {
            let Some(&first) = line.first() else {
                continue;
            };
            if matches!(first, b'<' | b'|' | b'=' | b'>') {
                let run = line.iter().take_while(|&&b| b == first).count();
                max_run = max_run.max(run);
            }
        }
    }
    max_run.saturating_add(1).max(7)
}

fn is_labeled_marker(line: &str, marker: &str) -> bool {
    line.strip_prefix(marker)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

/// 从默认 7 字符宽度的 diff3 合并结果归类：（类，段落，是不是两边都只插了几行）。
pub fn classify(merged: &str, doc: bool) -> (String, Option<String>, bool) {
    classify_with_marker(merged, doc, 7)
}

/// 从指定标记宽度的 diff3 合并结果归类：（类，段落，是不是两边都只插了几行）。
pub fn classify_with_marker(
    merged: &str,
    doc: bool,
    marker_size: usize,
) -> (String, Option<String>, bool) {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Stage {
        Ours,
        Base,
        Theirs,
    }
    let m_open = "<".repeat(marker_size);
    let m_base = "|".repeat(marker_size);
    let m_mid = "=".repeat(marker_size);
    let m_close = ">".repeat(marker_size);

    let lines: Vec<&str> = merged.lines().collect();
    let mut hunks = Vec::new(); // (开始，结束，基础那段的行数)
    let mut inside = vec![false; lines.len()];
    let mut open: Option<(usize, usize, Stage)> = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some((start, base_len, stage)) = open.as_mut() {
            if *stage == Stage::Ours && is_labeled_marker(line, &m_base) {
                *stage = Stage::Base;
            } else if (*stage == Stage::Ours || *stage == Stage::Base) && *line == m_mid {
                *stage = Stage::Theirs;
            } else if *stage == Stage::Theirs && is_labeled_marker(line, &m_close) {
                hunks.push((*start, i, *base_len));
                inside[*start..=i].iter_mut().for_each(|x| *x = true);
                open = None;
            } else if *stage == Stage::Base {
                *base_len += 1;
            }
        } else if is_labeled_marker(line, &m_open) {
            open = Some((i, 0, Stage::Ours));
        }
    }
    let Some(last) = hunks.last() else {
        return ("unknown".into(), None, false);
    };
    let inserts = hunks.iter().all(|h| h.2 == 0);
    let at_end = lines[last.1 + 1..].iter().all(|l| l.trim().is_empty());
    if inserts && at_end {
        return (TAIL.into(), None, true);
    }
    let is_item =
        |i: &usize| !inside[*i] && outline::is_item(lines[*i], lines.get(i + 1).copied(), doc);
    let region_of = |h: &(usize, usize, usize)| -> String {
        let item = (0..h.0).rev().find(is_item);
        item.map_or("（文件开头）".to_string(), |i| {
            outline::shorten(lines[i])
        })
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
    let version_of = |id: &str| {
        state
            .changes
            .get(id)
            .filter(|c| !c.version.is_empty())
            .map(|c| c.version.clone())
            .or_else(|| aigit::change_version(repo, id).map(|(v, _)| v))
    };
    let ours = version_of(change);
    let theirs = match with {
        Some(other) => version_of(other),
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

/// 两边再试合一次；合不了的是 `unknown`。
fn retry_merge(
    repo: &Repo,
    cfg: &Config,
    a: &str,
    b: &str,
    path: &str,
) -> (String, Option<String>, bool) {
    let merged = (|| {
        let base = repo.merge_base(a, b).ok()??;
        let oid_of = |commit: &str| match repo.entry(commit, path) {
            Ok(Some(e)) if is_regular(&e.mode) => Some(e.oid),
            _ => None,
        };
        let slots = [oid_of(a), oid_of(&base), oid_of(b)];
        let oids: Vec<String> = slots.iter().flatten().cloned().collect();
        let mut blobs = repo.blobs(&oids).ok()?.into_iter();
        let mut content = [Vec::new(), Vec::new(), Vec::new()];
        for (dst, slot) in content.iter_mut().zip(slots.iter()) {
            if slot.is_some() {
                *dst = blobs.next().flatten().unwrap_or_default();
            }
        }
        let marker_size = safe_marker_size(&[&content[0], &content[1], &content[2]]);
        let text = repo
            .merge_bytes(&content[0], &content[1], &content[2], marker_size)
            .ok()??;
        Some((text, marker_size))
    })();
    match merged {
        Some((text, marker_size)) => classify_with_marker(&text, cfg.is_doc(path), marker_size),
        None => ("unknown".into(), None, false),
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
    let busy = rec.busy.range(since_day..).map(|(_, &n)| n);
    Heat {
        busy: busy.max().unwrap_or(0),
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
        let file = state.files.entry(path.clone()).or_default();
        let slot = file.busy.entry(day).or_default();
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

    #[test]
    fn rst_underlines_do_not_break_diff3_parsing() {
        // 超过 7 个 `=` 的 RST 标题下划线不会提前结束默认 7 字符宽度的 base 段。
        let long_eq = format!("Title\n{}\n", hunk("Heading\n============\nold\n"));
        let (kind, _, inserts) = classify(&long_eq, true);
        assert_eq!(kind, SAME);
        assert!(!inserts, "base 段非空，不应误判成纯插入");

        // 恰好 7 个 `=` 时，safe_marker_size 挑宽度 8，classify_with_marker 不会碰撞。
        let m = safe_marker_size(&[b"Heading\n=======\nold\n"]);
        assert_eq!(m, 8);
        let merged = "<<<<<<<< a\nHeading\n=======\nours\n|||||||| b\nHeading\n=======\nbase\n========\nHeading\n=======\ntheirs\n>>>>>>>> c\n";
        let (kind, _, inserts) = classify_with_marker(merged, true, m);
        assert_ne!(kind, TAIL);
        assert!(!inserts, "7 个 `=` 下划线不应把 base 段切空");
    }
}
