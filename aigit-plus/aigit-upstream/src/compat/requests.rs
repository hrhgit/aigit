//! 排队请求与 `pre-land` 相关的过渡兼容分支（均由 `crate::compat` 统一导出）。

use crate::Result;
use crate::db::{has_column, has_table, write_tx};
use crate::link::Link;
use aigit_plugin_kit::git::Git;
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde_json::{Value, json};

/// `state.db:meta` 标记键：已把旧版未先在服务器了结就写下的 `denials` 行清理/迁回 `want_cancel`。
pub const DENIALS_FENCED_META_KEY: &str = "denials_fenced";

/// 把尚未在目标服务器上了结的 `denials` 复原：
/// `canceled` 变回 `want_cancel`（用户要取消的意思不能丢），`rejected` 删掉（下轮重新判定并在服务器上撤回）。
/// 换服务器（`server_changed`）与旧版升级迁移共用这一个函数。
pub(crate) fn reset_denials_in_tx(tx: &Transaction<'_>) -> Result<()> {
    if has_table(tx, "denials")? {
        if has_column(tx, "denials", "kind")? {
            tx.execute(
                "INSERT OR IGNORE INTO want_cancel(request_id)
                 SELECT request_id FROM denials WHERE kind = 'canceled'",
                [],
            )?;
        }
        tx.execute("DELETE FROM denials", [])?;
    }
    Ok(())
}

