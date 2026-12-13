//! 工作目录状态与“内容是否全在主干里”的统一判定（`du` 与 `prune` 共用）。

use crate::{Error, Repo, Result};
use aigit_plugin_kit::fsutil::DirMap;
use aigit_plugin_kit::owned;
use aigit_plugin_kit::{aigit, git};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const PATHSPEC_CHUNK: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
enum TreeEntry {
    Present { mode: String, oid: String },
    Absent,
}

/// 工作区是否干净（没有改了没提交的、没有暂存差异、没有未跟踪文件、也没有被
/// `--skip-worktree` / `--assume-unchanged` 藏起来的本地改动）。
/// 带 `--no-optional-locks`，避免只读检查顺手改写 `<git_dir>/index`、抬高修改时间或撞锁；
/// 显式传 `--untracked-files=normal --ignore-submodules=none`，不受仓库配置弱化。
pub fn is_worktree_clean(wt: &Path) -> Result<bool> {
    let mut cmd = git::command(wt);
    cmd.args([
        "--no-optional-locks",
        "status",
        "--porcelain",
        "--untracked-files=normal",
        "--ignore-submodules=none",
    ]);
    let out = git::output(&mut cmd, None)?
        .checked(|| format!("git -C {} status --porcelain", wt.display()))?;
    if !out.stdout.is_empty() {
        return Ok(false);
    }
    has_no_hidden_index_edits(wt)
}

/// 检查索引里被标了 `skip-worktree`（`S`）或 `assume-unchanged`（小写标记）的条目在盘上
/// 是否有被 `git status` 跳过的本地修改；真正的稀疏检出缺文件（`S` 且盘上不存在）视为干净。
fn has_no_hidden_index_edits(wt: &Path) -> Result<bool> {
    let mut cmd = git::command(wt);
    cmd.args(["--no-optional-locks", "ls-files", "-v", "-s", "-z"]);
    let out = git::output(&mut cmd, None)?
        .checked(|| format!("git -C {} ls-files -v -s -z", wt.display()))?;
    for rec in out.records() {
        let Some((tag, mode, oid, rel)) = parse_ls_files_vs_record(&rec) else {
            continue;
        };
        if tag == b'H' {
            continue;
        }
        if tag == b'S' {
            if !owned::parents_real(wt, rel) {
                return Ok(false);
            }
            match fs::symlink_metadata(wt.join(rel)) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(_) => return Ok(false),
                Ok(meta) => {
                    if !index_entry_matches_disk(wt, rel, mode, oid, &meta)? {
                        return Ok(false);
                    }
                }
            }
            continue;
        }
        if tag.is_ascii_lowercase() {
            if !owned::parents_real(wt, rel) {
                return Ok(false);
            }
            let Ok(meta) = fs::symlink_metadata(wt.join(rel)) else {
                return Ok(false);
            };
            if !index_entry_matches_disk(wt, rel, mode, oid, &meta)? {
                return Ok(false);
            }
            continue;
        }
        return Ok(false);
    }
    Ok(true)
}

fn index_entry_matches_disk(
    wt: &Path,
    rel: &str,
    mode: &str,
    expected_oid: &str,
    meta: &fs::Metadata,
) -> Result<bool> {
    match mode {
        "100644" | "100755" => {
            if !meta.file_type().is_file() {
                return Ok(false);
            }
            let mut cmd = git::command(wt);
            cmd.args(["--no-optional-locks", "hash-object", "--", rel]);
            let out = git::output(&mut cmd, None)?;
            Ok(out.code == 0 && out.text() == expected_oid)
        }
        "120000" => {
            if !meta.file_type().is_symlink() {
                return Ok(false);
            }
            let Ok(target) = fs::read_link(wt.join(rel)) else {
                return Ok(false);
            };
            let target_str = target.to_string_lossy();
            let mut cmd = git::command(wt);
            cmd.args(["--no-optional-locks", "hash-object", "--stdin"]);
            let out = git::output(&mut cmd, Some(target_str.as_bytes()))?;
            Ok(out.code == 0 && out.text() == expected_oid)
        }
        _ => Ok(false),
    }
}

fn parse_ls_files_vs_record(rec: &str) -> Option<(u8, &str, &str, &str)> {
    let (meta, path) = rec.split_once('\t')?;
    let bytes = meta.as_bytes();
    if bytes.len() < 3 || bytes[1] != b' ' {
        return None;
    }
    let tag = bytes[0];
    let mut parts = meta[2..].split_whitespace();
    let mode = parts.next()?;
    let oid = parts.next()?;
    let _stage = parts.next()?;
    Some((tag, mode, oid, path))
}

