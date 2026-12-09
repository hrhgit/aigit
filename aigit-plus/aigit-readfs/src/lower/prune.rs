//! 旧下层清理（`aigit-readfs cow prune`）与换下层时的顺带清理。
//!
//! 规则参照 `git gc` / `git worktree prune`：
//! 1. **按引用保留**：当前主干（`refs/aigit/main`）和仓库里每个工作树（无论挂着还是卸着）的层目录
//!    记着的下层，以及调用方额外传入的 `--layer` 记着的下层，一律不删；
//! 2. **加宽限期**：没被引用的下层，距上次构建或上次释放（取目录和锁文件里较新的修改时间）
//!    超过宽限期（默认 24 小时，git 配置 `aigit.cowPruneExpire` 或 `--expire`）才删；
//! 3. **活挂载绝对不删**：每个下层对应 `<库>/.locks/<提交>.lock`；挂着、换下层、硬链接构建期间
//!    由内核持共享锁（`flock(LOCK_SH)`），清理前必须抢到排他锁（`LOCK_EX | LOCK_NB`），
//!    抢不到就不删。进程死掉时内核自动放锁，不会卡住清理。

use super::{LOCKS_DIR, is_commit_hex};
use crate::slots::{io_error, try_lock, try_lock_dir, try_lock_exclusive_checked};
use crate::{Error, Result};
use aigit_plugin_kit::git;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 默认宽限期：24 小时（可通过 `aigit.cowPruneExpire` 或 `--expire` 调整）。
pub const DEFAULT_EXPIRE_SECS: u64 = 24 * 3600;
/// `cow follow` 顺带清理的默认触发阈值：下层数超过此值才检查（`aigit.cowAutoPrune`，0 关闭）。
pub const AUTO_PRUNE_THRESHOLD_DEFAULT: usize = 32;
/// `cow follow` 顺带清理的冷却时间：5 分钟内已检查过就跳过。
const AUTO_PRUNE_COOLDOWN: Duration = Duration::from_secs(300);

/// 清理参数。
#[derive(Debug, Clone)]
pub struct PruneOptions {
    pub store: PathBuf,
    pub repo: Option<PathBuf>,
    pub expire: Duration,
    pub extra_layers: Vec<PathBuf>,
    pub dry_run: bool,
}

/// 为什么把剩下的下层留着。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct KeptCounts {
    /// 当前主干提交。
    pub main: usize,
    /// 工作树或 `--layer` 记着正在用的提交（即使当前没挂着）。
    pub referenced: usize,
    /// 有活进程正持共享锁挂着或读着的提交。
    pub mounted: usize,
    /// 还在宽限期内。
    pub recent: usize,
}

/// 一次清理的结果。
#[derive(Debug, Clone, Serialize)]
pub struct PruneReport {
    pub store: PathBuf,
    pub dry_run: bool,
    pub expire_secs: u64,
    pub pruned: Vec<String>,
    pub pruned_tmp: Vec<String>,
    pub kept: KeptCounts,
}

/// 解析时长：`now`、`0`、纯秒数，或带 `s`/`m`/`h`/`d`/`w` 后缀。
pub fn parse_duration(text: &str) -> Result<Duration> {
    let raw = text.trim();
    let lower = raw.to_ascii_lowercase();
    if lower == "now" || lower == "0" {
        return Ok(Duration::ZERO);
    }
    let (num, mul) = match lower.as_bytes().last() {
        Some(b's') => (&lower[..lower.len() - 1], 1u64),
        Some(b'm') => (&lower[..lower.len() - 1], 60),
        Some(b'h') => (&lower[..lower.len() - 1], 3600),
        Some(b'd') => (&lower[..lower.len() - 1], 86_400),
        Some(b'w') => (&lower[..lower.len() - 1], 7 * 86_400),
        _ => (lower.as_str(), 1),
    };
    let n: u64 = num.parse().map_err(|_| {
        Error::new(
            "usage",
            format!("看不懂时长 {raw:?}：写成秒数，或带 s/m/h/d/w（如 24h、7d），或 now"),
        )
    })?;
    let secs = n
        .checked_mul(mul)
        .ok_or_else(|| Error::new("usage", format!("时长 {raw:?} 太大")))?;
    Ok(Duration::from_secs(secs))
}