/// 过渡兼容（删除条件：所有机器都升到这一版以后、确认不再有旧版本未先在服务器了结就写下的
/// `denials` 行时删除；2027-03-01 后可复核删除）。
///
/// 升级后首次打开旧 `state.db` 时按换服务器同一规则处理一次已有 `denials` 行，
/// 并在同一事务里写下 `meta[denials_fenced] = '1'`，之后不再重复清理。
pub fn migrate_unverified_denials(db: &Connection) -> Result<()> {
    let done = db
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [DENIALS_FENCED_META_KEY],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if done.as_deref() == Some("1") {
        return Ok(());
    }
    let tx = write_tx(db)?;
    let done = tx
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [DENIALS_FENCED_META_KEY],
            |r| r.get::<_, String>(0),
        )
        .optional()?;
    if done.as_deref() != Some("1") {
        reset_denials_in_tx(&tx)?;
        tx.execute(
            "INSERT INTO meta(key, value) VALUES(?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            [DENIALS_FENCED_META_KEY],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// 过渡兼容（删除条件同 [`migrate_unverified_denials`]）：只读打开未迁移 `state.db` 时探测是否已完成迁标。
pub fn denials_are_fenced(db: &Connection) -> bool {
    if !has_table(db, "meta").unwrap_or(false) {
        return false;
    }
    db.query_row(
        "SELECT value FROM meta WHERE key = ?1",
        [DENIALS_FENCED_META_KEY],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .as_deref()
        == Some("1")
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容不向 `pre-land` 标准输入传 `machine` 的旧内核时删除）。
/// 输入缺少 `machine` 时回退起一条只读 `aigit request {"op":"main"}` 读本机机器号。
pub(crate) fn read_machine_id_in_hook(git: &Git) -> std::result::Result<String, String> {
    let mut run = crate::run::Runner::new(&git.common_dir);
    run.envs.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    let local_main = run.request(&json!({"op": "main"}));
    match local_main["machine"].as_str().filter(|s| !s.is_empty()) {
        Some(mid) => Ok(mid.to_string()),
        None => Err(local_main["message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("拿不到本机机器号")
            .to_string()),
    }
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有旧格式排队请求号
/// `up/<机器>/<号>/<版本>`、`up/rev/<机器>/<号>/<落地>`、`up/rb/<机器>/<号>/<目标>`
/// 留在服务器队列里时删除）。
pub fn legacy_request_id(
    machine_id: &str,
    entry: i64,
    kind: crate::up::ReqKind,
    target: &str,
) -> String {
    match kind {
        crate::up::ReqKind::Land => format!("up/{machine_id}/{entry}/{target}"),
        crate::up::ReqKind::Revert => format!("up/rev/{machine_id}/{entry}/{target}"),
        crate::up::ReqKind::Rollback => format!("up/rb/{machine_id}/{entry}/{target}"),
    }
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有旧格式排队请求号
/// `up/<机器>/<号>/<版本>`、`up/rev/<机器>/<号>/<落地>`、`up/rb/<机器>/<号>/<目标>`
/// 留在服务器队列或 `cancel_late` 警报里时删除）。
pub fn parse_legacy_request_id(rid: &str) -> Option<crate::up::id::ParsedRequestId<'_>> {
    let rest = rid.strip_prefix("up/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    match parts.as_slice() {
        ["rev", machine, entry, target] if !machine.is_empty() && !target.is_empty() => {
            Some(crate::up::id::ParsedRequestId {
                machine,
                entry: entry.parse().ok()?,
                kind: crate::up::ReqKind::Revert,
                target,
            })
        }
        ["rb", machine, entry, target] if !machine.is_empty() && !target.is_empty() => {
            Some(crate::up::id::ParsedRequestId {
                machine,
                entry: entry.parse().ok()?,
                kind: crate::up::ReqKind::Rollback,
                target,
            })
        }
        [machine, entry, ver]
            if !machine.is_empty() && !ver.is_empty() && *machine != "rev" && *machine != "rb" =>
        {
            Some(crate::up::id::ParsedRequestId {
                machine,
                entry: entry.parse().ok()?,
                kind: crate::up::ReqKind::Land,
                target: ver,
            })
        }
        _ => None,
    }
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容 `enqueue`/`revert`/来不及 `cancel` 回答
/// 不带 `live` 字段的旧内核时删除）。
/// 条目已落地但回答缺少布尔 `live` 时，向服务器补查一次 `op:"entry"` 取全字段。
pub(crate) fn ensure_live_for_landed(
    link: &mut dyn Link,
    entry: &Value,
    rid: Option<&str>,
) -> Result<Value> {
    if entry["state"].as_str() != Some("landed") || entry["live"].is_boolean() {
        return Ok(entry.clone());
    }
    if let Some(rid) = rid
        && let Some(full) = crate::up::id::query_entry_by_rid(link, rid)?
    {
        return Ok(full);
    }
    if let Some(id) = entry["entry"].as_i64() {
        let said = link.call(json!({"op": "entry", "entry": id}))?;
        match crate::link::answer(&said) {
            Ok(_) => return Ok(said),
            Err((code, _)) if code == "not_found" => {}
            Err(_) => return crate::up::report_error(&said),
        }
    }
    Ok(entry.clone())
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再有旧格式排队请求号
/// `up/<机器>/<号>/<版本>`、`up/rev/<机器>/<号>/<落地>`、`up/rb/<机器>/<号>/<目标>`
/// 留在服务器队列里时删除）。
///
/// 按现行请求号发起 `cancel {if_request}` 发现从未排过队（`queued: false`）后，
/// 照同一规则直接按旧请求号发 `cancel {if_request: <旧请求号>}`，保证旧号同样被服务器记进 `withdrawn_requests`。
pub(crate) fn cancel_legacy_request(
    link: &mut dyn Link,
    machine_id: &str,
    ask: &crate::up::LocalAsk,
) -> Result<Option<crate::up::outcome::CancelResult>> {
    let old_rid = ask.legacy_request_id(machine_id);
    if old_rid == ask.request_id(machine_id) {
        return Ok(None);
    }
    let res = crate::up::outcome::cancel_rid_on_server(link, &old_rid)?;
    Ok(Some(res))
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容 `revert --to --upto` 仍回 `main_moved`
/// 的旧内核服务器时删除）。
///
/// 旧内核在 `rollback::prepare_enqueue` 发现主干已不是 `upto` 时返回 `error: "main_moved"`
/// 并附带 `data: {"upto": ..., "main": ...}`；现行内核已改回 `upto_stale`，`main_moved`
/// 只表示瞬时并发冲突（不带 `data.upto`）。仅在 `Rollback` 收到 `main_moved` 且带
/// `data.upto` 时归一化为 `upto_stale`。
pub(crate) fn normalize_legacy_rollback_upto_stale<'a>(
    kind: crate::up::ReqKind,
    code: &'a str,
    said: &Value,
) -> &'a str {
    if kind == crate::up::ReqKind::Rollback
        && code == "main_moved"
        && said["data"]["upto"].is_string()
    {
        "upto_stale"
    } else {
        code
    }
}

/// 过渡兼容（删除条件：2027-03-01 之后确认不再兼容 rollback 提交里不写 `Aigit-Rollback-Upto`
/// 的旧内核服务器时删除）。
///
/// 旧内核服务器落下的退回主干提交只有 `Aigit-Rollback: <目标>`、缺少 `Aigit-Rollback-Upto`，
/// 客户端跟上主干后无法按 `(target, upto)` 把本机条目记成 `landed`。若服务器条目已落地且
/// `live == true`、本机已追平主干，且该提交确实缺 `Aigit-Rollback-Upto`，则沿用旧兜底文案
/// 拒绝收尾本机条目，避免永久卡在 `waiting`。
pub(crate) const LEGACY_ROLLBACK_DONE_DENY: &str =
    "服务器已经完成了这次退回主干（主干随后又有新变化），本机不再重复退回";

pub(crate) fn settle_legacy_rollback_without_upto(
    run: &crate::run::Runner,
    kind: crate::up::ReqKind,
    srv_e: &Value,
    outcome: &crate::up::outcome::ServerEntryOutcome,
    caught_up: bool,
) -> Result<Option<String>> {
    if !caught_up
        || kind != crate::up::ReqKind::Rollback
        || !matches!(
            outcome,
            crate::up::outcome::ServerEntryOutcome::Landed {
                live: Some(true),
                ..
            }
        )
    {
        return Ok(None);
    }
    let Some(cand) = srv_e["candidate"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.starts_with('-') && !s.contains(['\n', '\r', '\0']))
    else {
        return Ok(None);
    };
    let Some(cand_sha) = run.rev(cand)? else {
        return Ok(None);
    };
    let body = run.git_ok(&["log", "-1", "--format=%B", &cand_sha])?;
    let has_rollback = !aigit_plugin_kit::git::trailers(&body, "Aigit-Rollback").is_empty();
    let has_upto = !aigit_plugin_kit::git::trailers(&body, "Aigit-Rollback-Upto").is_empty();
    Ok((has_rollback && !has_upto).then(|| LEGACY_ROLLBACK_DONE_DENY.to_string()))
}

/// 过渡兼容（删除条件：2027-03-01 之后确认旧 `state.db` 中不再留有旧格式
/// `cancel_late:<改动前8位>@<版本前8位>` 警报时删除）。
pub fn parse_legacy_cancel_late_alarm(rest: &str) -> Option<(&str, &str)> {
    let (c_short, v_short) = rest.split_once('@')?;
    if matches!(c_short, "revert" | "to") || c_short.is_empty() || v_short.is_empty() {
        return None;
    }
    Some((c_short, v_short))
}
