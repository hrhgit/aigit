//! 过渡兼容：全插件所有兼容旧版本格式/协议/安装的分支集中在这里，每项注明删除条件。

mod requests;

pub(crate) use requests::{
    cancel_legacy_request_if_present, ensure_live_for_landed, read_machine_id_in_hook,
};
pub use requests::{legacy_request_id, parse_legacy_cancel_late_alarm, parse_legacy_request_id};

use crate::Result;
use crate::config::Config;
use crate::db::{has_column, has_table, write_tx};
use crate::link::{Link, LinkResult};
use crate::machine::Machine;
use crate::role::Role;
use aigit_plugin_kit::git::{Git, MAIN_REF};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::path::Path;

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容不认识 `op: "info"` 的旧服务器时删除）。
/// `install` 探针发 `op: "info"` 收到 `usage` 时，退回旧版空机器 `hello`。
pub fn probe_server_legacy_hello(link: &mut dyn Link) -> LinkResult<Value> {
    link.call(json!({
        "op": "hello",
        "machine": "",
        "since": Value::Null,
        "site": "",
        "daemon": false,
    }))
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有发空 `machine` `hello` 探针的旧客户端时删除）。
/// 服务器收到 `machine == ""` 的 `hello` 时不建会话、不登记，直接当只读 `info` 回答。
pub fn is_legacy_empty_machine_hello(req: &Value) -> bool {
    req.get("machine").and_then(Value::as_str) == Some("")
}

/// 过渡兼容（删除条件：2027-03-01 之后确认所有 `PROTOCOL = 1` 服务器均已升级到不再在
/// `sync_client_apart_alarm` 里读 `local_main` 的版本时删除；`74c77e9d7` 之前的 `PROTOCOL = 1`
/// 服务器仍在清空 `apart:<machine>` 时拿 `local_main` 判祖先）。
/// 尚未确认服务器支持 `info`（或已知不支持）时，复用已读到的 `local_main` 随 `hello` 附带。
pub fn attach_legacy_local_main_on_hello(
    req: &mut Value,
    local_main: Option<&Value>,
    server_supports_info: Option<bool>,
) {
    if server_supports_info == Some(true) {
        return;
    }
    if let Some(lm) = local_main
        && !lm.is_null()
        && let Some(obj) = req.as_object_mut()
    {
        obj.insert("local_main".into(), lm.clone());
    }
}

/// 同 [`attach_legacy_local_main_on_hello`]（删除条件同上）：仅在旧服务器（`hello.ops`
/// 不含 `info`）上发 `client_alarms` 时补读并附带 `local_main`；新服务器零 `git rev-parse`。
pub fn attach_legacy_local_main_on_client_alarms(
    req: &mut Value,
    run: &crate::run::Runner,
    server_supports_info: bool,
) -> Result<()> {
    if server_supports_info {
        return Ok(());
    }
    let local_main = run.rev(MAIN_REF)?;
    if let Some(obj) = req.as_object_mut() {
        obj.insert("local_main".into(), json!(local_main));
    }
    Ok(())
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有未设 `aigit.landHere false` 或未设
/// `aigit.landingsFrom` 的旧客户端机器在跑时删除）。
///
/// 仅对已配 `remote` 且登记了 `aigit.preLand` 的客户端生效：
/// - 未在任何配置层显式设置 `aigit.landHere` 时，同时写 `aigit.landHere = false`
///   与 `aigit.landingsFrom = refs/aigit/upstream/main`（绝不静默覆盖用户显式设的 `true`）；
/// - 已生效 `aigit.landHere = false` 但未在任何配置层设置 `aigit.landingsFrom` 时，
///   补写 `aigit.landingsFrom = refs/aigit/upstream/main`。
pub fn ensure_land_here_compat(git: &Git, cfg: &Config) -> Result<bool> {
    if cfg.role.role != Role::Client || cfg.remote.is_none() || !cfg.has_pre_land {
        return Ok(false);
    }
    if !cfg.land_here_set {
        return crate::install::set_land_here_false(git);
    }
    if !cfg.lands_here && !cfg.landings_from_set {
        return crate::install::set_landings_from_upstream(git);
    }
    Ok(false)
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

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有缺少 `machines.has_daemon` 或 `sessions.instance_id`
/// 列的旧 `server.db` 时删除）。
pub fn migrate_server_db(db: &Connection) -> Result<()> {
    let need_daemon = !has_column(db, "machines", "has_daemon")?;
    let need_inst = !has_column(db, "sessions", "instance_id")?;
    if !need_daemon && !need_inst {
        return Ok(());
    }
    let tx = write_tx(db)?;
    if need_daemon && !has_column(&tx, "machines", "has_daemon")? {
        tx.execute(
            "ALTER TABLE machines ADD COLUMN has_daemon INTEGER NOT NULL DEFAULT 1",
            [],
        )?;
    }
    if need_inst && !has_column(&tx, "sessions", "instance_id")? {
        tx.execute(
            "ALTER TABLE sessions ADD COLUMN instance_id TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有缺少 `denials.kind` 列的旧 `state.db` 时删除）。
pub fn migrate_state_denials_table(db: &Connection) -> Result<()> {
    if !has_table(db, "denials")? || has_column(db, "denials", "kind")? {
        return Ok(());
    }
    let tx = write_tx(db)?;
    if !has_column(&tx, "denials", "kind")? {
        tx.execute(
            "ALTER TABLE denials ADD COLUMN kind TEXT NOT NULL DEFAULT 'rejected'",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// 过渡兼容（删除条件同 [`migrate_state_denials_table`]）：只读打开未迁移 `state.db` 时探测 `denials.kind`。
pub fn denials_has_kind(db: &Connection) -> bool {
    has_column(db, "denials", "kind").unwrap_or(false)
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容不返回 `hello.ops` 的旧服务器时删除）。
/// 根据 `hello` 返回的 `ops` 清单判断服务器是否支持 `mail_take`。
pub fn server_supports_mail_take(m: &Machine) -> bool {
    m.supports_op("mail_take")
}

/// 过渡兼容（删除条件：2027-03-01 之后确认所有调用方均改为读 `id` 而不再读旧字段 `mail` 时删除）。
/// 为 `at` 放信回答、`mail_take`/`mail_done` 请求与 `status.alarms[]` 保留同值的旧字段 `"mail"`。
pub fn add_legacy_mail_id_field(out: &mut Value, id: i64) {
    if let Some(obj) = out.as_object_mut() {
        obj.insert("mail".into(), json!(id));
    }
}

/// 过渡兼容（删除条件：2027-03-01 之后确认所有客户端均发送 `"id"` 而不再只发旧字段 `"mail"` 时删除）。
/// 服务器 `mail_take`/`mail_done` 同时接受新字段 `"id"` 与旧字段 `"mail"`；两者同时存在但值不同时拒绝。
pub fn mail_id_from_req(req: &Value) -> std::result::Result<Option<i64>, &'static str> {
    match (req["id"].as_i64(), req["mail"].as_i64()) {
        (Some(a), Some(b)) if a != b => Err("请求里的 id 与旧字段 mail 不一致"),
        (Some(a), _) | (_, Some(a)) => Ok(Some(a)),
        (None, None) => Ok(None),
    }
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

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有含旧影子表
/// `sent`/`imported`/`up_dirty`/`down_dirty`/`requests`/`superseded` 的 `state.db` 时删除）。
/// 打开旧库时一次清理这六张已废弃的影子状态表。
pub fn drop_legacy_state_tables(db: &Connection) -> Result<()> {
    const DROPPED: [&str; 6] = [
        "sent",
        "imported",
        "up_dirty",
        "down_dirty",
        "requests",
        "superseded",
    ];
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
/// 只读打开未迁移 `state.db` 时探测 `reported` 列。
#[derive(Debug, Clone, Copy)]
pub struct LocalMailReadCompat {
    pub has_reported: bool,
}

impl LocalMailReadCompat {
    pub const CURRENT: Self = Self {
        has_reported: false,
    };

    pub fn probe(db: &Connection) -> Self {
        Self {
            has_reported: has_column(db, "mail", "reported").unwrap_or(false),
        }
    }

    pub const fn reported_and_clause(self) -> &'static str {
        if self.has_reported {
            " AND reported = 0"
        } else {
            ""
        }
    }

    pub const fn reported_where_prefix(self) -> &'static str {
        if self.has_reported {
            "reported = 0 AND "
        } else {
            ""
        }
    }
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有含 `running` 旧状态行的 `state.db:mail` 时删除）。
pub const LEGACY_LOCAL_MAIL_RUNNING: &str = "running";

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有含 `claiming`/`running` 旧状态行的 `state.db:mail` 时删除）。
/// 只读打开未迁移 `state.db` 时把旧状态名归一化到现行 `MailState`。
pub fn normalize_legacy_local_mail_state(state: String) -> String {
    match state.as_str() {
        "claiming" => crate::mail::MailState::New.as_str().to_string(),
        LEGACY_LOCAL_MAIL_RUNNING => crate::mail::MailState::Taken.as_str().to_string(),
        _ => state,
    }
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有含 `reported`/`claiming`/`running` 旧格式 `mail` 表的
/// `state.db` 时删除；2026-12-08 之前的旧列迁移已过期删除）。
pub fn migrate_state_mail_table(db: &Connection) -> Result<()> {
    if !has_column(db, "mail", "reported")? {
        return Ok(());
    }
    let tx = write_tx(db)?;
    if has_column(&tx, "mail", "reported")? {
        let sql = format!(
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
                     CASE state WHEN 'claiming' THEN '{}' WHEN '{}' THEN '{}' ELSE state END,
                     claim, result, updated
                 FROM mail WHERE reported = 0;
             DROP TABLE mail;
             ALTER TABLE mail_new RENAME TO mail;",
            crate::mail::MailState::New.as_str(),
            LEGACY_LOCAL_MAIL_RUNNING,
            crate::mail::MailState::Taken.as_str(),
        );
        tx.execute_batch(&sql)?;
    }
    tx.commit()?;
    Ok(())
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有旧版客户端 `state.db:alarms` 留着
/// `lands_here_disabled`、`role_conflict` 或 `apart` 行时删除）。
///
/// - 删除服务器拒收留下的 `lands_here_disabled`、`role_conflict`（现行已改记 `sync`，本机冲突只由 `status` 现算）；
/// - 把旧版客户端的 `apart` 改名为 `main_conflict`；若库里已有分叉警报（`main_conflict` 或 `rewound`）则直接删掉 `apart`。
pub fn migrate_state_alarms(db: &Connection) -> Result<()> {
    let has_legacy: bool = db
        .query_row(
            "SELECT 1 FROM alarms WHERE kind IN ('lands_here_disabled', 'role_conflict', 'apart') LIMIT 1",
            [],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    if !has_legacy {
        return Ok(());
    }
    let tx = write_tx(db)?;
    tx.execute(
        "DELETE FROM alarms WHERE kind IN ('lands_here_disabled', 'role_conflict')",
        [],
    )?;
    let has_apart: bool = tx
        .query_row(
            "SELECT 1 FROM alarms WHERE kind = 'apart' LIMIT 1",
            [],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    if has_apart {
        let main_conflict = crate::local::DivergenceKind::MainConflict.as_str();
        let rewound = crate::local::DivergenceKind::Rewound.as_str();
        let has_existing: bool = tx
            .query_row(
                "SELECT 1 FROM alarms WHERE kind IN (?1, ?2) LIMIT 1",
                [main_conflict, rewound],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if has_existing {
            tx.execute("DELETE FROM alarms WHERE kind = 'apart'", [])?;
        } else {
            tx.execute(
                "UPDATE alarms SET kind = ?1 WHERE kind = 'apart'",
                [main_conflict],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有缺少 `mail.meta` 列或 `meta` 表的 `mail.db` 时删除；
/// 2026-12-09 之前的 `dismissed`/`claim`/`stdin` 旧列迁移已过期，读路径不再嗅探）。
#[derive(Debug, Clone, Copy)]
pub struct MailReadCompat {
    pub has_meta: bool,
    pub has_meta_table: bool,
}

impl MailReadCompat {
    pub const CURRENT: Self = Self {
        has_meta: true,
        has_meta_table: true,
    };

    pub fn probe(db: &Connection) -> Self {
        Self {
            has_meta: has_column(db, "mail", "meta").unwrap_or(false),
            has_meta_table: has_table(db, "meta").unwrap_or(false),
        }
    }

    pub const fn meta_col_expr(self) -> &'static str {
        if self.has_meta { "meta" } else { "NULL" }
    }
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
    let ended_sql = format!(
        "CREATE INDEX IF NOT EXISTS mail_ended_old ON mail(updated) WHERE state IN ({})",
        crate::mail::sql_in_states(&crate::mail::MailState::TERMINAL_NAMES)
    );
    tx.execute(&ended_sql, [])?;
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
        for dropped in [
            "sent",
            "imported",
            "up_dirty",
            "down_dirty",
            "requests",
            "superseded",
        ] {
            assert!(
                !crate::db::has_table(&st.db, dropped).unwrap(),
                "{dropped} should be dropped on open"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