/// 清理下层库 `opts.store` 里不再被引用、已过宽限期、且没有活挂载锁着的旧下层和孤儿临时目录。
pub fn prune(opts: &PruneOptions) -> Result<PruneReport> {
    if !opts.store.exists() {
        return Ok(PruneReport {
            store: opts.store.clone(),
            dry_run: opts.dry_run,
            expire_secs: opts.expire.as_secs(),
            pruned: vec![],
            pruned_tmp: vec![],
            kept: KeptCounts::default(),
        });
    }
    let store = std::fs::canonicalize(&opts.store).map_err(|e| io_error(&opts.store, e))?;
    let (main_commit, referenced) = collect_refs(&store, opts.repo.as_deref(), &opts.extra_layers)?;
    let now = SystemTime::now();
    let locks_dir = store.join(LOCKS_DIR);

    let mut report = PruneReport {
        store: store.clone(),
        dry_run: opts.dry_run,
        expire_secs: opts.expire.as_secs(),
        pruned: vec![],
        pruned_tmp: vec![],
        kept: KeptCounts::default(),
    };

    for entry in std::fs::read_dir(&store).map_err(|e| io_error(&store, e))? {
        let entry = entry.map_err(|e| io_error(&store, e))?;
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        if name.starts_with(".tmp-") || name.starts_with(".trash-") {
            if prune_orphan_tmp(&path, opts.dry_run)? {
                report.pruned_tmp.push(name.to_string());
            }
            continue;
        }
        if !is_commit_hex(name) {
            continue;
        }
        if main_commit.as_deref() == Some(name) {
            report.kept.main += 1;
            continue;
        }
        if referenced.contains(name) {
            report.kept.referenced += 1;
            continue;
        }
        let lock_path = locks_dir.join(format!("{name}.lock"));
        if opts.dry_run {
            classify_dry_run(&path, &lock_path, now, opts.expire, name, &mut report)?;
        } else {
            prune_one(
                &store,
                &path,
                &lock_path,
                now,
                opts.expire,
                name,
                &mut report,
            )?;
        }
    }

    if !opts.dry_run {
        sweep_dangling_locks(&store, &locks_dir);
    }
    report.pruned.sort();
    report.pruned_tmp.sort();
    Ok(report)
}

/// 换下层之后顺带检查是否需要自动清理：看 `aigit.cowAutoPrune` 阈值与 5 分钟冷却，不阻塞其他目录。
pub fn auto_prune_if_needed(repo: &Path, store: &Path) -> Result<Option<PruneReport>> {
    let g = git::Git::discover(repo, false)?;
    let threshold = match g.config("aigit.cowAutoPrune")? {
        Some(v) if !v.trim().is_empty() => v
            .trim()
            .parse::<usize>()
            .map_err(|_| Error::new("config", format!("aigit.cowAutoPrune 不是非负整数：{v:?}")))?,
        _ => AUTO_PRUNE_THRESHOLD_DEFAULT,
    };
    if threshold == 0 {
        return Ok(None);
    }
    let stamp = store.join(".last-prune");
    if let Ok(meta) = std::fs::metadata(&stamp)
        && let Ok(mtime) = meta.modified()
        && SystemTime::now()
            .duration_since(mtime)
            .is_ok_and(|age| age < AUTO_PRUNE_COOLDOWN)
    {
        return Ok(None);
    }
    let count = count_lowers(store);
    if count <= threshold {
        return Ok(None);
    }
    let Some(_guard) = try_lock(&store.join(".prune.lock"))? else {
        return Ok(None);
    };
    let expire = match g.config("aigit.cowPruneExpire")? {
        Some(v) if !v.trim().is_empty() => parse_duration(&v)?,
        _ => Duration::from_secs(DEFAULT_EXPIRE_SECS),
    };
    let report = prune(&PruneOptions {
        store: store.to_path_buf(),
        repo: Some(repo.to_path_buf()),
        expire,
        extra_layers: vec![],
        dry_run: false,
    })?;
    let _ = std::fs::write(&stamp, b"");
    Ok(Some(report))
}

