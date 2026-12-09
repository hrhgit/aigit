//! 一次问一批改动最新的一版（中心的 `latest`），本机一边和服务器一边都用。
//! 一个改动一项，和 `show` 的回答同样的字段，只是不带全部版本。

use crate::Result;
use crate::link::Link;
use crate::machine::{Machine, checked};
use serde_json::{Value, json};

/// 一次最多问几个，和中心的上限一样。
pub const MAX: usize = 1000;

/// 本机中心里所有开着的改动各自最新的一版（单次读快照，不受 `MAX` 截断）。
pub fn local_open(m: &Machine) -> Result<Vec<Value>> {
    let got = m.local(json!({"op": "latest", "open": true}))?;
    open_items(got)
}

/// 服务器上所有开着的改动各自最新的一版（单次读快照，不受 `MAX` 截断）。
pub fn server_open(link: &mut dyn Link) -> Result<Vec<Value>> {
    let said = link.call(json!({"op": "latest", "open": true}))?;
    if said["error"] == "usage" {
        return crate::compat::batch_server_open_fallback(link);
    }
    open_items(checked(said)?)
}

/// 本机中心里这些改动各自最新的一版，按给的次序。
pub fn local(m: &Machine, changes: &[String]) -> Result<Vec<Value>> {
    let got = m.local(json!({"op": "latest", "ids": changes}))?;
    items(&got, changes.len())
}

/// 服务器上这些改动各自最新的一版，按给的次序。
pub fn server(link: &mut dyn Link, changes: &[String]) -> Result<Vec<Value>> {
    let said = link.call(json!({"op": "latest", "ids": changes}))?;
    if said["error"] == "usage" {
        return crate::compat::batch_server_fallback_show(link, changes);
    }
    items(&checked(said)?, changes.len())
}

fn open_items(got: Value) -> Result<Vec<Value>> {
    let list = got["changes"].as_array().cloned().unwrap_or_default();
    for item in &list {
        if item["ok"] != true && item["error"] != "not_found" {
            checked(item.clone())?;
        }
    }
    Ok(list)
}

fn items(got: &Value, n: usize) -> Result<Vec<Value>> {
    let items = got["changes"].as_array().cloned().unwrap_or_default();
    if items.len() != n {
        let text = format!("问了 {n} 个改动，中心答了 {} 个", items.len());
        return crate::err("aigit", text);
    }
    Ok(items)
}
