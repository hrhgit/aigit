//! 一次问一批改动最新的一版（中心的 `latest`），本机一边和服务器一边都用。
//! 一个改动一项，和 `show` 的回答同样的字段，只是不带全部版本。

use crate::Result;
use crate::link::Link;
use crate::machine::{Machine, checked};
use serde_json::{Value, json};

/// 一次最多问几个，和中心的上限一样。
pub const MAX: usize = 1000;

/// 本机中心里这些改动各自最新的一版，按给的次序。
pub fn local(m: &Machine, changes: &[String]) -> Result<Vec<Value>> {
    let got = m.local(json!({"op": "latest", "ids": changes}))?;
    items(&got, changes.len())
}

/// 服务器上这些改动各自最新的一版，按给的次序。
pub fn server(link: &mut dyn Link, changes: &[String]) -> Result<Vec<Value>> {
    let said = link.call(json!({"op": "latest", "ids": changes}))?;
    if said["error"] == "usage" {
        return old_server(link, changes);
    }
    items(&checked(said)?, changes.len())
}

fn items(got: &Value, n: usize) -> Result<Vec<Value>> {
    let items = got["changes"].as_array().cloned().unwrap_or_default();
    if items.len() != n {
        let text = format!("问了 {n} 个改动，中心答了 {} 个", items.len());
        return crate::err("aigit", text);
    }
    Ok(items)
}

/// 过渡兼容（2027-03-01 后可删）：服务器上的 aigit 或 aigit-upstream 还不认 `latest`，
/// 一个一个 `show` 答成同样的样子；确认不再兼容无 `latest` 的旧服务器后删除。
fn old_server(link: &mut dyn Link, changes: &[String]) -> Result<Vec<Value>> {
    let mut items = Vec::with_capacity(changes.len());
    for change in changes {
        let mut said = link.call(json!({"op": "show", "id": change}))?;
        said["id"] = json!(change);
        items.push(said);
    }
    Ok(items)
}
