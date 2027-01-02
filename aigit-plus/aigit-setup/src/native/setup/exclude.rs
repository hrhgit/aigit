//! Shared `<git-common-dir>/info/exclude` block update helpers for adapters.

use super::owned::{is_setup_owned, tracked_under, walk_host_files};
use aigit_plugin_kit::{Error, Result, fsutil, git};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub const EXCLUDE_START: &str = "# aigit-setup start";
pub const EXCLUDE_END: &str = "# aigit-setup end";
pub const EXCLUDE_REL: &str = "info/exclude";
const EXCLUDE_LOCK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_EXCLUDE_RETRIES: usize = 8;
const MAX_EXCLUDE_PROTECT: usize = 200;
const ENV_EXCLUDE_PAUSE: &str = "AIGIT_SETUP_EXCLUDE_TEST_PAUSE";

pub fn exclude_test_pause(point: &str) {
    let Ok(spec) = std::env::var(ENV_EXCLUDE_PAUSE) else {
        return;
    };
    let Some(dir) = spec.split(',').find_map(|item| {
        let (name, path) = item.split_once(':')?;
        (name.trim() == point && !path.is_empty()).then(|| PathBuf::from(path))
    }) else {
        return;
    };
    static FIRED: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    let key = format!("{point}:{}", dir.display());
    if !FIRED
        .get_or_init(|| Mutex::new(BTreeSet::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key)
    {
        return;
    }
    let _ = fs::create_dir_all(&dir);
    let _ = fsutil::write_atomic(&dir.join("reached"), b"1\n", false, false);
    let go = dir.join("go");
    let _ = fsutil::wait_backoff(
        Duration::from_secs(30),
        Duration::from_millis(2),
        Duration::from_millis(20),
        || Ok::<Option<()>, ()>(go.exists().then_some(())),
    );
}

pub fn ensure_exclude_safe(common_dir: &Path, path: &Path) -> Result<()> {
    let info_dir = common_dir.join("info");
    if fs::symlink_metadata(&info_dir).is_ok_and(|m| m.file_type().is_symlink() || !m.is_dir()) {
        return Err(Error::new(
            "io",
            format!("{} 是符号链接或非普通目录，拒绝写入", info_dir.display()),
        ));
    }
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
        return Err(Error::new(
            "io",
            format!("{} 是符号链接或非普通文件，拒绝覆盖", path.display()),
        ));
    }
    Ok(())
}

fn read_text_or_empty(path: &Path) -> std::result::Result<String, String> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(s),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("读取 {} 失败：{e}", path.display())),
    }
}

fn plan_exclude_root(
    git: &git::Git,
    dir: &Path,
    root: &str,
    line: &str,
    outside: &[String],
    managed: &[String],
    enable: bool,
) -> std::result::Result<(Option<Vec<String>>, Option<String>), String> {
    let mut desired = managed.to_vec();
    if enable {
        if desired.contains(&line.to_string())
            || covered_outside(outside, root)
            || !tracked_under(dir, root.trim_matches('/'))
                .map_err(|e| e.message)?
                .is_empty()
        {
            return Ok((None, None));
        }
        let foreign = visible_foreign_in_worktrees(git, root)?;
        if !foreign.is_empty() {
            return Ok((
                None,
                Some(format!(
                    "不加 {line}：这些已有文件原来就被 git 看见、不是本程序创建的，不强行忽略（其它目录里本程序新生成的同名文件也会被看见）：{}",
                    foreign.join("、")
                )),
            ));
        }
        desired.push(line.to_string());
    } else {
        if !desired.iter().any(|l| l == line) {
            return Ok((None, None));
        }
        desired.retain(|l| l != line);
        for keep in surviving_paths(git, root, line) {
            if !desired.contains(&keep) {
                desired.push(keep);
            }
        }
    }
    desired.sort();
    desired.dedup();
    Ok((Some(desired), None))
}

/// Add or remove one exact host root line in `<common_dir>/info/exclude` under the shared lock.
pub fn update_exclude_root(
    dir: &Path,
    root: &str,
    enable: bool,
) -> std::result::Result<(bool, Option<String>), String> {
    let git = git::Git::discover(dir, false).map_err(|e| e.message)?;
    let line = format!("/{}", root.trim_start_matches('/'));
    let path = git.common_dir.join("info").join("exclude");
    for _ in 0..MAX_EXCLUDE_RETRIES {
        let content = read_text_or_empty(&path)?;
        let (before, managed, after, has_block) = split_exclude(&content);
        let outside: Vec<String> = before.into_iter().chain(after).collect();
        let (desired, note) =
            plan_exclude_root(&git, dir, root, &line, &outside, &managed, enable)?;
        let Some(desired) = desired else {
            return Ok((false, note));
        };
        if desired == managed && (has_block || desired.is_empty()) {
            return Ok((false, note));
        }
        exclude_test_pause("after_plan");
        let lock_file = fsutil::common_file_lock_path(&git.common_dir, EXCLUDE_REL)
            .map_err(|e| format!("无法解析 info/exclude 锁路径：{e}"))?;
        let _guard =
            fsutil::try_lock_common_file_within(&git.common_dir, EXCLUDE_REL, EXCLUDE_LOCK_TIMEOUT)
                .map_err(|e| format!("无法锁定 {}：{e}", lock_file.display()))?
                .ok_or_else(|| {
                    format!(
                        "等待 {} 锁超时，另一处 info/exclude 写入仍在进行，请稍后重试",
                        lock_file.display()
                    )
                })?;
        exclude_test_pause("in_lock");
        ensure_exclude_safe(&git.common_dir, &path).map_err(|e| e.message)?;
        let current = read_text_or_empty(&path)?;
        let (_, cur_managed, _, cur_block) = split_exclude(&current);
        if cur_block != has_block || cur_managed != managed {
            drop(_guard);
            continue;
        }
        let next = join_exclude(&current, &desired);
        if next == current {
            return Ok((false, note));
        }
        fsutil::write_atomic(&path, next.as_bytes(), true, false)
            .map_err(|e| format!("更新 {} 失败：{e}", path.display()))?;
        return Ok((true, note));
    }
    Err(format!(
        "更新 {} 时持续发生并发修改，请稍后重试",
        path.display()
    ))
}

