//! Transitional format 1 -> format 2 center upgrade (`aigit init --upgrade`).
//!
//! Deletion condition: delete this file (together with
//! `crates/aigit-core/src/store/upgrade.rs`, `crates/aigit/tests/upgrade.rs`,
//! `crates/aigit/tests/fixtures/format1/`, and `aigit_core::upgrade`) once
//! `/srv/aigit` has switched to format 2 and one stable release has been cut
//! afterward.
use crate::center::{Center, CenterSession, CliDb};
use crate::workdir;
use aigit_core::Git;
use aigit_core::error::{Error, Result, err};
use aigit_core::git::MAIN;
use aigit_core::platform::{self, LockGuard};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

const CENTER_LOCKS: &[(&str, &str)] = &[
    ("queue.lock", "队列写入（落地、撤回、取消或写结论）"),
    ("runner.lock", "队列后台处理程序（aigit queue run）"),
    ("spread.lock", "空闲工作目录同步主干（spread）"),
    ("event.lock", "事件投递程序（aigit plugin run）"),
    ("branch.lock", "main 分支对齐或主检出钩子"),
    ("refresh.lock", "冲突重算"),
];

/// Retired format-1 local config keys removed in format 2, listed in one table
/// as `(section, key, reason)` so they are not misread as active `aigit.*` keys.
const RETIRED_CONFIGS: &[(&str, &str, &str)] = &[
    (
        "aigit",
        "landHere",
        "多机同步已移出内核，本机中心始终在本机落地",
    ),
    (
        "aigit",
        "landingsFrom",
        "多机同步已移出内核，不再从远端引用认领落地",
    ),
];

const ROLLBACK_TEXT: &str = "只在升级后还没有新的落地时才能退回。先停掉所有 aigit 相关程序，删掉数据目录下的 state.db-wal 和 state.db-shm，把 state.db.format1 拷回 state.db，再换回旧版程序。";

const OLD_MOVED_HOOK: &str = "reference-transaction";
const OLD_MOVED_MARKER: &str = "# aigit-moved-hook";
const OLD_MOVED_CMD: &str = "main-hook --moved";
const OLD_MOVED_ORIG_PREFIX: &str = "reference-transaction.aigit-orig";

fn is_cli_meta_key(key: &str) -> bool {
    matches!(key, "branch_note" | "spread_seen")
        || key.starts_with("branch_seen:")
        || key.starts_with("event_seen:")
        || key.starts_with("event_failed:")
        || key.starts_with("hook_health:")
}

fn db_err(e: rusqlite::Error) -> Error {
    Error::new("db", format!("读取中心数据库出错：{e}"))
}

fn sqlite_uri(path: &Path, query: &str) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut out = String::with_capacity(raw.len() + query.len() + 8);
    out.push_str("file:");
    if !raw.starts_with('/') {
        out.push('/');
    }
    for ch in raw.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3f"),
            '#' => out.push_str("%23"),
            c => out.push(c),
        }
    }
    out.push('?');
    out.push_str(query);
    out
}

fn open_readonly(data_dir: &Path) -> Result<Connection> {
    let path = data_dir.join("state.db");
    let wal_nonempty = fs::metadata(data_dir.join("state.db-wal")).is_ok_and(|m| m.len() > 0);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if !wal_nonempty {
        let db =
            Connection::open_with_flags(sqlite_uri(&path, "immutable=1"), flags).map_err(db_err)?;
        db.busy_timeout(Duration::from_secs(60)).map_err(db_err)?;
        return Ok(db);
    }
    if let Ok(db) = Connection::open_with_flags(sqlite_uri(&path, "mode=ro"), flags) {
        db.busy_timeout(Duration::from_secs(60)).map_err(db_err)?;
        return Ok(db);
    }
    let db = Connection::open(&path).map_err(db_err)?;
    db.busy_timeout(Duration::from_secs(60)).map_err(db_err)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .map_err(db_err)?;
    db.execute_batch("PRAGMA query_only=ON;").map_err(db_err)?;
    Ok(db)
}