fn count_lowers(store: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(store) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|ft| ft.is_dir())
                && e.file_name().to_str().is_some_and(is_commit_hex)
        })
        .count()
}

fn prune_orphan_tmp(dir: &Path, dry_run: bool) -> Result<bool> {
    let Ok(Some(lock)) = try_lock_dir(dir) else {
        return Ok(false);
    };
    drop(lock);
    if !dry_run {
        let _ = std::fs::remove_dir_all(dir);
    }
    Ok(true)
}

fn last_used(dir: &Path, lock_path: &Path) -> SystemTime {
    let dir_t = std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let lock_t = std::fs::metadata(lock_path)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    dir_t.max(lock_t)
}

fn is_recent(dir: &Path, lock_path: &Path, now: SystemTime, expire: Duration) -> bool {
    if expire.is_zero() {
        return false;
    }
    let used = last_used(dir, lock_path);
    match now.duration_since(used) {
        Ok(age) => age < expire,
        // 修改时间在未来（时钟回拨等）：保守当作未过期，不误删。
        Err(_) => true,
    }
}

fn classify_dry_run(
    path: &Path,
    lock_path: &Path,
    now: SystemTime,
    expire: Duration,
    name: &str,
    report: &mut PruneReport,
) -> Result<()> {
    if lock_path.exists() {
        let Some(guard) = try_lock_exclusive_checked(lock_path)? else {
            report.kept.mounted += 1;
            return Ok(());
        };
        drop(guard);
    }
    if is_recent(path, lock_path, now, expire) {
        report.kept.recent += 1;
        return Ok(());
    }
    report.pruned.push(name.to_string());
    Ok(())
}