fn split_exclude(content: &str) -> (Vec<String>, Vec<String>, Vec<String>, bool) {
    let lines: Vec<&str> = content.lines().collect();
    let s = lines.iter().position(|l| l.trim() == EXCLUDE_START);
    let e = s.and_then(|i| {
        lines[i + 1..]
            .iter()
            .position(|l| l.trim() == EXCLUDE_END)
            .map(|r| i + 1 + r)
    });
    match (s, e) {
        (Some(s), Some(e)) => (
            lines[..s].iter().map(|l| (*l).to_string()).collect(),
            lines[s + 1..e]
                .iter()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect(),
            lines[e + 1..].iter().map(|l| (*l).to_string()).collect(),
            true,
        ),
        _ => (
            lines.iter().map(|l| (*l).to_string()).collect(),
            Vec::new(),
            Vec::new(),
            false,
        ),
    }
}

fn join_exclude(content: &str, desired: &[String]) -> String {
    let (mut before, _, after, has_block) = split_exclude(content);
    let mut out = Vec::new();
    if desired.is_empty() {
        if after.is_empty() && before.last().is_some_and(String::is_empty) && before.len() >= 2 {
            before.pop();
        }
        out.extend(before.into_iter().chain(after));
    } else {
        out.extend(before);
        if !has_block && !out.is_empty() && !out.last().is_some_and(String::is_empty) {
            out.push(String::new());
        }
        out.push(EXCLUDE_START.into());
        out.extend(desired.iter().cloned());
        out.push(EXCLUDE_END.into());
        out.extend(after);
    }
    if out.is_empty() {
        String::new()
    } else {
        format!("{}\n", out.join("\n"))
    }
}

fn covered_outside(lines: &[String], pattern: &str) -> bool {
    let target = pattern.trim_matches('/');
    lines.iter().any(|raw| {
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('!') {
            return false;
        }
        let line = t.trim_matches('/');
        target == line
            || (target.starts_with(line) && target.as_bytes().get(line.len()) == Some(&b'/'))
    })
}

fn visible_foreign_in_worktrees(
    git: &git::Git,
    root: &str,
) -> std::result::Result<Vec<String>, String> {
    let rel = root.trim_matches('/');
    let wts: Vec<PathBuf> = git
        .worktrees()
        .map_err(|e| e.message)?
        .into_iter()
        .map(|w| w.path)
        .filter(|p| p.is_dir())
        .collect();
    let mut out = Vec::new();
    for wt in &wts {
        if fs::symlink_metadata(wt.join(rel)).is_err() {
            continue;
        }
        let mut cmd = git::command(wt);
        cmd.args(["ls-files", "-o", "--exclude-standard", "-z", "--", rel]);
        let res = git::output(&mut cmd, None).map_err(|e| e.message)?;
        if res.code != 0 {
            return Err(format!("盘点 {} 失败：{}", wt.display(), res.stderr.trim()));
        }
        let label = wt
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| wt.display().to_string());
        for f in res.records() {
            if !is_setup_owned(wt, &f) {
                out.push(format!("{label}:{f}"));
            }
        }
    }
    Ok(out)
}

fn escape_exclude_file(rel: &str) -> Option<String> {
    let rel = rel.trim_matches('/');
    if rel.is_empty() || rel.contains(['\n', '\r']) {
        return None;
    }
    let mut out = String::from("/");
    for ch in rel.chars() {
        if matches!(ch, '*' | '?' | '[' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    let trailing = out.len() - out.trim_end_matches(' ').len();
    if trailing > 0 {
        out.truncate(out.len() - trailing);
        for _ in 0..trailing {
            out.push_str("\\ ");
        }
    }
    Some(out)
}

fn surviving_paths(git: &git::Git, root: &str, fallback_line: &str) -> Vec<String> {
    let Ok(list) = git.worktrees() else {
        return vec![fallback_line.to_string()];
    };
    let mut keep = BTreeSet::new();
    for wt in list.into_iter().map(|w| w.path).filter(|p| p.is_dir()) {
        for f in walk_host_files(&wt, root) {
            let Some(escaped) = escape_exclude_file(&f) else {
                return vec![fallback_line.to_string()];
            };
            keep.insert(escaped);
            if keep.len() > MAX_EXCLUDE_PROTECT {
                return vec![fallback_line.to_string()];
            }
        }
    }
    keep.into_iter().collect()
}