fn read_format(db: &Connection) -> Result<Option<String>> {
    let has_meta: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
            [],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if !has_meta {
        return Ok(None);
    }
    db.query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
        r.get(0)
    })
    .optional()
    .map_err(db_err)
}

fn locked_error(name: &str, holder: &str, path: &Path) -> Error {
    let msg = format!("中心锁 {name} 正被占用（{holder}），请先停掉正在运行的 aigit 程序再重试");
    Error::new("locked", msg).with(json!({
        "lock": name,
        "holder": holder,
        "path": path.to_string_lossy(),
    }))
}

fn acquire_center_locks(data_dir: &Path, dry_run: bool) -> Result<Vec<LockGuard>> {
    let mut held = Vec::new();
    for &(name, holder) in CENTER_LOCKS {
        let path = data_dir.join(name);
        platform::check_not_held(&path)?;
        if dry_run {
            if path.is_file() {
                let file = File::options().read(true).write(true).open(&path)?;
                if !platform::try_take(&file)? {
                    return Err(locked_error(name, holder, &path));
                }
            }
            continue;
        }
        let Some(guard) = LockGuard::try_take(&path)? else {
            return Err(locked_error(name, holder, &path));
        };
        held.push(guard);
    }
    Ok(held)
}

fn check_no_active_queue(db: &Connection) -> Result<()> {
    let has_queue: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='queue')",
            [],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if !has_queue {
        return Ok(());
    }
    let mut stmt = db
        .prepare("SELECT id, state FROM queue WHERE state NOT IN ('landed','rejected','canceled','noop') ORDER BY id")
        .map_err(db_err)?;
    let rows: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    if rows.is_empty() {
        return Ok(());
    }
    if rows
        .iter()
        .all(|(_, s)| matches!(s.as_str(), "queued" | "asking" | "landing" | "waiting"))
    {
        let ids: Vec<i64> = rows.iter().map(|(id, _)| *id).collect();
        let msg = format!(
            "队列里还有 {} 条未结束的条目，先用旧版程序把队列排空或取消（aigit queue ls）",
            rows.len()
        );
        return Err(Error::new("active_queue", msg)
            .with(json!({"active_count": rows.len(), "entries": ids})));
    }
    let bad: Vec<String> = rows
        .iter()
        .filter(|(_, s)| !matches!(s.as_str(), "queued" | "asking" | "landing" | "waiting"))
        .map(|(id, s)| format!("#{id}({s})"))
        .collect();
    err(
        "upgrade",
        format!(
            "队列记录里存在不认识的状态，拒绝静默丢弃：{}",
            bad.join("、")
        ),
    )
}

fn check_main_flag(git: &Git, main: Option<&str>) -> Result<()> {
    if git.ref_commit(MAIN)?.is_some() {
        let branch = git.config("aigit.main")?.unwrap_or_else(|| "main".into());
        if main.is_some_and(|asked| asked != branch) {
            return err(
                "exists",
                format!(
                    "这个仓库的中心已经建好，主干是从分支 {branch} 开始的；--main 只在建中心时用"
                ),
            );
        }
    }
    Ok(())
}

fn replace_file(tmp: &Path, dst: &Path) -> Result<()> {
    if let Err(e) = fs::rename(tmp, dst) {
        if dst.exists() {
            fs::remove_file(dst)?;
            fs::rename(tmp, dst)?;
        } else {
            return Err(e.into());
        }
    }
    Ok(())
}

fn backup_db(db: &Connection, data_dir: &Path) -> Result<PathBuf> {
    let dst = data_dir.join("state.db.format1");
    let tmp = data_dir.join("state.db.format1.tmp");
    let _ = fs::remove_file(&tmp);
    db.execute("VACUUM INTO ?1", [&tmp.to_string_lossy().as_ref()])
        .map_err(db_err)?;
    File::open(&tmp)?.sync_all()?;
    replace_file(&tmp, &dst)?;
    Ok(dst)
}

