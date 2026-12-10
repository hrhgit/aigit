//! 服务器侧信箱请求处理（`mail`、`mail_take`、`mail_done`）。
//!
//! - 三项均在 [`super::OPS`] 标为 `OpSession::Required`，由入口 [`Server::handle_in_session`]
//!   统一持每机写锁核对会话与 `machine` 一致性；这里直接按 `conn.machine` 查改并由
//!   `MailBox::take_for`/`done_for` 校验归属（动别机信件按 `not_found` 回）；
//! - 三项共用 [`check_mail_box`] 校验 `mail_box`（含 `null` 或空串遇已有信箱一律回
//!   `stale_mailbox`）；读路径（`mail`）严格只读不建库，写路径（`mail_take`/`mail_done`）
//!   经 `open_mailbox_for_write` 打开已有信箱，缺库绝不建库。

use super::{ConnSession, Server, fail};
use crate::Result;
use crate::mail::MailBox;
use serde_json::{Value, json};

/// 核对请求里的 `mail_box` 与服务器当前信箱标识是否一致：
/// - 省略 `mail_box` 字段（旧客户端）：放行；
/// - 带 `mail_box: null` 或空串：仅当服务器尚无信箱（`cur_box` 为空）时放行，
///   服务器已有信箱时一律回 `stale_mailbox`；
/// - 带非空字符串：必须与 `cur_box` 完全一致，否则一律回 `stale_mailbox`。
fn check_mail_box(
    req: &Value,
    cur_box: Option<&str>,
    action: &str,
) -> std::result::Result<(), Value> {
    let Some(raw) = req.get("mail_box") else {
        return Ok(());
    };
    let cur = cur_box.filter(|s| !s.is_empty());
    let matched = match raw {
        Value::Null => cur.is_none(),
        Value::String(s) if s.is_empty() => cur.is_none(),
        Value::String(s) => cur == Some(s.as_str()),
        _ => false,
    };
    if matched {
        Ok(())
    } else {
        Err(fail(
            "stale_mailbox",
            format!("服务器信箱标识已变，本次{action}作废"),
        ))
    }
}

impl Server {
    /// 打开已有信箱并经 [`check_mail_box`] 校验 `mail_box`：信箱不存在或标识不符一律回 `stale_mailbox`（绝不建库）。
    fn open_mailbox_for_write(
        &self,
        req: &Value,
        action: &str,
    ) -> Result<std::result::Result<(MailBox, String), Value>> {
        let Some(mb) = MailBox::open_existing(&self.git.data_dir)? else {
            return Ok(Err(fail(
                "stale_mailbox",
                format!("服务器信箱标识已变，本次{action}作废"),
            )));
        };
        let cur_box = mb.box_id()?;
        if let Err(rejected) = check_mail_box(req, Some(&cur_box), action) {
            return Ok(Err(rejected));
        }
        Ok(Ok((mb, cur_box)))
    }

    /// 给当前会话机器的、还没回报的信，连同信箱持久标识 `mail_box` 一起返回（只读打开，不建库）。
    pub(super) fn mail(&self, conn: &mut ConnSession, req: &Value) -> Result<Value> {
        let Some(mb) = MailBox::open_readonly(&self.git.data_dir)? else {
            if let Err(rejected) = check_mail_box(req, None, "读信") {
                return Ok(rejected);
            }
            conn.note_mail_listed(None, std::iter::empty());
            return Ok(json!({"ok": true, "mail_box": Value::Null, "mail": []}));
        };
        let box_id = mb.box_id_opt()?;
        if let Err(rejected) = check_mail_box(req, box_id.as_deref(), "读信") {
            return Ok(rejected);
        }
        let list = mb.pending(&conn.machine)?;
        conn.note_mail_listed(
            box_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(String::from),
            list.iter().map(|m| m.id),
        );
        let list: Vec<Value> = list.iter().map(|m| m.to_full_json()).collect();
        Ok(json!({"ok": true, "mail_box": box_id, "mail": list}))
    }

    /// 客户端在执行一封信前先向服务器原子登记 `taken` + `claim`，扛住本机 `state.db` 丢失。
    pub(super) fn mail_take(&self, conn: &mut ConnSession, req: &Value) -> Result<Value> {
        let id = match crate::compat::mail_id_from_req(req) {
            Ok(Some(id)) => id,
            Ok(None) => return Ok(fail("usage", "mail_take 要写 id")),
            Err(msg) => return Ok(fail("usage", msg)),
        };
        let claim = req["claim"].as_str().unwrap_or("");
        if claim.is_empty() {
            return Ok(fail("usage", "mail_take 要写 claim"));
        }
        let (mb, cur_box) = match self.open_mailbox_for_write(req, "取信")? {
            Ok(pair) => pair,
            Err(rejected) => return Ok(rejected),
        };
        let (taken, state) = mb.take_for(&conn.machine, id, claim)?;
        conn.note_mail_taken(id);
        Ok(json!({"ok": true, "taken": taken, "state": state, "mail_box": cur_box}))
    }

    pub(super) fn mail_done(&self, conn: &mut ConnSession, req: &Value) -> Result<Value> {
        let id = match crate::compat::mail_id_from_req(req) {
            Ok(Some(id)) => id,
            Ok(None) => return Ok(fail("usage", "mail_done 要写 id")),
            Err(msg) => return Ok(fail("usage", msg)),
        };
        let Some(state) = req["state"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(fail("usage", "mail_done 要写 state"));
        };
        let result = req["result"].as_str().unwrap_or("");
        let (mb, _) = match self.open_mailbox_for_write(req, "回报")? {
            Ok(pair) => pair,
            Err(rejected) => return Ok(rejected),
        };
        let changed = mb.done_for(&conn.machine, id, state, result)?;
        conn.note_mail_done(id);
        Ok(json!({"ok": true, "changed": changed}))
    }
}
