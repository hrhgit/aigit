//! 服务器侧信箱请求处理（`mail`、`mail_take`、`mail_done`）。
//!
//! 读路径（`mail`）严格只读打开、不建库；所有信箱请求遇信箱标识不符统一返回
//! `ok: false, error: "stale_mailbox"`。

use super::{Server, fail};
use crate::Result;
use crate::mail::MailBox;
use serde_json::{Value, json};

impl Server {
    /// 给 `machine` 的、还没回报的信，连同信箱持久标识 `mail_box` 一起返回（只读打开，不建库）。
    pub(super) fn mail(&self, req: &Value) -> Result<Value> {
        let machine = req["machine"].as_str().unwrap_or("");
        let asked_box = req["mail_box"].as_str().filter(|s| !s.is_empty());
        let Some(mb) = MailBox::open_readonly(&self.git.data_dir)? else {
            if asked_box.is_some() {
                return Ok(fail("stale_mailbox", "服务器信箱标识已变，本次读信作废"));
            }
            return Ok(json!({"ok": true, "mail_box": Value::Null, "mail": []}));
        };
        let box_id = mb.box_id_opt()?;
        if let Some(asked) = asked_box
            && box_id.as_deref() != Some(asked)
        {
            return Ok(fail("stale_mailbox", "服务器信箱标识已变，本次读信作废"));
        }
        let list = mb.pending(machine)?;
        let list: Vec<Value> = list.iter().map(|m| m.to_full_json()).collect();
        Ok(json!({"ok": true, "mail_box": box_id, "mail": list}))
    }

    /// 客户端在执行一封信前先向服务器原子登记 `taken` + `claim`，扛住本机 `state.db` 丢失。
    pub(super) fn mail_take(&self, req: &Value) -> Result<Value> {
        let Some(id) = req["mail"].as_i64() else {
            return Ok(fail("usage", "mail_take 要写 mail"));
        };
        let claim = req["claim"].as_str().unwrap_or("");
        if claim.is_empty() {
            return Ok(fail("usage", "mail_take 要写 claim"));
        }
        let asked_box = req["mail_box"].as_str().filter(|s| !s.is_empty());
        if asked_box.is_some() && MailBox::open_readonly(&self.git.data_dir)?.is_none() {
            return Ok(fail("stale_mailbox", "服务器信箱标识已变，本次取信作废"));
        }
        let mb = self.mailbox()?;
        let cur_box = mb.box_id()?;
        if let Some(asked) = asked_box
            && asked != cur_box
        {
            return Ok(fail("stale_mailbox", "服务器信箱标识已变，本次取信作废"));
        }
        let (taken, state) = mb.take(id, claim)?;
        Ok(json!({"ok": true, "taken": taken, "state": state, "mail_box": cur_box}))
    }

    pub(super) fn mail_done(&self, req: &Value) -> Result<Value> {
        let Some(id) = req["mail"].as_i64() else {
            return Ok(fail("usage", "mail_done 要写 mail"));
        };
        let Some(state) = req["state"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(fail("usage", "mail_done 要写 state"));
        };
        let result = req["result"].as_str().unwrap_or("");
        let asked_box = req["mail_box"].as_str().filter(|s| !s.is_empty());
        if asked_box.is_some() && MailBox::open_readonly(&self.git.data_dir)?.is_none() {
            return Ok(fail("stale_mailbox", "服务器信箱标识已变，本次回报作废"));
        }
        let mb = self.mailbox()?;
        let cur_box = mb.box_id()?;
        if let Some(asked) = asked_box
            && asked != cur_box
        {
            return Ok(fail("stale_mailbox", "服务器信箱标识已变，本次回报作废"));
        }
        let changed = mb.done(id, state, result)?;
        Ok(json!({"ok": true, "changed": changed}))
    }
}