fn read_cli_meta(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = db
        .prepare("SELECT key, value FROM meta ORDER BY key")
        .map_err(db_err)?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    Ok(rows
        .into_iter()
        .filter(|(k, _)| is_cli_meta_key(k))
        .collect())
}

enum MovedHook {
    Absent,
    Remove,
    RestoreOrig(String),
    Keep(String),
}

fn parse_chained_orig(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("orig=\"$hook_dir/\"") else {
            continue;
        };
        let name = rest.strip_prefix('\'').and_then(|s| s.strip_suffix('\''))?;
        let ok = !name.is_empty()
            && !name.contains(['/', '\\', '\0'])
            && !matches!(name, "." | "..")
            && name.starts_with(OLD_MOVED_ORIG_PREFIX);
        return ok.then(|| name.to_string());
    }
    None
}

fn inspect_moved_hook(common: &Path, git: &Git) -> Result<MovedHook> {
    let hooks_dir = common.join("hooks");
    let hook_path = hooks_dir.join(OLD_MOVED_HOOK);
    let meta = match fs::symlink_metadata(&hook_path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(MovedHook::Absent),
        Err(e) => return Err(e.into()),
    };
    if meta.is_dir() {
        return Ok(MovedHook::Keep(format!(
            "{} 是目录，认不出是旧版 aigit 装的钩子，保留不动",
            hook_path.display()
        )));
    }
    let bytes = fs::read(&hook_path)?;
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(MovedHook::Keep(
            "hooks/reference-transaction 不是旧版 aigit 装的钩子，保留不动".into(),
        ));
    };
    if !(text.contains(OLD_MOVED_MARKER) && text.contains(OLD_MOVED_CMD)) {
        return Ok(MovedHook::Keep(
            "hooks/reference-transaction 不是旧版 aigit 装的钩子，保留不动".into(),
        ));
    }
    let chained = text.contains("orig=\"$hook_dir/\"")
        || git
            .config(aigit_core::git::MAIN_HOOK_CHAINED)?
            .is_some_and(|v| aigit_core::git::hook_is_chained(&v, OLD_MOVED_HOOK));
    if chained {
        if let Some(orig) = parse_chained_orig(text)
            && hooks_dir.join(&orig).is_file()
        {
            return Ok(MovedHook::RestoreOrig(orig));
        }
        return Ok(MovedHook::Keep(
            "hooks/reference-transaction 串联了原钩子但找不到备份文件，保留不动".into(),
        ));
    }
    Ok(MovedHook::Remove)
}

fn apply_moved_hook(common: &Path, action: &MovedHook, dry_run: bool) -> Result<String> {
    let hooks_dir = common.join("hooks");
    let hook_path = hooks_dir.join(OLD_MOVED_HOOK);
    let verb = if dry_run { "将" } else { "已" };
    match action {
        MovedHook::Absent => Ok("没有旧的 reference-transaction 钩子".into()),
        MovedHook::Remove => {
            if !dry_run {
                fs::remove_file(&hook_path)?;
            }
            Ok(format!(
                "{verb}撤掉旧版 aigit 装的 hooks/reference-transaction 钩子"
            ))
        }
        MovedHook::RestoreOrig(orig) => {
            if !dry_run {
                replace_file(&hooks_dir.join(orig), &hook_path)?;
            }
            Ok(format!(
                "{verb}撤掉旧版 aigit 的 hooks/reference-transaction 并恢复原钩子 {orig}"
            ))
        }
        MovedHook::Keep(why) => Ok(why.clone()),
    }
}

fn local_config_is_set(git: &Git, key: &str) -> Result<bool> {
    let out = git.exec(&["config", "--local", "--get-all", "-z", key], &[], None)?;
    match out.code {
        0 => Ok(true),
        1 => Ok(false),
        _ => err(
            "git",
            format!("读取本地配置 {key} 失败：{}", out.stderr.trim()),
        ),
    }
}

