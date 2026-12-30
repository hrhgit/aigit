//! 换机只由正在执行的机器交棒：把执行目录记成一版，仅同步基线、版本提交号与结构化记录。
//! 接手机等对象到齐后按内核规则合并进目录，再按真实文件和 git 对象核对。
pub mod progress;

use crate::{card::Card, history::History};
use aigit_plugin_kit::{
    Error, Result, aigit, center, err, fsutil,
    git::{self, Git},
    short_id,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, io::ErrorKind, path::Path};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lessons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actual: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub landed: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<crate::delivery::Delivery>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delivery_unknown: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transfer {
    pub base: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<Record>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received: Option<ReceivedDraft>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceivedDraft {
    pub change: String,
    pub version: String,
}

pub fn running(git: &Git, card: &Card) -> Result<bool> {
    let lock = git
        .data_dir
        .join("dispatch")
        .join(format!("{}.lock", card.id));
    Ok(fsutil::probe_lock_busy(&lock)?)
}

/// 换机依赖草稿同步传递版本对象。未开启时在停下原任务之前直接拒绝。
pub fn require_drafts(work: &Path, from: &str, to: &str) -> Result<()> {
    let Some((true, status)) = aigit::json(work, &["multi", "status", "--json"]) else {
        return err(
            "no_drafts",
            "换机需要开启多机草稿同步，请先运行 aigit multi install <远端> --drafts",
        );
    };
    if status["installed"] != true {
        return err(
            "no_drafts",
            "换机需要开启多机草稿同步，请先运行 aigit multi install <远端> --drafts",
        );
    }
    let me = center::request(work, &json!({"op":"main"}))?["machine"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let check = |machine: &str, role: &str| -> Result<()> {
        if machine == me {
            if status["drafts"] != true {
                return err(
                    "no_drafts",
                    format!(
                        "{role}机器未开启草稿同步，不能换机（请先用 aigit settings on aigit-multi.drafts 或 --drafts 开启）"
                    ),
                );
            }
            return Ok(());
        }
        let enabled = status["machines"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["machine"].as_str() == Some(machine))
            .is_some_and(|m| m["drafts"] == true);
        if !enabled {
            return err(
                "no_drafts",
                format!("{role}机器 {} 未开启草稿同步，不能换机", short_id(machine)),
            );
        }
        Ok(())
    };
    check(from, "原执行")?;
    check(to, "目标")?;
    Ok(())
}

/// 交接所需的基线与版本提交是否已同步到本机。
pub fn objects_ready(git: &Git, card: &Card) -> Result<bool> {
    if !card.dir.is_empty() {
        return Ok(true);
    }
    let Some(transfer) = &card.handoff else {
        return Ok(true);
    };
    let main = git.ok(&["rev-parse", git::MAIN_REF])?;
    if !git.is_reachable_ancestor(&transfer.base, &main)? {
        return Ok(false);
    }
    if let Some(version) = &transfer.version
        && !git.has_commit(version)?
    {
        return Ok(false);
    }
    Ok(true)
}

fn publish_dir(dir: &Path, agent: Option<&str>) -> Result<Value> {
    let mut cmd = aigit::command(dir);
    cmd.args(["publish", "--json"]);
    match agent {
        Some(id) => {
            cmd.env("AIGIT_AGENT", id);
        }
        None => {
            cmd.env_remove("AIGIT_AGENT");
        }
    }
    let Some(out) = aigit::output(&mut cmd, None) else {
        return err("aigit", "没能运行 aigit publish");
    };
    let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if !out.status.success() && said["ok"] != true {
        let mut failed = said;
        if failed.is_object() && failed.get("ok").is_none() {
            failed["ok"] = Value::Bool(false);
        }
        return center::checked(failed, "aigit publish", &out.stderr);
    }
    center::checked(said, "aigit publish", &out.stderr)
}

fn diff_names(git: &Git, from: &str, to: &str) -> Result<Vec<String>> {
    let out = git.checked(&[
        "diff-tree",
        "-r",
        "--no-renames",
        "--name-only",
        "-z",
        from,
        to,
    ])?;
    Ok(out
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect())
}

pub fn pass(git: &Git, history: &History, card: &mut Card, on: String) -> Result<()> {
    if !card.here() || card.closed() {
        return err("not_dispatched", "只能转交还在本机派工的卡");
    }
    if running(git, card)? {
        return err("running", "原执行者还在退出，稍后再试");
    }
    let (base, version, extra_actual) = if card.dir.is_empty() {
        if let Some(prev) = &card.handoff {
            (prev.base.clone(), prev.version.clone(), vec![])
        } else {
            (git.ok(&["rev-parse", git::MAIN_REF])?, None, vec![])
        }
    } else {
        let published = publish_dir(Path::new(&card.dir), card.agent.as_deref())?;
        let version = published["carried_version"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(ver) = &version {
            let parents = git.commit_parents(ver)?;
            if parents.len() != 1 {
                return err("handoff", format!("交接版本 {ver} 的父提交数异常"));
            }
            let base = parents.into_iter().next().unwrap();
            let files = diff_names(git, &base, ver)?;
            (base, Some(ver.clone()), files)
        } else {
            let base = published["base"]
                .as_str()
                .or_else(|| published["main"].as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .map_or_else(|| git.ok(&["rev-parse", git::MAIN_REF]), Ok)?;
            (base, None, vec![])
        }
    };
    let mut detail = history.detail(card);
    let requests = detail["requests"]
        .take()
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut actual = card.actual.clone();
    actual.extend(extra_actual);
    actual.sort();
    actual.dedup();
    let record = Record {
        agent: card.agent.clone(),
        result: card.result.clone(),
        lessons: card.lessons.clone(),
        left: card.left.clone(),
        requests,
        actual,
        landed: card.landed.clone(),
        pending: card.pending.clone(),
        delivery: card.local_delivery.clone(),
        delivery_unknown: card.local_delivery.is_none() && !card.dir.is_empty(),
    };
    let mut records = card.handoff.take().map(|h| h.history).unwrap_or_default();
    records.push(record);
    card.handoff = Some(Transfer {
        base,
        version,
        history: records,
        received: None,
    });
    let say = card.order.as_ref().and_then(|o| o.say.clone());
    card.generation += 1;
    // 明确交接已经开工的任务时，由接手机建立自己的会话。
    card.plan.append = None;
    card.plan.on = Some(on);
    card.dir.clear();
    card.agent = None;
    card.log = None;
    card.execution = None;
    card.resume_only = false;
    card.resume(say);
    Ok(())
}

fn merge_tree(dir: &Path, base: &str, tree: &str, theirs: &str) -> Result<String> {
    let answer = center::request(
        dir,
        &json!({"op":"merge","base":base,"tree":tree,"theirs":theirs}),
    )?;
    let conflicts: Vec<String> = serde_json::from_value(answer["conflicts"].clone())?;
    if !conflicts.is_empty() {
        return err(
            "conflict",
            format!("接入交接版本时发生冲突：{}", conflicts.join("、")),
        );
    }
    answer["tree"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::new("merge", "内核合并回答缺少 tree"))
}

fn apply_tree(git: &Git, card_id: &str, dir: &Path, from_tree: &str, to_tree: &str) -> Result<()> {
    if from_tree == to_tree {
        return Ok(());
    }
    let index = git
        .data_dir
        .join("card")
        .join(format!("{card_id}.handoff.index"));
    let run = |args: &[&str]| {
        git::output(
            git::command(dir).env("GIT_INDEX_FILE", &index).args(args),
            None,
        )
    };
    let result = (|| {
        run(&["read-tree", from_tree])?.checked(|| format!("准备交接索引 {card_id}"))?;
        // 刷新临时索引的 stat 缓存，只放行与 from_tree 内容完全一致的已有文件。
        let _ = run(&["update-index", "-q", "--refresh"])?;
        let out = run(&["read-tree", "-m", "-u", from_tree, to_tree])?;
        if out.code != 0 {
            let files = diff_names(git, from_tree, to_tree).unwrap_or_default();
            let detail = out.stderr.trim();
            return err(
                "handoff_apply",
                format!(
                    "写入交接改动失败（{}）：{detail}",
                    if files.is_empty() {
                        "未知文件".into()
                    } else {
                        files.join("、")
                    }
                ),
            );
        }
        Ok(())
    })();
    let _ = fs::remove_file(index);
    result
}

fn verify_worktree(git: &Git, dir: &Path, base_tree: &str, target_tree: &str) -> Result<()> {
    let saved = publish_dir(dir, None)?;
    let carried = saved["carried_version"].as_str().filter(|s| !s.is_empty());
    let mut mismatch = Vec::new();
    if target_tree != base_tree {
        match carried {
            Some(ver) => {
                let actual_tree = git.tree_of(ver)?;
                if actual_tree != target_tree {
                    mismatch.extend(diff_names(git, target_tree, &actual_tree)?);
                }
            }
            None => mismatch.extend(diff_names(git, base_tree, target_tree)?),
        }
    } else if let Some(ver) = carried {
        let actual_tree = git.tree_of(ver)?;
        if actual_tree != target_tree {
            mismatch.extend(diff_names(git, target_tree, &actual_tree)?);
        }
    }
    mismatch.extend(verify_blobs(git, dir, base_tree, target_tree)?);
    mismatch.sort();
    mismatch.dedup();
    if !mismatch.is_empty() {
        return err(
            "handoff_verify",
            format!("交接改动核对不一致：{}", mismatch.join("、")),
        );
    }
    Ok(())
}

/// 按真实磁盘文件内容与 git blob 对象逐个核对变动路径。
fn verify_blobs(git: &Git, dir: &Path, base_tree: &str, target_tree: &str) -> Result<Vec<String>> {
    if base_tree == target_tree {
        return Ok(vec![]);
    }
    let out = git.checked(&[
        "diff-tree",
        "-r",
        "--no-renames",
        "--raw",
        "-z",
        base_tree,
        target_tree,
    ])?;
    let mut parts = out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty());
    let mut bad = Vec::new();
    while let (Some(meta), Some(path_bytes)) = (parts.next(), parts.next()) {
        let meta = String::from_utf8_lossy(meta);
        let cols: Vec<&str> = meta.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let (new_mode, new_oid, status) = (cols[1], cols[3], cols[4]);
        let Ok(rel) = std::str::from_utf8(path_bytes) else {
            continue;
        };
        let full = dir.join(rel);
        let ok = if status == "D" {
            matches!(fs::symlink_metadata(&full), Err(e) if e.kind() == ErrorKind::NotFound)
        } else if new_mode == "100644" || new_mode == "100755" {
            match (fs::read(&full), git.checked(&["cat-file", "blob", new_oid])) {
                (Ok(disk), Ok(blob)) => disk == blob.stdout,
                _ => false,
            }
        } else if new_mode == "120000" {
            match (
                fs::read_link(&full),
                git.checked(&["cat-file", "blob", new_oid]),
            ) {
                (Ok(link), Ok(blob)) => link.to_string_lossy().as_bytes() == blob.stdout.as_slice(),
                _ => false,
            }
        } else {
            true
        };
        if !ok {
            bad.push(rel.to_owned());
        }
    }
    Ok(bad)
}

/// 等版本对象到齐后按内核规则合并进接手目录，并核对真实文件与 git 对象。
pub fn restore(git: &Git, card: &Card, dir: &Path) -> Result<Option<ReceivedDraft>> {
    let Some(transfer) = &card.handoff else {
        return Ok(None);
    };
    if !card.dir.is_empty() {
        return Ok(None);
    }
    let main = git.ok(&["rev-parse", git::MAIN_REF])?;
    if !git.is_reachable_ancestor(&transfer.base, &main)? {
        return err(
            "handoff_waiting",
            "上一台机器的交接基线尚未同步到本机主干，等待同步完成",
        );
    }
    if let Some(ver) = &transfer.version
        && !git.has_commit(ver)?
    {
        return err(
            "handoff_waiting",
            "上一台机器的交接版本尚未同步到本机，等待同步完成",
        );
    }
    let mut view = publish_dir(dir, None)?;
    let mut dir_base = view["base"]
        .as_str()
        .ok_or_else(|| Error::new("publish", "接手目录缺少基线"))?
        .to_owned();
    if !git.is_ancestor(&transfer.base, &dir_base)? {
        center::command_json(dir, &["sync"])?;
        view = publish_dir(dir, None)?;
        dir_base = view["base"]
            .as_str()
            .ok_or_else(|| Error::new("publish", "接手目录缺少基线"))?
            .to_owned();
        if !git.is_ancestor(&transfer.base, &dir_base)? {
            return err("handoff_verify", "接手目录未能跟上交接基线");
        }
    }
    let Some(ver) = &transfer.version else {
        return Ok(None);
    };
    let parents = git.commit_parents(ver)?;
    if parents.as_slice() != [transfer.base.as_str()] {
        return err(
            "handoff",
            format!("交接版本 {ver} 的基线与交接记录 {} 不一致", transfer.base),
        );
    }
    let ours = view["carried_version"]
        .as_str()
        .or_else(|| view["head"].as_str())
        .ok_or_else(|| Error::new("publish", "没有取得接手目录版本"))?;
    let ours_tree = git.tree_of(ours)?;
    let dir_base_tree = git.tree_of(&dir_base)?;
    let ver_tree = git.tree_of(ver)?;
    let incoming_tree = if transfer.base == dir_base {
        ver_tree
    } else {
        merge_tree(dir, &transfer.base, ver, &dir_base)?
    };
    let target_tree = if ours_tree == dir_base_tree || ours_tree == incoming_tree {
        incoming_tree
    } else {
        merge_tree(dir, &dir_base, ours, &incoming_tree)?
    };
    apply_tree(git, &card.id, dir, &ours_tree, &target_tree)?;
    verify_worktree(git, dir, &dir_base_tree, &target_tree)?;
    if target_tree == dir_base_tree {
        return Ok(None);
    }

    // 认领时留下接手目录自己的版本。草稿可能已在认领前记下。
    let recorded = if target_tree == ours_tree && view["carried_version"].is_string() {
        view
    } else {
        publish_dir(dir, None)?
    };
    let change = recorded["status"]["change"]["id"].as_str();
    let version = recorded["carried_version"].as_str();
    if let (Some(change), Some(version)) = (change, version)
        && git.tree_of(version)? == target_tree
    {
        return Ok(Some(ReceivedDraft {
            change: change.into(),
            version: version.into(),
        }));
    }
    err("handoff_verify", "接手目录记下的版本和核对过的文件不一致")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::{Card, Plan};
    use std::path::PathBuf;

    struct TempGit {
        root: PathBuf,
        git: Git,
    }

    impl TempGit {
        fn new(name: &str) -> Self {
            let suffix = getrandom::u64().unwrap();
            let root = std::env::temp_dir().join(format!("aigit-card-{name}-{suffix:016x}"));
            fs::create_dir_all(&root).unwrap();
            let run = |args: &[&str]| {
                git::output(git::command(&root).args(args), None)
                    .unwrap()
                    .checked(|| format!("git {args:?}"))
                    .unwrap()
            };
            run(&["init", "-q", "-b", "main"]);
            run(&["config", "user.name", "test"]);
            run(&["config", "user.email", "test@example.com"]);
            run(&["commit", "--allow-empty", "-qm", "init"]);
            let head = run(&["rev-parse", "HEAD"]).text();
            run(&["update-ref", git::MAIN_REF, &head]);
            let dirs = git::discover_dirs(&root, false).unwrap();
            let g = Git {
                data_dir: dirs.data_dir(),
                common_dir: dirs.common_dir,
                config_error: Some("config"),
            };
            Self { root, git: g }
        }
    }

    impl Drop for TempGit {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn repeated_handoff_history_grows_linearly_without_json_nesting() {
        let tmp = TempGit::new("handoff-growth");
        let main = tmp.git.ok(&["rev-parse", git::MAIN_REF]).unwrap();
        let plan = Plan {
            goal: Some("重复换机".into()),
            to: Some("demo".into()),
            model: Some("m".into()),
            effort: Some("high".into()),
            ..Plan::default()
        };
        let mut card = Card::queue("deadbeef".into(), plan, None, main);
        let history = History::default();
        let mut sizes = Vec::new();
        for i in 1..=16 {
            card.plan.on = None;
            pass(&tmp.git, &history, &mut card, format!("{i:032x}")).unwrap();
            let transfer = card.handoff.as_ref().unwrap();
            assert_eq!(transfer.history.len(), i);
            let encoded = serde_json::to_vec(transfer).unwrap();
            sizes.push(encoded.len());
        }
        assert!(
            sizes[15] < sizes[0] * 16 + 128,
            "期望线性增长，实际大小序列：{sizes:?}"
        );
        // 第 16 次不应出现旧的翻倍爆炸（此前为 1,115,506 字节）
        assert!(sizes[15] < 2048, "sizes={sizes:?}");
    }

    #[test]
    fn verify_blobs_reports_exact_mismatched_file() {
        let tmp = TempGit::new("handoff-verify");
        let base_tree = tmp.git.tree_of("HEAD").unwrap();
        fs::write(tmp.root.join("mismatch.txt"), "expected\n").unwrap();
        git::output(git::command(&tmp.root).args(["add", "mismatch.txt"]), None)
            .unwrap()
            .checked(|| "git add".into())
            .unwrap();
        let target_tree = git::output(git::command(&tmp.root).args(["write-tree"]), None)
            .unwrap()
            .checked(|| "git write-tree".into())
            .unwrap()
            .text();
        assert!(
            verify_blobs(&tmp.git, &tmp.root, &base_tree, &target_tree)
                .unwrap()
                .is_empty()
        );
        // 篡改真实磁盘文件，核对应指出具体文件名。
        fs::write(tmp.root.join("mismatch.txt"), "stale\n").unwrap();
        let bad = verify_blobs(&tmp.git, &tmp.root, &base_tree, &target_tree).unwrap();
        assert_eq!(bad, vec!["mismatch.txt".to_string()]);
    }
}
