//! 现状单 `landed` 现算：每轮从主干历史与中心落地记录直接算出，不从上一份现状单抄。
//!
//! 两段第一父提交线上的落地提交（带 `Aigit-Change`）：
//! 1. 共有主干到本机主干之间的（不看时间，都算）；
//! 2. 保留期（`keepDays` 天）以内的（远端无主干时只有本段；`keepDays == 0` 进了共有主干就不留）。
//!
//! 起算时间：落地提交自己在共有主干第一父提交线上用它自己的时间；被合并提交带进去的用那个合并提交的时间。

use crate::manifest::LandedEntry;
use crate::{CenterConn, Repo, Result, err, is_own_change};
use aigit_plugin_kit::git::trailers;
use std::collections::{BTreeMap, BTreeSet};

/// 现算出来的本机 `landed` 映射与未进共有主干的本机有效落地数。
#[derive(Debug, Default)]
pub struct LandedCalc {
    pub entries: BTreeMap<String, LandedEntry>,
    pub unshared_count: usize,
    /// 最早一笔尚未进共有主干的本机有效落地的提交时间（Unix 秒；用于 `alarmAfter` 判定）。
    pub oldest_unshared_at: Option<i64>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct LandingCandidates {
    /// `landing_commit_sha -> change_id`（保持去重）。
    by_commit: BTreeMap<String, String>,
    /// `landing_commit_sha -> commit_time`（Unix 秒）。
    commit_times: BTreeMap<String, i64>,
    /// 属于第 1 段（尚未进入 `shared_main`）的落地提交号。
    unshared_shas: BTreeSet<String>,
}

/// 从主干历史现算 `landed` 与 `unshared_count`。
#[allow(clippy::too_many_arguments)]
pub fn compute(
    repo: &Repo,
    center: &mut CenterConn,
    self_machine: &str,
    local_main: &str,
    shared_main: Option<&str>,
    keep_days: u64,
    now_secs: i64,
    on_disk: bool,
) -> Result<LandedCalc> {
    let cands = collect_candidates(repo, local_main, shared_main, keep_days, now_secs)?;
    if cands.by_commit.is_empty() {
        return Ok(LandedCalc::default());
    }

    let unique_ids: Vec<String> = cands
        .by_commit
        .values()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let items = center.changes_by_ids(&unique_ids, &["dir", "landings"], on_disk)?;

    // `(change_id, main_commit) -> (version_commit, reverted)`，只收归本机的改动。
    let mut own_landings: BTreeMap<(String, String), (String, bool)> = BTreeMap::new();
    for item in items {
        if item["ok"] != true || !is_own_change(&item, self_machine) {
            continue;
        }
        let Some(cid) = item["id"].as_str() else {
            continue;
        };
        let Some(arr) = item["landings"].as_array() else {
            continue;
        };
        for l in arr {
            if let (Some(ver), Some(mc)) = (l["version"].as_str(), l["main_commit"].as_str()) {
                let reverted = !l["reverted"].is_null();
                own_landings.insert(
                    (cid.to_string(), mc.to_string()),
                    (ver.to_string(), reverted),
                );
            }
        }
    }

    let mut matched: Vec<(String, String, String, bool)> = Vec::new();
    let mut version_oids: BTreeSet<String> = BTreeSet::new();
    for (landing_sha, cid) in &cands.by_commit {
        if let Some((ver, reverted)) = own_landings.get(&(cid.clone(), landing_sha.clone())) {
            version_oids.insert(ver.clone());
            matched.push((landing_sha.clone(), cid.clone(), ver.clone(), *reverted));
        }
    }
    if matched.is_empty() {
        return Ok(LandedCalc::default());
    }

    let all_vers: Vec<String> = version_oids.into_iter().collect();
    let missing: BTreeSet<String> = repo.missing_commits(&all_vers)?.into_iter().collect();

    let mut out = LandedCalc::default();
    for (landing_sha, cid, ver, reverted) in matched {
        if missing.contains(&ver) {
            continue;
        }
        if !reverted && (shared_main.is_none() || cands.unshared_shas.contains(&landing_sha)) {
            out.unshared_count += 1;
            if let Some(&ts) = cands.commit_times.get(&landing_sha) {
                out.oldest_unshared_at = Some(match out.oldest_unshared_at {
                    Some(prev) => prev.min(ts),
                    None => ts,
                });
            }
        }
        out.entries.insert(
            landing_sha,
            LandedEntry {
                change: cid,
                commit: ver,
            },
        );
    }
    Ok(out)
}

fn collect_candidates(
    repo: &Repo,
    local_main: &str,
    shared_main: Option<&str>,
    keep_days: u64,
    now_secs: i64,
) -> Result<LandingCandidates> {
    let mut cands = LandingCandidates::default();

    // 第 1 段：共有主干到本机主干之间（不看时间，都算）。
    if let Some(sm) = shared_main
        && sm != local_main
        && !repo.is_ancestor(local_main, sm)?
    {
        let range = format!("{sm}..{local_main}");
        let commits = log_first_parent(repo, &range, None)?;
        for c in commits {
            record_commit_and_side_branch(repo, &c, true, &mut cands)?;
        }
    }

    // 第 2 段：保留期内（keepDays == 0 进了共有主干就不留，跳过本段）。
    if keep_days > 0 {
        let keep_secs = i64::try_from(keep_days)
            .unwrap_or(i64::MAX)
            .saturating_mul(86_400);
        let cutoff = now_secs.saturating_sub(keep_secs);
        let tip = shared_main.unwrap_or(local_main);
        let commits = log_first_parent(repo, tip, (cutoff > 0).then_some(cutoff))?;
        for c in commits {
            if c.time < cutoff {
                continue;
            }
            record_commit_and_side_branch(repo, &c, false, &mut cands)?;
        }
    }

    Ok(cands)
}

struct LogCommit {
    sha: String,
    parents: Vec<String>,
    time: i64,
    message: String,
}

fn log_first_parent(repo: &Repo, revspec: &str, since: Option<i64>) -> Result<Vec<LogCommit>> {
    let mut args: Vec<String> = vec![
        "log".into(),
        "--first-parent".into(),
        "--format=%H%x1f%P%x1f%ct%x1f%B%x1e".into(),
    ];
    if let Some(ts) = since {
        args.push(format!("--since=@{ts}"));
    }
    args.push(revspec.into());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = repo.run(&arg_refs)?;
    if out.code != 0 {
        return err(
            "git",
            format!("读取主干落地历史（{revspec}）失败：{}", out.stderr.trim()),
        );
    }
    parse_first_parent_log(&String::from_utf8_lossy(&out.stdout))
}

fn parse_first_parent_log(raw: &str) -> Result<Vec<LogCommit>> {
    let mut out = Vec::new();
    for rec in raw.split('\x1e') {
        let rec = rec.trim_start_matches(['\n', '\r']);
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.splitn(4, '\x1f');
        let (Some(sha), Some(parents_s), Some(ct_s), Some(msg)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return err("git", format!("无法解析 git log 记录：{rec:?}"));
        };
        let sha = sha.trim();
        if sha.is_empty() {
            continue;
        }
        let time = ct_s
            .trim()
            .parse::<i64>()
            .map_err(|_| crate::Error::new("git", format!("无法解析提交 {sha} 的时间：{ct_s}")))?;
        let parents = parents_s.split_whitespace().map(str::to_string).collect();
        out.push(LogCommit {
            sha: sha.to_string(),
            parents,
            time,
            message: msg.to_string(),
        });
    }
    Ok(out)
}

fn record_commit_and_side_branch(
    repo: &Repo,
    c: &LogCommit,
    unshared: bool,
    cands: &mut LandingCandidates,
) -> Result<()> {
    if let Some(cid) = trailers(&c.message, "Aigit-Change").pop()
        && !cid.is_empty()
    {
        cands.by_commit.entry(c.sha.clone()).or_insert(cid);
        cands.commit_times.entry(c.sha.clone()).or_insert(c.time);
        if unshared {
            cands.unshared_shas.insert(c.sha.clone());
        }
    }
    // 被合并提交带进第一父提交线的侧枝提交：起算时间就是这个合并提交的时间（已在调用处校验）。
    if c.parents.len() >= 2 {
        let range = format!("{}..{}", c.parents[0], c.sha);
        let out = repo.run(&["log", "--format=%H%x1f%B%x1e", &range])?;
        if out.code != 0 {
            return err(
                "git",
                format!(
                    "读取合并提交 {} 带入的历史失败：{}",
                    c.sha,
                    out.stderr.trim()
                ),
            );
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for rec in text.split('\x1e') {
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
            if let Some(cid) = trailers(msg, "Aigit-Change").pop()
                && !cid.is_empty()
            {
                cands.by_commit.entry(sha.to_string()).or_insert(cid);
                cands.commit_times.entry(sha.to_string()).or_insert(c.time);
                if unshared {
                    cands.unshared_shas.insert(sha.to_string());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::now;
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn isolated_git(dir: &Path, gitconfig: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
        let mut cmd = Command::new(aigit_plugin_kit::platform::git_program());
        cmd.current_dir(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for v in aigit_plugin_kit::git::LOCATION_VARS {
            cmd.env_remove(v);
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn mk_commit(dir: &Path, cfg: &Path, file: &str, body: &str, msg: &str, ts: i64) -> String {
        std::fs::write(dir.join(file), body).unwrap();
        isolated_git(dir, cfg, &["add", "."], &[]);
        let date = format!("{ts} +0000");
        isolated_git(
            dir,
            cfg,
            &["commit", "-q", "-m", msg],
            &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
        );
        isolated_git(dir, cfg, &["rev-parse", "HEAD"], &[])
    }

    fn init_unit_repo(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "aigit-multi-landed-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = root.join("gitconfig");
        std::fs::write(&cfg, "[user]\n\tname = t\n\temail = t@e\n").unwrap();
        isolated_git(&dir, &cfg, &["init", "-q", "-b", "main"], &[]);
        (root, dir, cfg)
    }

    #[test]
    fn linear_expiry_and_keep_days_zero() {
        let (root, dir, cfg) = init_unit_repo("linear");
        let now_ts = now();
        let old_ts = 1_577_923_200i64; // 2020-01-02

        // 线性历史：L1(2020) -> L2(today) -> L3(today)（领先 >= 2 个提交，回归 F-11）。
        let l1 = mk_commit(
            &dir,
            &cfg,
            "f1.txt",
            "1\n",
            "land c1\n\nAigit-Change: c1111111",
            old_ts,
        );
        let l2 = mk_commit(
            &dir,
            &cfg,
            "f2.txt",
            "2\n",
            "land c2\n\nAigit-Change: c2222222",
            now_ts - 60,
        );
        let l3 = mk_commit(
            &dir,
            &cfg,
            "f3.txt",
            "3\n",
            "land c3\n\nAigit-Change: c3333333",
            now_ts - 30,
        );
        let repo = Repo::discover(&dir).unwrap();

        let c = collect_candidates(&repo, &l3, Some(&l3), 1, now_ts).unwrap();
        assert!(!c.by_commit.contains_key(&l1), "l1 should expire: {c:?}");
        assert_eq!(c.by_commit.get(&l2).map(String::as_str), Some("c2222222"));
        assert_eq!(c.by_commit.get(&l3).map(String::as_str), Some("c3333333"));

        // keepDays=0 进了共有主干就不留；未共享段即使 keepDays=0 也要留。
        assert!(
            collect_candidates(&repo, &l3, Some(&l3), 0, now_ts)
                .unwrap()
                .by_commit
                .is_empty()
        );
        let c0_unshared = collect_candidates(&repo, &l3, Some(&l1), 0, now_ts).unwrap();
        assert!(!c0_unshared.by_commit.contains_key(&l1));
        assert!(c0_unshared.by_commit.contains_key(&l2) && c0_unshared.by_commit.contains_key(&l3));

        // 远端无主干（shared=None）：只留保留期内的第 2 段，不复活 2020 年的 l1（F-23）。
        let c_none = collect_candidates(&repo, &l3, None, 14, now_ts).unwrap();
        assert!(!c_none.by_commit.contains_key(&l1));
        assert!(c_none.by_commit.contains_key(&l2) && c_none.by_commit.contains_key(&l3));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_commit_bringing_time_determines_expiry() {
        let (root, dir, cfg) = init_unit_repo("merge");
        let now_ts = now();
        let old_ts = 1_577_923_200i64; // 2020-01-02

        let l1 = mk_commit(
            &dir,
            &cfg,
            "f1.txt",
            "1\n",
            "land c1\n\nAigit-Change: c1111111",
            old_ts,
        );
        let _l2 = mk_commit(
            &dir,
            &cfg,
            "f2.txt",
            "2\n",
            "land c2\n\nAigit-Change: c2222222",
            now_ts - 60,
        );
        let repo = Repo::discover(&dir).unwrap();

        // 侧枝提交 l_side 写着 2020 年，但由今天的合并提交带进主干第一父提交线 -> 保留期内。
        isolated_git(&dir, &cfg, &["checkout", "-q", "-b", "side", &l1], &[]);
        let l_side = mk_commit(
            &dir,
            &cfg,
            "side.txt",
            "side\n",
            "land side\n\nAigit-Change: c4444444",
            old_ts + 3600,
        );
        isolated_git(&dir, &cfg, &["checkout", "-q", "main"], &[]);
        let merge_date = format!("{} +0000", now_ts - 10);
        isolated_git(
            &dir,
            &cfg,
            &["merge", "-q", "--no-ff", "side", "-m", "merge side"],
            &[
                ("GIT_AUTHOR_DATE", &merge_date),
                ("GIT_COMMITTER_DATE", &merge_date),
            ],
        );
        let merged_tip = isolated_git(&dir, &cfg, &["rev-parse", "HEAD"], &[]);
        let c_merge =
            collect_candidates(&repo, &merged_tip, Some(&merged_tip), 14, now_ts).unwrap();
        assert_eq!(
            c_merge.by_commit.get(&l_side).map(String::as_str),
            Some("c4444444")
        );

        // 合并提交本身也在 2020 年（随后有新提交）：l_side 应已过期。
        isolated_git(&dir, &cfg, &["checkout", "-q", "-b", "oldmerge", &l1], &[]);
        let old_merge_date = format!("{} +0000", old_ts + 7200);
        isolated_git(
            &dir,
            &cfg,
            &["merge", "-q", "--no-ff", "side", "-m", "old merge"],
            &[
                ("GIT_AUTHOR_DATE", &old_merge_date),
                ("GIT_COMMITTER_DATE", &old_merge_date),
            ],
        );
        let tip = mk_commit(
            &dir,
            &cfg,
            "after.txt",
            "after\n",
            "land after\n\nAigit-Change: c5555555",
            now_ts - 5,
        );
        let c_old = collect_candidates(&repo, &tip, Some(&tip), 14, now_ts).unwrap();
        assert!(!c_old.by_commit.contains_key(&l_side));
        assert!(c_old.by_commit.contains_key(&tip));
        let _ = std::fs::remove_dir_all(&root);
    }
}