fn handle_retired_configs(git: &Git, dry_run: bool) -> Result<(Vec<String>, Vec<String>, String)> {
    let (mut removed, mut external, mut desc) = (Vec::new(), Vec::new(), Vec::new());
    for &(section, name, reason) in RETIRED_CONFIGS {
        let key = format!("{section}.{name}");
        let was_local = local_config_is_set(git, &key)?;
        if was_local {
            if !dry_run {
                git.config_local_unset_all(&key, None)?;
            }
            removed.push(key.clone());
            desc.push(format!("{key}（{reason}）"));
        }
        let still_external = if dry_run {
            !was_local && git.config_is_set(&key)?
        } else {
            git.config_is_set(&key)?
        };
        if still_external {
            external.push(key);
        }
    }
    let detail = if desc.is_empty() {
        "没有需要清理的旧版废弃配置项".to_string()
    } else {
        format!(
            "{}从仓库配置删掉废弃项：{}",
            if dry_run { "将" } else { "已" },
            desc.join("、")
        )
    };
    Ok((removed, external, detail))
}

fn step_json(name: &str, done: bool, detail: impl Into<String>) -> Value {
    json!({"name": name, "done": done, "detail": detail.into()})
}

fn format_text(
    from: u64,
    dry_run: bool,
    steps: &[Value],
    backup: Option<&str>,
    unmapped: &[Value],
    external_configs: &[String],
    init_text: Option<&str>,
) -> String {
    let mut lines = vec![match (from, dry_run) {
        (2, true) => "已经是格式 2，无需升级（--dry-run，未修改任何文件）。".into(),
        (2, false) => "已经是格式 2，按普通 aigit init 补齐检查。".into(),
        (_, true) => "预演（--dry-run，未修改任何文件）：可将中心从格式 1 升级到格式 2：".into(),
        (_, false) => "已将中心从格式 1 升级到格式 2：".into(),
    }];
    for s in steps {
        let mark = if dry_run {
            "将执行"
        } else if s["done"] == true {
            "已完成"
        } else {
            "跳过"
        };
        lines.push(format!(
            "  - [{mark}] {}",
            s["detail"].as_str().unwrap_or("")
        ));
    }
    if !unmapped.is_empty() {
        lines.push(format!("以下 {} 条旧队列记录已原样保留：", unmapped.len()));
        for u in unmapped {
            lines.push(format!(
                "  - 第 {} 号（{}，state={}，reason={}）：{}",
                u["entry"],
                u["kind"].as_str().unwrap_or(""),
                u["state"].as_str().unwrap_or(""),
                u["reason"].as_str().unwrap_or(""),
                u["note"].as_str().unwrap_or(""),
            ));
        }
    }
    if !external_configs.is_empty() {
        lines.push(format!(
            "提示：以下废弃配置项设在仓库外（全局/系统配置），未自动改动：{}",
            external_configs.join("、")
        ));
    }
    if let Some(b) = backup {
        lines.push(format!("留底文件：{b}"));
    }
    if from == 1 {
        lines.push(format!("退回办法：{ROLLBACK_TEXT}"));
    }
    if let Some(t) = init_text.map(str::trim).filter(|t| !t.is_empty()) {
        lines.push(t.to_string());
    }
    lines.join("\n")
}

