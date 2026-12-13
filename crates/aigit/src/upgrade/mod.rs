//! Transitional center upgrade from format 1 or 2 to the current format
//! (`aigit init --upgrade`).
//!
//! Deletion condition: delete this directory (together with
//! `crates/aigit-core/src/store/upgrade/`, `crates/aigit/tests/upgrade/`,
//! `crates/aigit/tests/fixtures/format1/`, and `aigit_core::upgrade`) once
//! `/srv/aigit` has switched to format 3 and one stable release has been cut
//! afterward.
mod cleanup;

use crate::center::{Center, CliDb};
use crate::session::CenterSession;
use crate::workdir;
use aigit_core::Git;
use aigit_core::error::{Error, Result, err};
use aigit_core::git::MAIN;
use aigit_core::platform::{self, LockGuard};
use cleanup::{
    CURRENT, MovedHook, UpgradeOutput, apply_moved_hook, build_output, handle_retired_configs,
    inspect_moved_hook, replace_file,
};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const CENTER_LOCKS: &[(&str, &str)] = &[
    ("queue.lock", "队列写入（落地、撤回、取消或写结论）"),
    ("runner.lock", "队列后台处理程序（aigit queue run）"),
    ("spread.lock", "空闲工作目录同步主干（spread）"),
    ("event.lock", "事件投递程序（aigit plugin run）"),
    ("branch.lock", "main 分支对齐或主检出钩子"),
    ("refresh.lock", "冲突重算"),
];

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
    let lead = if raw.starts_with('/') { "" } else { "/" };
    let enc = raw
        .replace('%', "%25")
        .replace('?', "%3f")
        .replace('#', "%23");
    format!("file:{lead}{enc}?{query}")
}

// Field order closes SQLite (including its shm mapping) before deleting the copy.
struct ReadOnlyDb {
    db: Connection,
    _copy: Option<WalCopy>,
}

struct WalCopy(PathBuf);

impl Drop for WalCopy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

static RO_SEQ: AtomicUsize = AtomicUsize::new(0);

fn open_readonly(data_dir: &Path) -> Result<ReadOnlyDb> {
    let (path, wal) = (data_dir.join("state.db"), data_dir.join("state.db-wal"));
    let wal_nonempty = fs::metadata(&wal).is_ok_and(|m| m.len() > 0);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let try_open = |query| -> rusqlite::Result<Connection> {
        let db = Connection::open_with_flags(sqlite_uri(&path, query), flags)?;
        db.busy_timeout(Duration::from_secs(60))?;
        Ok(db)
    };
    if !wal_nonempty {
        return Ok(ReadOnlyDb {
            db: try_open("immutable=1").map_err(db_err)?,
            _copy: None,
        });
    }
    if data_dir.join("state.db-shm").is_file()
        && let Ok(db) = try_open("mode=ro")
    {
        return Ok(ReadOnlyDb { db, _copy: None });
    }
    // Copy DB + WAL to a temp dir so SQLite builds `-shm` outside the repo (R-45).
    let seq = RO_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("aigit-ro-cli-{}-{seq}", std::process::id()));
    fs::create_dir_all(&tmp)?;
    let tmp = WalCopy(tmp);
    let copy_db = tmp.0.join("copy.db");
    fs::copy(&path, &copy_db)?;
    fs::copy(&wal, tmp.0.join("copy.db-wal"))?;
    // SQLite can reconstruct shm in the temporary directory. Read-only open
    // protects the source and still permits VACUUM INTO a separate backup.
    let db = Connection::open_with_flags(&copy_db, flags).map_err(db_err)?;
    db.busy_timeout(Duration::from_secs(60)).map_err(db_err)?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .map_err(db_err)?;
    Ok(ReadOnlyDb {
        db,
        _copy: Some(tmp),
    })
}

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
    .map_err(db_err)
}