fn prune_one(
    store: &Path,
    path: &Path,
    lock_path: &Path,
    now: SystemTime,
    expire: Duration,
    name: &str,
    report: &mut PruneReport,
) -> Result<()> {
    if let Some(locks) = lock_path.parent() {
        std::fs::create_dir_all(locks).map_err(|e| io_error(locks, e))?;
    }
    let Some(ex_lock) = try_lock_exclusive_checked(lock_path)? else {
        report.kept.mounted += 1;
        return Ok(());
    };
    if !path.is_dir() {
        return Ok(());
    }
    if is_recent(path, lock_path, now, expire) {
        report.kept.recent += 1;
        return Ok(());
    }
    let trash = store.join(format!(".trash-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&trash);
    std::fs::rename(path, &trash).map_err(|e| io_error(path, e))?;
    // 下层已原位改名移走，此时仍持排他锁再删锁文件；持共享锁一侧有 inode 核对，无竞态。
    let _ = std::fs::remove_file(lock_path);
    drop(ex_lock);
    let _trash_lock = try_lock_dir(&trash).ok().flatten();
    std::fs::remove_dir_all(&trash).map_err(|e| io_error(&trash, e))?;
    report.pruned.push(name.to_string());
    Ok(())
}

/// 清掉对应下层目录已不存在且无人锁着的残余 `.locks/<commit>.lock` 文件。
fn sweep_dangling_locks(store: &Path, locks_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(locks_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let Some(commit) = s.strip_suffix(".lock") else {
            continue;
        };
        if !is_commit_hex(commit) || store.join(commit).exists() {
            continue;
        }
        let path = entry.path();
        if let Ok(Some(ex)) = try_lock_exclusive_checked(&path) {
            if !store.join(commit).exists() {
                let _ = std::fs::remove_file(&path);
            }
            drop(ex);
        }
    }
}

fn collect_refs(
    store: &Path,
    repo: Option<&Path>,
    extra_layers: &[PathBuf],
) -> Result<(Option<String>, HashSet<String>)> {
    let mut main_commit = None;
    let mut refs = HashSet::new();
    let mut record_layer = |layer: &Path| {
        if let Ok(Some(lower)) = crate::read_lower(layer) {
            let lower = std::fs::canonicalize(&lower).unwrap_or(lower);
            if lower.parent() == Some(store)
                && let Some(name) = lower.file_name().and_then(|n| n.to_str())
                && is_commit_hex(name)
            {
                refs.insert(name.to_string());
            }
        }
    };
    for layer in extra_layers {
        record_layer(layer);
    }
    if let Some(repo) = repo {
        let g = git::Git::discover(repo, false)?;
        main_commit = g.main_commit()?;
        for layer in discover_worktree_layers(&g.common_dir) {
            record_layer(&layer);
        }
    }
    Ok((main_commit, refs))
}

/// 扫描 `<common_dir>/worktrees/*/` 找出每个写时复制工作树对应的层目录（无论是否挂着）。
fn discover_worktree_layers(common_dir: &Path) -> Vec<PathBuf> {
    let mut layers = Vec::new();
    let Ok(entries) = std::fs::read_dir(common_dir.join("worktrees")) else {
        return layers;
    };
    for entry in entries.flatten() {
        let wt_gitdir = entry.path();
        if !wt_gitdir.is_dir() {
            continue;
        }
        let default_layer = wt_gitdir.join("aigit-cow");
        if default_layer.is_dir() {
            layers.push(default_layer);
        }
        let cfg = wt_gitdir.join("config.worktree");
        if !cfg.is_file() {
            continue;
        }
        if let Some(layer) = read_config_file_key(&cfg, "aigit.cowLayer") {
            layers.push(PathBuf::from(layer));
        } else if let Some(cmd) = read_config_file_key(&cfg, "aigit.followCommand")
            && let Some(layer) = parse_layer_from_follow_cmd(&cmd)
        {
            layers.push(PathBuf::from(layer));
        }
    }
    layers
}

fn read_config_file_key(cfg: &Path, key: &str) -> Option<String> {
    let dir = cfg.parent()?;
    let out = git::output(
        git::command(dir)
            .args(["config", "--file"])
            .arg(cfg)
            .args(["--get", key]),
        None,
    )
    .ok()?;
    (out.code == 0)
        .then(|| out.text())
        .filter(|s| !s.is_empty())
}

/// 兼容旧版 `cow init` 只写 `aigit.followCommand` 未写 `aigit.cowLayer` 的工作树：
/// 解析 `'…' cow follow --layer '<层目录>' --store …` 里的 `--layer` 参数。
fn parse_layer_from_follow_cmd(cmd: &str) -> Option<String> {
    let idx = cmd.find("--layer ")?;
    let rest = cmd[idx + "--layer ".len()..].trim_start();
    if let Some(after_quote) = rest.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = after_quote.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if rest_starts_with_escaped_quote(&mut chars) {
                    out.push('\'');
                } else {
                    return (!out.is_empty()).then_some(out);
                }
            } else {
                out.push(c);
            }
        }
        None
    } else {
        let token = rest.split_whitespace().next()?;
        (!token.is_empty()).then(|| token.to_string())
    }
}

fn rest_starts_with_escaped_quote(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let mut clone = chars.clone();
    if clone.next() == Some('\\') && clone.next() == Some('\'') && clone.next() == Some('\'') {
        chars.next();
        chars.next();
        chars.next();
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations_and_rejects_bad_ones() {
        assert_eq!(parse_duration("now").unwrap(), Duration::ZERO);
        assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
        assert_eq!(parse_duration("45").unwrap(), Duration::from_secs(45));
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(parse_duration("24h").unwrap(), Duration::from_secs(86_400));
        assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(604_800));
        assert_eq!(
            parse_duration("2w").unwrap(),
            Duration::from_secs(14 * 86_400)
        );
        assert_eq!(parse_duration("abc").unwrap_err().code, "usage");
        assert_eq!(parse_duration("-1h").unwrap_err().code, "usage");
    }

    #[test]
    fn extracts_layer_from_legacy_follow_command() {
        let cmd = "'/usr/bin/aigit-readfs' cow follow --layer '/srv/my layer/w1' --store '/srv/s'";
        assert_eq!(
            parse_layer_from_follow_cmd(cmd).as_deref(),
            Some("/srv/my layer/w1")
        );
        let quoted = r"'/bin/r' cow follow --layer '/srv/a'\''b/w2' --store '/srv/s'";
        assert_eq!(
            parse_layer_from_follow_cmd(quoted).as_deref(),
            Some("/srv/a'b/w2")
        );
    }
}