fn run_already_format_2(
    common: &Path,
    dir: &Path,
    main: Option<&str>,
    dry_run: bool,
    session: &mut CenterSession,
) -> Result<(Value, String)> {
    let git = Git::new(common);
    check_main_flag(&git, main)?;
    let data_dir = common.join("aigit");
    let backup_path = data_dir.join("state.db.format1");
    let backup = backup_path
        .is_file()
        .then(|| backup_path.to_string_lossy().into_owned());
    let moved_action = inspect_moved_hook(common, &git)?;
    let hook_detail =
        if !dry_run && matches!(moved_action, MovedHook::Remove | MovedHook::RestoreOrig(_)) {
            let _branch_lock = LockGuard::take(&data_dir.join("branch.lock"))?;
            apply_moved_hook(common, &moved_action, false)?
        } else {
            apply_moved_hook(common, &moved_action, dry_run)?
        };
    let (removed_configs, external_configs, cfg_detail) = handle_retired_configs(&git, dry_run)?;
    let (init_val, init_text, init_detail) = if dry_run {
        (
            Value::Null,
            None,
            format!("{hook_detail}；将照普通 aigit init 补齐检查"),
        )
    } else {
        let (v, t) = workdir::init_command(dir, main, session)?;
        (
            v,
            Some(t),
            format!("{hook_detail}；已照普通 aigit init 补齐检查"),
        )
    };
    let steps = vec![
        step_json("check", !dry_run, "已经是格式 2"),
        step_json("backup", false, "已经是格式 2，无需留底"),
        step_json("cli_meta", false, "已经是格式 2，无需搬迁命令行记号"),
        step_json("kernel_db", false, "已经是格式 2，无需升级内核库"),
        step_json("hooks_and_init", !dry_run, init_detail),
        step_json(
            "cleanup_config",
            !dry_run && !removed_configs.is_empty(),
            cfg_detail,
        ),
    ];
    let text = format_text(
        2,
        dry_run,
        &steps,
        backup.as_deref(),
        &[],
        &external_configs,
        init_text.as_deref(),
    );
    Ok((
        json!({
            "from": 2, "to": 2, "dry_run": dry_run, "already_current": true,
            "backup": backup, "steps": steps, "removed_configs": removed_configs,
            "unmapped": [], "rollback": ROLLBACK_TEXT, "init": init_val,
        }),
        text,
    ))
}

fn step_backup_and_cli_meta(
    ro: &Connection,
    data_dir: &Path,
    dry_run: bool,
    steps: &mut Vec<Value>,
) -> Result<String> {
    let backup_path = data_dir.join("state.db.format1");
    let existed = backup_path.is_file();
    let backup_str = backup_path.to_string_lossy().into_owned();
    let verb = if dry_run { "将" } else { "已" };
    if !dry_run {
        backup_db(ro, data_dir)?;
        platform::failpoint("upgrade_after_backup");
    }
    let re = if existed { "重新" } else { "" };
    steps.push(step_json(
        "backup",
        !dry_run,
        format!("{verb}{re}在线备份 state.db 到 {backup_str} 并落盘"),
    ));

    let cli_pairs = read_cli_meta(ro)?;
    let cli_db = CliDb::new(data_dir.join("cli").join("state.db"));
    if dry_run {
        let keys: Vec<&str> = cli_pairs.iter().map(|(k, _)| k.as_str()).collect();
        let existing = cli_db.get_many(&keys)?;
        steps.push(step_json(
            "cli_meta",
            false,
            format!(
                "将抄入 {} 个命令行记号到 cli/state.db（跳过 {} 个已有键）",
                cli_pairs.len().saturating_sub(existing.len()),
                existing.len()
            ),
        ));
    } else {
        cli_db.ensure_created()?;
        let pairs: Vec<(&str, &str)> = cli_pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        cli_db.set_new_many(&pairs)?;
        cli_db.reset();
        platform::failpoint("upgrade_after_cli_meta");
        steps.push(step_json(
            "cli_meta",
            true,
            format!(
                "已把 {} 个命令行记号抄入 cli/state.db（已有键不覆盖）",
                cli_pairs.len()
            ),
        ));
    }
    Ok(backup_str)
}