fn read_format(db: &Connection) -> Result<Option<String>> {
    if !table_exists(db, "meta")? {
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
    Error::new("locked", msg)
        .with(json!({"lock": name, "holder": holder, "path": path.to_string_lossy()}))
}

const DYNAMIC_EVENT_LOCK_HOLDER: &str = "事件订阅者投递（aigit plugin run）";

fn list_dynamic_event_locks(data_dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let dir = data_dir.join("event-locks");
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.ends_with(".event.lock") {
            continue;
        }
        let path = entry.path();
        if path.is_file() {
            found.push((format!("event-locks/{name_str}"), path));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

fn check_or_take_lock(
    path: &Path,
    name: &str,
    holder: &str,
    dry_run: bool,
    held: &mut Vec<LockGuard>,
) -> Result<()> {
    platform::check_not_held(path)?;
    if dry_run {
        if path.is_file() {
            let f = File::options().read(true).write(true).open(path)?;
            if !platform::try_take(&f)? {
                return Err(locked_error(name, holder, path));
            }
        }
        return Ok(());
    }
    let Some(guard) = LockGuard::try_take(path)? else {
        return Err(locked_error(name, holder, path));
    };
    held.push(guard);
    Ok(())
}

fn acquire_center_locks(data_dir: &Path, dry_run: bool) -> Result<Vec<LockGuard>> {
    let mut held = Vec::new();
    for &(name, holder) in CENTER_LOCKS {
        check_or_take_lock(&data_dir.join(name), name, holder, dry_run, &mut held)?;
    }
    for (name, path) in list_dynamic_event_locks(data_dir)? {
        check_or_take_lock(&path, &name, DYNAMIC_EVENT_LOCK_HOLDER, dry_run, &mut held)?;
    }
    Ok(held)
}

fn check_no_active_queue(db: &Connection) -> Result<()> {
    if !table_exists(db, "queue")? {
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
    let is_active = |s: &str| matches!(s, "queued" | "asking" | "landing" | "waiting");
    if rows.iter().all(|(_, s)| is_active(s)) {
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
        .filter(|(_, s)| !is_active(s))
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

fn backup_path(data_dir: &Path, from: u64) -> PathBuf {
    data_dir.join(format!("state.db.format{from}"))
}

fn backup_db(db: &Connection, data_dir: &Path, from: u64) -> Result<PathBuf> {
    let dst = backup_path(data_dir, from);
    let tmp = data_dir.join(format!("state.db.format{from}.tmp"));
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

/// Synchronize format-1 CLI meta keys into `cli/state.db` atomically (R-20).
fn sync_cli_meta_db(data_dir: &Path, cli_pairs: &[(String, String)]) -> Result<()> {
    let cli_path = data_dir.join("cli").join("state.db");
    let cli_db = CliDb::new(cli_path.clone());
    cli_db.ensure_created()?;
    cli_db.reset();
    let conn = Connection::open(&cli_path).map_err(db_err)?;
    conn.busy_timeout(Duration::from_secs(60)).map_err(db_err)?;
    let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate).map_err(db_err)?;
    let existing: Vec<String> = {
        let mut s = tx.prepare("SELECT key FROM state").map_err(db_err)?;
        let iter = s.query_map([], |r| r.get(0)).map_err(db_err)?;
        iter.collect::<rusqlite::Result<_>>().map_err(db_err)?
    };
    for key in existing.into_iter().filter(|k| is_cli_meta_key(k)) {
        tx.execute("DELETE FROM state WHERE key=?1", [&key])
            .map_err(db_err)?;
    }
    for (k, v) in cli_pairs {
        tx.execute(
            "INSERT OR REPLACE INTO state(key, value) VALUES(?1, ?2)",
            [k.as_str(), v.as_str()],
        )
        .map_err(db_err)?;
    }
    tx.commit().map_err(db_err)?;
    Ok(())
}

fn step_json(name: &str, done: bool, detail: impl Into<String>) -> Value {
    json!({"name": name, "done": done, "detail": detail.into()})
}

/// Single direct call site for `aigit_core::upgrade::run` (`kernel-line.md`).
fn run_kernel_upgrade(common: &Path, dry_run: bool) -> Result<Value> {
    aigit_core::upgrade::run(common, dry_run)
}

fn finish_init_step(
    dir: &Path,
    main: Option<&str>,
    dry_run: bool,
    hook_detail: &str,
    suffixes: (&str, &str),
    session: &mut CenterSession,
) -> Result<(Value, Option<String>, String)> {
    if dry_run {
        return Ok((Value::Null, None, format!("{hook_detail}；{}", suffixes.0)));
    }
    let (v, t) = workdir::init_command(dir, main, session)?;
    Ok((v, Some(t), format!("{hook_detail}；{}", suffixes.1)))
}

fn run_already_current(
    common: &Path,
    dir: &Path,
    main: Option<&str>,
    dry_run: bool,
    session: &mut CenterSession,
) -> Result<(Value, String)> {
    let (git, data_dir) = (Git::new(common), common.join("aigit"));
    check_main_flag(&git, main)?;
    let backup = (1..CURRENT)
        .rev()
        .map(|f| backup_path(&data_dir, f))
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned());
    let moved_action = inspect_moved_hook(common, &git)?;
    let hook_detail =
        if !dry_run && matches!(moved_action, MovedHook::Remove | MovedHook::RestoreOrig(_)) {
            let _lock = LockGuard::take(&data_dir.join("branch.lock"))?;
            apply_moved_hook(common, &moved_action, false)?
        } else {
            apply_moved_hook(common, &moved_action, dry_run)?
        };
    let (removed, external, cfg_detail) = handle_retired_configs(&git, dry_run)?;
    let (init_val, init_text, init_detail) = finish_init_step(
        dir,
        main,
        dry_run,
        &hook_detail,
        (
            "将照普通 aigit init 补齐检查",
            "已照普通 aigit init 补齐检查",
        ),
        session,
    )?;
    let now = format!("已经是格式 {CURRENT}");
    let steps = vec![
        step_json("check", !dry_run, now.clone()),
        step_json("backup", false, format!("{now}，无需留底")),
        step_json("cli_meta", false, format!("{now}，无需搬迁命令行记号")),
        step_json("kernel_db", false, format!("{now}，无需升级内核库")),
        step_json("hooks_and_init", !dry_run, init_detail),
        step_json(
            "cleanup_config",
            !dry_run && !removed.is_empty(),
            cfg_detail,
        ),
    ];
    Ok(build_output(UpgradeOutput {
        from: CURRENT,
        dry_run,
        steps,
        backup,
        removed,
        unmapped: vec![],
        external: &external,
        kernel: None,
        init_val,
        init_text,
    }))
}

fn step_backup_and_cli_meta(
    ro: &Connection,
    data_dir: &Path,
    dry_run: bool,
    from: u64,
    steps: &mut Vec<Value>,
) -> Result<String> {
    let path = backup_path(data_dir, from);
    let existed = path.is_file();
    let backup_str = path.to_string_lossy().into_owned();
    let verb = if dry_run { "将" } else { "已" };
    if !dry_run {
        backup_db(ro, data_dir, from)?;
        platform::failpoint("upgrade_after_backup");
    }
    let re = if existed { "重新" } else { "" };
    steps.push(step_json(
        "backup",
        !dry_run,
        format!("{verb}{re}在线备份 state.db 到 {backup_str} 并落盘"),
    ));
    if from != 1 {
        let note = "命令行记号已在 cli/state.db，无需搬迁";
        steps.push(step_json("cli_meta", false, note));
        return Ok(backup_str);
    }
    let cli_pairs = read_cli_meta(ro)?;
    if !dry_run {
        sync_cli_meta_db(data_dir, &cli_pairs)?;
        platform::failpoint("upgrade_after_cli_meta");
    }
    let msg = if dry_run {
        format!(
            "将同步 {} 个命令行记号到 cli/state.db（覆盖旧值）",
            cli_pairs.len()
        )
    } else {
        format!(
            "已把 {} 个命令行记号同步到 cli/state.db（覆盖旧值）",
            cli_pairs.len()
        )
    };
    steps.push(step_json("cli_meta", !dry_run, msg));
    Ok(backup_str)
}

fn kernel_db_step(kernel: &Value, dry_run: bool, from: u64) -> Value {
    let rec = &kernel["reconcile"];
    let verb = if dry_run { "将" } else { "已" };
    let (landings, reverted) = (
        rec["landings"].as_u64().unwrap_or(0),
        rec["reverted"].as_u64().unwrap_or(0),
    );
    let facts = if from == 1 {
        format!("核对主干 {landings} 个落地、{reverted} 个撤回通过")
    } else {
        format!("按主干历史重算落地记录，旧表原有 {landings} 个落地、{reverted} 个撤回")
    };
    step_json(
        "kernel_db",
        !dry_run,
        format!(
            "{verb}单事务升级内核库（队列 {} 条，{facts}，格式号{verb}改为 {CURRENT}）",
            kernel["queue_entries"].as_u64().unwrap_or(0),
        ),
    )
}

fn upgrade_from(
    common: &Path,
    dir: &Path,
    main: Option<&str>,
    dry_run: bool,
    session: &mut CenterSession,
) -> Result<(Value, String)> {
    let (data_dir, git) = (common.join("aigit"), Git::new(common));
    check_main_flag(&git, main)?;
    let locks = acquire_center_locks(&data_dir, dry_run)?;
    let ro = open_readonly(&data_dir)?;
    let from = match read_format(&ro.db)?.as_deref() {
        Some("1") => 1,
        Some("2") => 2,
        _ => {
            drop((ro, locks));
            return run(dir, main, dry_run, session);
        }
    };
    // Format 1 queue rows change shape; format 2 rows carry over as they are.
    if from == 1 {
        check_no_active_queue(&ro.db)?;
    }
    // Validate kernel plan before writing backup or `cli/state.db` (R-20).
    let precheck = run_kernel_upgrade(common, true)?;
    let held = if dry_run {
        "全部中心锁空闲"
    } else {
        "已拿住全部 6 把中心锁"
    };
    let queue = if from == 1 {
        "，队列无未结束条目"
    } else {
        ""
    };
    let check_msg = format!("格式为 {from}，{held}{queue}");
    let mut steps = vec![step_json("check", !dry_run, check_msg)];
    let backup_str = step_backup_and_cli_meta(&ro.db, &data_dir, dry_run, from, &mut steps)?;
    drop(ro);

    // Clean obsolete hook & retired configs BEFORE committing the new format (R-25).
    let hook_note = apply_moved_hook(common, &inspect_moved_hook(common, &git)?, dry_run)?;
    let (removed, external, cfg_detail) = handle_retired_configs(&git, dry_run)?;
    let kernel = if dry_run {
        precheck
    } else {
        let k = run_kernel_upgrade(common, false)?;
        platform::failpoint("upgrade_after_db");
        k
    };
    let unmapped = kernel["unmapped"].as_array().cloned().unwrap_or_default();
    steps.push(kernel_db_step(&kernel, dry_run, from));
    drop(locks);

    let (init_val, init_text, init_detail) = finish_init_step(
        dir,
        main,
        dry_run,
        &hook_note,
        (
            "随后照普通 aigit init 补齐钩子和配置",
            "已照普通 aigit init 补齐",
        ),
        session,
    )?;
    steps.push(step_json("hooks_and_init", !dry_run, init_detail));
    steps.push(step_json("cleanup_config", !dry_run, cfg_detail));
    Ok(build_output(UpgradeOutput {
        from,
        dry_run,
        steps,
        backup: Some(backup_str),
        removed,
        unmapped,
        external: &external,
        kernel: Some(kernel),
        init_val,
        init_text,
    }))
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
    let ro = open_readonly(&data_dir)?;
    let fmt = read_format(&ro.db)?;
    drop(ro);
    match fmt.as_deref() {
        Some(v) if v == CURRENT.to_string() => {
            run_already_current(&common, dir, main, dry_run, session)
        }
        Some("1" | "2") => upgrade_from(&common, dir, main, dry_run, session),
        other => {
            let v = match other {
                Some("") => "空",
                Some(v) => v,
                None => "无",
            };
            err(
                "format",
                format!("数据目录的格式是 {v}，这个程序只认 1、2、{CURRENT}，无法升级。"),
            )
        }
    }
}
