//! 服务器侧信箱请求处理（`mail`、`mail_take`、`mail_done`）。
//!
//! - 三处一律只认当前会话的机器号（`conn.machine`）：请求里的 `machine` 不一致报
//!   `machine_mismatch`，动别机信件按 `not_found` 回；
//! - 读路径（`mail`）严格只读打开、不建库；写路径（`mail_take`/`mail_done`）统一通过
//!   `open_mailbox_for_write` 打开已有信箱，缺库或信箱号不符统一返回 `stale_mailbox`。

use super::{ConnSession, Server, fail};
use crate::Result;
use crate::mail::MailBox;
use serde_json::{Value, json};

/// 核对会话机器号：未建会话报 `stale_session`，请求里带的 `machine` 与会话不符报 `machine_mismatch`。
fn mail_session_machine<'a>(
    conn: &'a ConnSession,
    req: &Value,
) -> std::result::Result<&'a str, Value> {
    if conn.machine.is_empty() {
        return Err(fail(
            "stale_session",
            "信箱请求缺少有效会话（请先发 hello 建立会话）",
        ));
    }
    if let Some(asked) = req["machine"].as_str()
        && asked != conn.machine
    {
        return Err(fail(
            "machine_mismatch",
            format!(
                "请求里的机器号 {asked} 与当前会话的机器号 {} 不一致",
                conn.machine
            ),
        ));
    }
    Ok(&conn.machine)
}

impl Server {
    /// 打开已有信箱并校验 `mail_box`：信箱不存在或标识不符一律回 `stale_mailbox`（绝不建库）。
    fn open_mailbox_for_write(
        &self,
        req: &Value,
        action: &str,
    ) -> Result<std::result::Result<(MailBox, String), Value>> {
        let asked_box = req["mail_box"].as_str().filter(|s| !s.is_empty());
        let Some(mb) = MailBox::open_existing(&self.git.data_dir)? else {
            return Ok(Err(fail(
                "stale_mailbox",
                format!("服务器信箱标识已变，本次{action}作废"),
            )));
        };
        let cur_box = mb.box_id()?;
        if let Some(asked) = asked_box
            && asked != cur_box
        {
            return Ok(Err(fail(
                "stale_mailbox",
                format!("服务器信箱标识已变，本次{action}作废"),
            )));
        }
        Ok(Ok((mb, cur_box)))
    }

    /// 给当前会话机器的、还没回报的信，连同信箱持久标识 `mail_box` 一起返回（只读打开，不建库）。
    pub(super) fn mail(&self, conn: &mut ConnSession, req: &Value) -> Result<Value> {
        let machine = match mail_session_machine(conn, req) {
            Ok(m) => m.to_string(),
            Err(rejected) => return Ok(rejected),
        };
        let asked_box = req["mail_box"].as_str().filter(|s| !s.is_empty());
        let asked_null = req.get("mail_box") == Some(&Value::Null);
        let Some(mb) = MailBox::open_readonly(&self.git.data_dir)? else {
            if asked_box.is_some() {
                return Ok(fail("stale_mailbox", "服务器信箱标识已变，本次读信作废"));
            }
            conn.note_mail_listed(None, std::iter::empty());
            return Ok(json!({"ok": true, "mail_box": Value::Null, "mail": []}));
        };
        let box_id = mb.box_id_opt()?;
        if let Some(asked) = asked_box {
            if box_id.as_deref() != Some(asked) {
                return Ok(fail("stale_mailbox", "服务器信箱标识已变，本次读信作废"));
            }
        } else if asked_null && box_id.is_some() {
            return Ok(fail("stale_mailbox", "服务器信箱标识已变，本次读信作废"));
        }
        let list = mb.pending(&machine)?;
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
        let machine = match mail_session_machine(conn, req) {
            Ok(m) => m.to_string(),
            Err(rejected) => return Ok(rejected),
        };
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
        let (taken, state) = mb.take_for(&machine, id, claim)?;
        conn.note_mail_taken(id);
        Ok(json!({"ok": true, "taken": taken, "state": state, "mail_box": cur_box}))
    }

    pub(super) fn mail_done(&self, conn: &mut ConnSession, req: &Value) -> Result<Value> {
        let machine = match mail_session_machine(conn, req) {
            Ok(m) => m.to_string(),
            Err(rejected) => return Ok(rejected),
        };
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
        let changed = mb.done_for(&machine, id, state, result)?;
        conn.note_mail_done(id);
        Ok(json!({"ok": true, "changed": changed}))
    }
}