fn upgrade_from_1(
    common: &Path,
    dir: &Path,
    main: Option<&str>,
    dry_run: bool,
    session: &mut CenterSession,
) -> Result<(Value, String)> {
    let data_dir = common.join("aigit");
    let git = Git::new(common);
    check_main_flag(&git, main)?;
    let locks = acquire_center_locks(&data_dir, dry_run)?;
    let ro = open_readonly(&data_dir)?;
    if read_format(&ro)?.as_deref() == Some("2") {
        drop(ro);
        drop(locks);
        return run_already_format_2(common, dir, main, dry_run, session);
    }
    check_no_active_queue(&ro)?;
    let mut steps = vec![step_json(
        "check",
        !dry_run,
        if dry_run {
            "格式为 1，全部中心锁空闲，队列无未结束条目"
        } else {
            "格式为 1，已拿住全部 6 把中心锁，队列无未结束条目"
        },
    )];
    let backup_str = step_backup_and_cli_meta(&ro, &data_dir, dry_run, &mut steps)?;
    drop(ro);

    let kernel = aigit_core::upgrade::run(common, dry_run)?;
    if !dry_run {
        platform::failpoint("upgrade_after_db");
    }
    let unmapped = kernel["unmapped"].as_array().cloned().unwrap_or_default();
    let rec = &kernel["reconcile"];
    steps.push(step_json(
        "kernel_db",
        !dry_run,
        format!(
            "{}内核库（队列 {} 条，核对主干 {} 个落地、{} 个撤回通过，格式号{}）",
            if dry_run {
                "将单事务升级"
            } else {
                "已单事务升级"
            },
            kernel["queue_entries"].as_u64().unwrap_or(0),
            rec["landings"].as_u64().unwrap_or(0),
            rec["reverted"].as_u64().unwrap_or(0),
            if dry_run {
                "将改为 2"
            } else {
                "已改为 2"
            },
        ),
    ));
    let hook_note = apply_moved_hook(common, &inspect_moved_hook(common, &git)?, dry_run)?;
    let (removed_configs, external_configs, cfg_detail) = handle_retired_configs(&git, dry_run)?;
    drop(locks);

    let (init_val, init_text, init_detail) = if dry_run {
        (
            Value::Null,
            None,
            format!("{hook_note}；随后照普通 aigit init 补齐钩子和配置"),
        )
    } else {
        let (v, t) = workdir::init_command(dir, main, session)?;
        (v, Some(t), format!("{hook_note}；已照普通 aigit init 补齐"))
    };
    steps.push(step_json("hooks_and_init", !dry_run, init_detail));
    steps.push(step_json("cleanup_config", !dry_run, cfg_detail));
    let text = format_text(
        1,
        dry_run,
        &steps,
        Some(&backup_str),
        &unmapped,
        &external_configs,
        init_text.as_deref(),
    );
    Ok((
        json!({
            "from": 1, "to": 2, "dry_run": dry_run, "already_current": false,
            "backup": backup_str, "steps": steps, "removed_configs": removed_configs,
            "unmapped": unmapped, "rollback": ROLLBACK_TEXT, "kernel": kernel, "init": init_val,
        }),
        text,
    ))
}

/// `aigit init --upgrade [--dry-run] [--main <branch>]`.
pub(crate) fn run(
    dir: &Path,
    main: Option<&str>,
    dry_run: bool,
    session: &mut CenterSession,
) -> Result<(Value, String)> {
    let common = Center::common_dir(dir)?;
    let data_dir = common.join("aigit");
    if !data_dir.join("state.db").is_file() {
        return err(
            "not_initialized",
            "这个仓库还没有 aigit 中心，不需要升级；建新中心请运行 aigit init",
        );
    }
    let fmt = read_format(&open_readonly(&data_dir)?)?;
    match fmt.as_deref() {
        Some("2") => run_already_format_2(&common, dir, main, dry_run, session),
        Some("1") => upgrade_from_1(&common, dir, main, dry_run, session),
        Some(v) if !v.is_empty() => err(
            "format",
            format!("数据目录的格式是 {v}，这个程序只认 2，无法升级。"),
        ),
        Some(_) => err("format", "数据目录的格式是 空，这个程序只认 2，无法升级。"),
        None => err("format", "数据目录的格式是 无，这个程序只认 2，无法升级。"),
    }
}
