//! 主干这一步：计算本机主干与共有主干的关系、统计未进共有主干的本机落地；
//! 这一轮只做“远端没有 main 或本机在前就推”，本机在后与分叉留给下一轮。

use crate::remote::{self, PushOp};
use crate::{Repo, Result};
use aigit_plugin_kit::git::trailers;
use std::collections::HashSet;

/// 本机主干与共有主干的关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Same,
    Ahead,
    Behind,
    Diverged,
    None,
}

impl Relation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Ahead => "ahead",
            Self::Behind => "behind",
            Self::Diverged => "diverged",
            Self::None => "none",
        }
    }
}

/// 一条只在本机、尚未进共有主干且未被撤回的落地记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsharedLanding {
    pub landing: String,
    pub change: String,
    pub version: String,
}

/// 算出本机主干和共有主干的关系。
pub fn relation(repo: &Repo, local_main: &str, shared_main: Option<&str>) -> Result<Relation> {
    let Some(shared) = shared_main else {
        return Ok(Relation::None);
    };
    if local_main == shared {
        return Ok(Relation::Same);
    }
    if repo.is_ancestor(shared, local_main)? {
        return Ok(Relation::Ahead);
    }
    if repo.is_ancestor(local_main, shared)? {
        return Ok(Relation::Behind);
    }
    Ok(Relation::Diverged)
}

/// 这一轮主干推送条目：只在 `None` 和 `Ahead` 时往后接（不强推）。
pub fn plan_push(local_main: &str, branch: &str, rel: Relation) -> Option<PushOp> {
    match rel {
        Relation::None | Relation::Ahead => Some(PushOp::FastForward {
            commit: local_main.to_string(),
            remote_ref: remote::remote_main_ref(branch),
        }),
        Relation::Same | Relation::Behind | Relation::Diverged => None,
    }
}

/// 找出 `local_main` 上尚未进入 `shared_main` 历史且未被撤回的本机落地。
pub fn unshared_landings(
    repo: &Repo,
    local_main: &str,
    shared_main: Option<&str>,
    self_machine: Option<&str>,
) -> Result<Vec<UnsharedLanding>> {
    if let Some(shared) = shared_main
        && (shared == local_main || repo.is_ancestor(local_main, shared)?)
    {
        return Ok(Vec::new());
    }
    let out = match shared_main {
        Some(shared) => {
            let range = format!("{shared}..{local_main}");
            repo.run(&["log", "--format=%H%x1f%B%x1e", &range])?
        }
        None => repo.run(&["log", "--grep=^Aigit-", "--format=%H%x1f%B%x1e", local_main])?,
    };
    if out.code != 0 {
        return crate::err("git", format!("读取未共享落地失败：{}", out.stderr.trim()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(parse_unshared_log(&text, self_machine))
}

fn parse_unshared_log(raw: &str, self_machine: Option<&str>) -> Vec<UnsharedLanding> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut reverted: HashSet<String> = HashSet::new();

    for rec in raw.split('\x1e') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let Some((sha, msg)) = rec.split_once('\x1f') else {
            continue;
        };
        let sha = sha.trim();
        if sha.is_empty() {
            continue;
        }
        for rev in trailers(msg, "Aigit-Revert") {
            if !rev.is_empty() {
                reverted.insert(rev);
            }
        }
        entries.push((sha.to_string(), msg.to_string()));
    }

    let mut out = Vec::new();
    for (sha, msg) in entries {
        if reverted.contains(&sha) {
            continue;
        }
        let Some(change) = trailers(&msg, "Aigit-Change").pop() else {
            continue;
        };
        let Some(version) = trailers(&msg, "Aigit-Version").pop() else {
            continue;
        };
        if let Some(want_machine) = self_machine
            && let Some(raw_m) = trailers(&msg, "Aigit-Machine").pop()
            && let Some(mid) = raw_m.split_whitespace().next()
            && mid != want_machine
        {
            continue;
        }
        out.push(UnsharedLanding {
            landing: sha,
            change,
            version,
        });
    }
    out
}

/// 计算把落地提交 `landing` 带进 `shared_main` 第一父提交线的那个提交的时间（Unix 秒）。
/// 若 `landing` 不在 `shared_main` 历史里，返回 `Ok(None)`。
pub fn bringing_commit_time(repo: &Repo, landing: &str, shared_main: &str) -> Result<Option<i64>> {
    if !repo.is_ancestor(landing, shared_main)? {
        return Ok(None);
    }
    if landing == shared_main {
        return Ok(Some(repo.commit_time(landing)?));
    }
    let range = format!("{landing}..{shared_main}");
    let out = repo.run(&[
        "log",
        "--ancestry-path",
        "--first-parent",
        "--reverse",
        "-n",
        "1",
        "--format=%H\t%P\t%ct",
        &range,
    ])?;
    if out.code != 0 {
        return Ok(Some(repo.commit_time(landing)?));
    }
    let line = out.text();
    let Some(first) = line.lines().next() else {
        return Ok(Some(repo.commit_time(landing)?));
    };
    let mut parts = first.split('\t');
    let (_commit, parents, ct) = (parts.next(), parts.next(), parts.next());
    let first_parent = parents.and_then(|p| p.split_whitespace().next());
    if first_parent == Some(landing) {
        // `landing` 本身就在共有主干的第一父提交线上。
        return Ok(Some(repo.commit_time(landing)?));
    }
    if let Some(ts) = ct.and_then(|s| s.trim().parse::<i64>().ok()) {
        return Ok(Some(ts));
    }
    Ok(Some(repo.commit_time(landing)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unshared_landings_and_filters_reverted_and_other_machine() {
        let log = "\
3333\x1frevert L1\n\nAigit-Revert: 1111\n\x1e\
2222\x1fland c2\n\nAigit-Change: c2\nAigit-Version: v2\nAigit-Machine: m1 laptop\n\x1e\
4444\x1fland other\n\nAigit-Change: c3\nAigit-Version: v3\nAigit-Machine: m2 desk\n\x1e\
1111\x1fland c1\n\nAigit-Change: c1\nAigit-Version: v1\nAigit-Machine: m1 laptop\n\x1e";
        let got = parse_unshared_log(log, Some("m1"));
        assert_eq!(
            got,
            vec![UnsharedLanding {
                landing: "2222".into(),
                change: "c2".into(),
                version: "v2".into(),
            }]
        );
    }
}