/// 询问 `aigit dirs --json` 获取每个工作目录当前开着的改动号；出错显式报错不吞。
/// 中心尚未初始化（`<common_dir>/aigit` 不存在）时返回空表。
pub fn query_aigit_changes(repo: &Repo) -> Result<DirMap<Option<String>>> {
    let mut map = DirMap::new();
    if !repo.data_dir.is_dir() {
        return Ok(map);
    }
    let mut cmd = aigit::command(&repo.common_dir);
    cmd.args(["dirs", "--json"]);
    let out = aigit::output_result(&mut cmd, None)?;
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    if out.code != 0 || val["ok"] != true {
        let msg = val["message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| out.stderr.trim().to_string());
        return Err(Error::new(
            "aigit",
            format!(
                "查询工作目录改动状态失败（aigit dirs --json）：{}",
                if msg.is_empty() {
                    "退出码非 0"
                } else {
                    &msg
                }
            ),
        ));
    }
    if let Some(dirs) = val["dirs"].as_array() {
        for item in dirs {
            let Some(dir) = item["dir"].as_str() else {
                continue;
            };
            let change = item["change"].as_str().map(str::to_string);
            map.insert(PathBuf::from(dir), change);
        }
    }
    Ok(map)
}

/// 判断工作目录 `HEAD` 的内容是否已经全部进入主干：
///
/// 1. `HEAD` 是主干祖先（含等于主干）→ 是；
/// 2. 相对 `base = merge-base(HEAD, main)`，`HEAD` 改过的路径集合为空（例如刚做过“并入主干”合并提交且树与所并主干一致，即便之后主干又前进了）→ 是；
/// 3. `HEAD` 改过的每个路径，在当前主干 `main` 上都是同样的 `(mode, oid)`（或同为删除）→ 是；
/// 4. 否则若 `merge-tree --write-tree --merge-base base main HEAD` 无冲突且结果树等于 `main^{tree}`（例如并发改同一文件不同处并已落地但本目录未同步）→ 是；
/// 5. 否则若余下每个不一致的路径都在主干可达历史 `base..main` 上出现过与 `HEAD` 完全一致的 `(mode, oid)`（含合并提交侧边带进来的落地，即已进主干、主干后来又改过）→ 是；
/// 6. 其余一律返回 `false`，不误删未进主干的改动。
pub fn is_content_in_trunk(repo: &Repo, wt: &Path, main_commit: Option<&str>) -> Result<bool> {
    let Some(main) = main_commit else {
        return Ok(false);
    };
    let mut head_cmd = git::command(wt);
    head_cmd.args(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);
    let head_out = git::output(&mut head_cmd, None)?;
    if head_out.code != 0 {
        return Ok(false);
    }
    let head = head_out.text();
    if head.is_empty() {
        return Ok(false);
    }
    if head == main {
        return Ok(true);
    }

    let Ok(Some(base)) = repo.merge_base(&head, main) else {
        return Ok(false);
    };
    if base == head {
        return Ok(true);
    }

    let changed = diff_tree_entries(repo, &base, &head)?;
    if changed.is_empty() {
        return Ok(true);
    }

    let paths: Vec<&str> = changed.iter().map(|(p, _)| p.as_str()).collect();
    let main_entries = ls_tree_entries(repo, main, &paths)?;
    let mut mismatched: Vec<(&str, &TreeEntry)> = Vec::new();
    for (path, head_entry) in &changed {
        let main_entry = main_entries
            .get(path.as_str())
            .unwrap_or(&TreeEntry::Absent);
        if main_entry != head_entry {
            mismatched.push((path.as_str(), head_entry));
        }
    }
    if mismatched.is_empty() {
        return Ok(true);
    }

    if merge_tree_matches_main(repo, &base, main, &head)? {
        return Ok(true);
    }

    all_appeared_in_trunk_history(repo, &base, main, &mismatched)
}

fn diff_tree_entries(repo: &Repo, base: &str, head: &str) -> Result<Vec<(String, TreeEntry)>> {
    let out = repo.checked(&[
        "diff-tree",
        "-r",
        "--no-renames",
        "--no-abbrev",
        "-z",
        base,
        head,
    ])?;
    Ok(parse_raw_diff_z(&out.stdout))
}

fn ls_tree_entries(
    repo: &Repo,
    commit: &str,
    paths: &[&str],
) -> Result<HashMap<String, TreeEntry>> {
    let mut out_map = HashMap::new();
    for chunk in paths.chunks(PATHSPEC_CHUNK) {
        let mut cmd = repo.command();
        cmd.args(["--literal-pathspecs", "ls-tree", "-z", commit, "--"]);
        cmd.args(chunk);
        let out = git::output(&mut cmd, None)?.checked(|| format!("git ls-tree -z {commit}"))?;
        for rec in out.records() {
            if let Some((path, entry)) = parse_ls_tree_record(&rec) {
                out_map.insert(path, entry);
            }
        }
    }
    Ok(out_map)
}

fn merge_tree_matches_main(repo: &Repo, base: &str, main: &str, head: &str) -> Result<bool> {
    let out = repo.run(&[
        "merge-tree",
        "--write-tree",
        "--merge-base",
        base,
        main,
        head,
    ])?;
    if out.code != 0 {
        return Ok(false);
    }
    let merged_tree = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if merged_tree.is_empty() {
        return Ok(false);
    }
    let main_tree = repo.ok(&["rev-parse", "--verify", &format!("{main}^{{tree}}")])?;
    Ok(merged_tree == main_tree)
}

fn all_appeared_in_trunk_history(
    repo: &Repo,
    base: &str,
    main: &str,
    mismatched: &[(&str, &TreeEntry)],
) -> Result<bool> {
    let wanted: HashMap<&str, &TreeEntry> = mismatched.iter().copied().collect();
    let mut matched: HashSet<&str> = HashSet::new();
    let range = format!("{base}..{main}");
    let paths: Vec<&str> = mismatched.iter().map(|(p, _)| *p).collect();

    for chunk in paths.chunks(PATHSPEC_CHUNK) {
        let mut cmd = repo.command();
        cmd.args([
            "-c",
            "log.showSignature=false",
            "--literal-pathspecs",
            "log",
            "--raw",
            "-m",
            "--full-history",
            "--no-renames",
            "--no-abbrev",
            "-z",
            "--format=",
            &range,
            "--",
        ]);
        cmd.args(chunk);
        let out = git::output(&mut cmd, None)?.checked(|| format!("git log --raw {range}"))?;
        for (path, entry) in parse_raw_diff_z(&out.stdout) {
            if let Some((&k, &expected)) = wanted.get_key_value(path.as_str())
                && expected == &entry
            {
                matched.insert(k);
            }
        }
    }

    Ok(matched.len() == wanted.len())
}

fn parse_raw_diff_z(stdout: &[u8]) -> Vec<(String, TreeEntry)> {
    let mut out = Vec::new();
    let mut iter = stdout.split(|&b| b == 0);
    while let Some(meta_bytes) = iter.next() {
        let meta = String::from_utf8_lossy(meta_bytes);
        let trimmed = meta.trim_start_matches('\n');
        let Some(rest) = trimmed.strip_prefix(':') else {
            continue;
        };
        let Some(path_bytes) = iter.next() else {
            break;
        };
        let mut fields = rest.split_whitespace();
        let (_src_mode, Some(dst_mode), _src_oid, Some(dst_oid)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        let entry = if dst_mode == "000000" {
            TreeEntry::Absent
        } else {
            TreeEntry::Present {
                mode: dst_mode.to_string(),
                oid: dst_oid.to_string(),
            }
        };
        out.push((path, entry));
    }
    out
}

fn parse_ls_tree_record(rec: &str) -> Option<(String, TreeEntry)> {
    let (meta, path) = rec.split_once('\t')?;
    let mut parts = meta.split_whitespace();
    let mode = parts.next()?;
    let _kind = parts.next()?;
    let oid = parts.next()?;
    Some((
        path.to_string(),
        TreeEntry::Present {
            mode: mode.to_string(),
            oid: oid.to_string(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_raw_diff_and_ls_tree_records() {
        let raw = concat!(
            ":100644 100644 1111 2222 M\0sub/a.txt\0",
            ":100644 000000 3333 0000 D\0gone.txt\0",
            "\n:000000 100755 0000 4444 A\0run.sh\0",
        );
        assert_eq!(
            parse_raw_diff_z(raw.as_bytes()),
            vec![
                (
                    "sub/a.txt".into(),
                    TreeEntry::Present {
                        mode: "100644".into(),
                        oid: "2222".into(),
                    }
                ),
                ("gone.txt".into(), TreeEntry::Absent),
                (
                    "run.sh".into(),
                    TreeEntry::Present {
                        mode: "100755".into(),
                        oid: "4444".into(),
                    }
                ),
            ]
        );
        assert_eq!(
            parse_ls_tree_record("100644 blob 2222\tsub/a.txt"),
            Some((
                "sub/a.txt".into(),
                TreeEntry::Present {
                    mode: "100644".into(),
                    oid: "2222".into(),
                }
            ))
        );
        assert_eq!(
            parse_ls_files_vs_record("S 100644 ce01362503 0\tsub/a.txt"),
            Some((b'S', "100644", "ce01362503", "sub/a.txt"))
        );
        assert_eq!(
            parse_ls_files_vs_record("h 100755 cc628ccd10 0\trun.sh"),
            Some((b'h', "100755", "cc628ccd10", "run.sh"))
        );
    }
}
