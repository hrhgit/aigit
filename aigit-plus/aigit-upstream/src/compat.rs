//! 过渡兼容：全插件所有兼容旧版本格式/协议/安装的分支集中在这里，每项注明删除条件。

use crate::Result;
use crate::db::{has_column, has_table, write_tx};
use crate::link::Link;
use crate::machine::{MACHINE_KEY, Machine};
use crate::role::{self, Role};
use aigit_plugin_kit::git::Git;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::path::Path;

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有 2026-12-08 之前装过、只登记了
/// `aigit.preLand` 而未设 `aigit.landHere false` 的旧客户端机器在跑时删除）。
///
/// 仅对已配 `remote` 且当前未在任何配置层显式设置 `aigit.landHere` 的客户端生效；
/// 若用户显式设了 `aigit.landHere = true`，绝不静默覆盖。
pub fn ensure_land_here_compat(git: &Git) -> Result<bool> {
    let info = role::inspect(git)?;
    if info.role != Role::Client || info.remote.is_none() || !info.has_pre_land {
        return Ok(false);
    }
    if git.config(crate::install::LAND_HERE_KEY)?.is_some() {
        return Ok(false);
    }
    crate::install::set_land_here_false(git)
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容不认识 `op: "latest"` 或 `latest(open=true)` 的旧服务器时删除）。
/// 服务器对 `latest` 返回 `usage` 时，退回 `changes(all=false)` 加逐个 `show` 拼装成同样的数组结构。
pub fn batch_server_fallback_show(link: &mut dyn Link, changes: &[String]) -> Result<Vec<Value>> {
    let mut items = Vec::with_capacity(changes.len());
    for change in changes {
        let mut said = link.call(json!({"op": "show", "id": change}))?;
        said["id"] = json!(change);
        items.push(said);
    }
    Ok(items)
}

pub fn batch_server_open_fallback(link: &mut dyn Link) -> Result<Vec<Value>> {
    let got = crate::machine::checked(link.call(json!({"op": "changes", "all": false}))?)?;
    let ids: Vec<String> = got["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(String::from))
        .collect();
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(crate::batch::MAX) {
        for item in batch_server_fallback_show(link, chunk)? {
            if item["ok"] != true && item["error"] != "not_found" {
                crate::machine::checked(item)?;
            } else if item["ok"] == true {
                out.push(item);
            }
        }
    }
    Ok(out)
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容 `{"op":"main"}` 不返回 `machine` 的旧内核时删除）。
/// 旧内核 `main` 未返回 `machine` 时，从本机改动的 `dir.machine` 学并缓存。
pub fn learn_machine_id_from_dir(m: &Machine, dir: &Value) -> Result<()> {
    if let Some(id) = dir["machine"].as_str()
        && m.machine_id()?.as_deref() != Some(id)
    {
        m.state.set_meta(MACHINE_KEY, id)?;
    }
    Ok(())
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有旧库 `superseded` 缺 `local_entry` 的行时删除）。
/// 旧库 `superseded` 既无 `server_entry` 又无 `local_entry` 时，绝不盲猜误杀服务器队列。
pub fn superseded_missing_local_entry_ok() -> crate::up::CancelServerOutcome {
    crate::up::CancelServerOutcome::Canceled {
        server_entry: None,
        note_superseded: false,
    }
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容不返回 `hello.ops` 的旧服务器时删除）。
/// 根据 `hello` 返回的 `ops` 清单判断服务器是否支持 `mail_take`。
pub fn server_supports_mail_take(m: &Machine) -> bool {
    m.supports_op("mail_take")
}

/// 过渡兼容（删除条件：2027-03-01 之后确认所有调用方均改为读 `data.*` 而不再读顶层字段时删除）。
/// 为 `at` 本机执行失败的回答在顶层保留旧的 `ran`/`machine`/`dir`/`code`/`output` 5 个字段。
pub fn add_legacy_at_failure_fields(
    out: &mut Value,
    machine: &str,
    path: &str,
    code: i32,
    output: &str,
) {
    if let Some(obj) = out.as_object_mut() {
        obj.insert("ran".into(), json!(true));
        obj.insert("machine".into(), json!(machine));
        obj.insert("dir".into(), json!(path));
        obj.insert("code".into(), json!(code));
        obj.insert("output".into(), json!(output));
    }
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有旧版写过 `refs/aigit/upstream/seen` 引用的机器时删除）。
/// 现行版本只保留 `refs/aigit/upstream/main` 单引用：升级时若发现旧 `seen` 引用还指着被服务器
/// 退回且本机仍带着的提交，先落盘 `rewound` 警报，再删除旧引用。
pub const LEGACY_SEEN_MAIN: &str = "refs/aigit/upstream/seen";

pub fn cleanup_legacy_seen_ref(m: &Machine) -> Result<()> {
    let Some(seen) = m.run.rev(LEGACY_SEEN_MAIN)? else {
        return Ok(());
    };
    if let Some(up) = m.run.rev(crate::up::UPSTREAM_MAIN)?
        && seen != up
        && !m.run.is_ancestor(&seen, &up)?
        && let Some(local) = m.run.rev(aigit_plugin_kit::git::MAIN_REF)?
        && crate::mainline::carries_from(&m.run, &local, &seen, &up)?
    {
        crate::mainline::alarm_rewound(&m.state, &seen, &up, &local)?;
    }
    delete_legacy_seen_ref(&m.run);
    Ok(())
}

/// 删除升级遗留的 `refs/aigit/upstream/seen`（不要求存在）。
pub fn delete_legacy_seen_ref(run: &crate::run::Runner) {
    let _ = run.git(&["update-ref", "-d", LEGACY_SEEN_MAIN]);
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有旧版单独写 `upstream/daemon.pid` 文件的机器时删除）。
/// 现行版本已把 PID 写在 `daemon.lock`（及 `state.db` 只读回退）里，启动守护时顺手删掉历史残留文件。
pub fn cleanup_legacy_daemon_pid(upstream_dir: &Path) {
    let _ = std::fs::remove_file(upstream_dir.join("daemon.pid"));
}

/// 过渡兼容（删除条件：2027-03-01 之后确认所有服务器仓库都已显式写入 `aigit-upstream.role = server` 时删除）。
/// 仅在未配置 `aigit-upstream.role`、未配 `remote` 且未装客户端钩子，但磁盘已有 `server.db` 或 `mail.db` 时
/// 按文件推断为旧版服务器角色。
pub fn has_legacy_server_dbs(data_dir: &Path) -> bool {
    let dir = data_dir.join("upstream");
    dir.join("server.db").is_file() || dir.join("mail.db").is_file()
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有含旧影子表 `sent`/`imported`/`up_dirty`/`down_dirty` 的
/// `state.db` 时删除）。打开旧库时一次清理这四张已废弃的版本/关闭影子状态表。
pub fn drop_legacy_state_tables(db: &Connection) -> Result<()> {
    const DROPPED: [&str; 4] = ["sent", "imported", "up_dirty", "down_dirty"];
    let mut has_any = false;
    for table in DROPPED {
        if has_table(db, table)? {
            has_any = true;
            break;
        }
    }
    if !has_any {
        return Ok(());
    }
    let tx = write_tx(db)?;
    for table in DROPPED {
        tx.execute(&format!("DROP TABLE IF EXISTS {table}"), [])?;
    }
    tx.commit()?;
    Ok(())
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有含 `reported`/`claiming`/`running` 旧格式 `mail` 表的
/// `state.db` 时删除；2026-12-08 之前的旧列迁移已过期删除）。
pub fn migrate_state_mail_table(db: &Connection) -> Result<()> {
    if !has_column(db, "mail", "reported")? {
        return Ok(());
    }
    let tx = write_tx(db)?;
    if has_column(&tx, "mail", "reported")? {
        tx.execute_batch(
            "DROP INDEX IF EXISTS mail_reported_old;
             CREATE TABLE mail_new(
                 box_id TEXT NOT NULL DEFAULT '',
                 id INTEGER NOT NULL,
                 state TEXT NOT NULL,
                 claim TEXT NOT NULL DEFAULT '',
                 result TEXT NOT NULL DEFAULT '',
                 updated INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY(box_id, id)
             );
             INSERT INTO mail_new(box_id, id, state, claim, result, updated)
                 SELECT box_id, id,
                     CASE state WHEN 'claiming' THEN 'new' WHEN 'running' THEN 'taken' ELSE state END,
                     claim, result, updated
                 FROM mail WHERE reported = 0;
             DROP TABLE mail;
             ALTER TABLE mail_new RENAME TO mail;",
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn has_index(db: &Connection, name: &str) -> Result<bool> {
    let mut stmt =
        db.prepare("SELECT 1 FROM sqlite_master WHERE type='index' AND name=?1 LIMIT 1")?;
    let mut rows = stmt.query([name])?;
    Ok(rows.next()?.is_some())
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有缺少 `mail.meta` 列或留着旧 `mail_done_old` 索引的
/// `mail.db` 时删除；2026-12-09 之前的 `dismissed`/`claim`/`stdin` 旧列迁移已过期删除）。
/// 同时幂等初始化持久 `meta.box_id` 并补齐 `mail_ended_old` 索引。
pub fn migrate_mail_db(db: &Connection, box_id_key: &str) -> Result<()> {
    let need_meta = !has_column(db, "mail", "meta")?;
    let has_box: Option<String> = if has_table(db, "meta")? {
        db.query_row("SELECT value FROM meta WHERE key=?1", [box_id_key], |r| {
            r.get(0)
        })
        .optional()?
    } else {
        None
    };
    let need_indexes = has_index(db, "mail_done_old")? || !has_index(db, "mail_ended_old")?;
    if !need_meta && has_box.is_some() && !need_indexes {
        return Ok(());
    }
    let tx = write_tx(db)?;
    if need_meta && !has_column(&tx, "mail", "meta")? {
        tx.execute("ALTER TABLE mail ADD COLUMN meta TEXT", [])?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO meta(key, value) VALUES(?1, lower(hex(randomblob(16))))",
        [box_id_key],
    )?;
    tx.execute("DROP INDEX IF EXISTS mail_done_old", [])?;
    tx.execute(
        "CREATE INDEX IF NOT EXISTS mail_ended_old ON mail(updated) WHERE state IN ('done', 'failed', 'aborted', 'dir_gone')",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::local::State;
    use rusqlite::Connection;

    #[test]
    fn pre_upwire_state_mail_table_migrates_reported_and_legacy_states() {
        let root = std::env::temp_dir().join(format!(
            "aigit-up-mig-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let up = root.join("upstream");
        std::fs::create_dir_all(&up).unwrap();
        let db = Connection::open(up.join("state.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE up_dirty(change TEXT PRIMARY KEY);
             CREATE TABLE sent(change TEXT PRIMARY KEY, version TEXT NOT NULL, closed INTEGER NOT NULL DEFAULT 0, reopen_seq INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE requests(entry INTEGER PRIMARY KEY, change TEXT NOT NULL, version TEXT NOT NULL,
                 state TEXT NOT NULL, server_entry INTEGER, reason TEXT NOT NULL DEFAULT '', updated INTEGER NOT NULL,
                 reverts TEXT NOT NULL DEFAULT '', rollback_to TEXT NOT NULL DEFAULT '', who TEXT NOT NULL DEFAULT '');
             CREATE TABLE superseded(id INTEGER PRIMARY KEY AUTOINCREMENT, change TEXT NOT NULL,
                 version TEXT NOT NULL, server_entry INTEGER,
                 reverts TEXT NOT NULL DEFAULT '', rollback_to TEXT NOT NULL DEFAULT '',
                 local_entry INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE down_dirty(change TEXT PRIMARY KEY);
             CREATE TABLE imported(change TEXT PRIMARY KEY, version TEXT NOT NULL, seq INTEGER NOT NULL, closed INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE mail(box_id TEXT NOT NULL DEFAULT '', id INTEGER NOT NULL,
                 state TEXT NOT NULL, result TEXT NOT NULL DEFAULT '', reported INTEGER NOT NULL DEFAULT 0,
                 updated INTEGER NOT NULL DEFAULT 0, claim TEXT NOT NULL DEFAULT '',
                 PRIMARY KEY(box_id, id));
             CREATE TABLE alarms(kind TEXT PRIMARY KEY, text TEXT NOT NULL, since INTEGER NOT NULL);
             INSERT INTO mail(box_id, id, state, result, reported, updated, claim) VALUES('b1', 1, 'done', 'old-ok', 1, 10, '');
             INSERT INTO mail(box_id, id, state, result, reported, updated, claim) VALUES('b1', 2, 'running', '', 0, 11, 'c2');
             INSERT INTO mail(box_id, id, state, result, reported, updated, claim) VALUES('b1', 3, 'claiming', '', 0, 12, 'c3');",
        )
        .unwrap();
        drop(db);

        let st = State::open(&root).unwrap();
        assert!(st.mail_entry("b1", 1).unwrap().is_none());
        assert_eq!(st.mail_entry("b1", 2).unwrap().unwrap().state, "taken");
        assert_eq!(st.mail_entry("b1", 3).unwrap().unwrap().state, "new");
        for dropped in ["sent", "imported", "up_dirty", "down_dirty"] {
            assert!(
                !crate::db::has_table(&st.db, dropped).unwrap(),
                "{dropped} should be dropped on open"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
