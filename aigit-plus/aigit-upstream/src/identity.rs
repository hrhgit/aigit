//! 统一的身份核对与按对方记的缓存作废（覆盖 S8 服务器/信箱身份变化与 M14 本机机器号变化/同号检测）。

use crate::Result;
use crate::batch;
use crate::machine::{MACHINE_KEY, Machine};
use crate::mainline::SEEN_MAIN;
use crate::up::UPSTREAM_MAIN;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};

pub const SERVER_MACHINE_KEY: &str = "server_machine";
pub const MAIL_BOX_KEY: &str = "mail_box";

/// 本机仓库位置指纹（`<主机名>:<规范化 common_dir>`）：随 `hello` 发给服务器，
/// 用于发现两台机器或两个目录拷贝了 `.git/aigit/state.db` 共用同一个机器号。
pub fn client_site(git: &Git) -> String {
    let host = crate::platform::hostname().unwrap_or_else(|| "unknown-host".into());
    let path = std::fs::canonicalize(&git.common_dir).unwrap_or_else(|_| git.common_dir.clone());
    format!("{host}:{}", path.to_string_lossy())
}

/// 发 `hello` 前核对本机中心当前的机器号：
/// - 首次查询时写入缓存；
/// - 和缓存不等（本机中心被重建）时更新缓存、作废旧缓存并记 `machine_changed` 警报，
///   返回 `changed = true` 提示守护进程重连长连接。
pub fn refresh_local(m: &Machine, local_info: &Value) -> Result<(String, bool)> {
    let live = local_info["machine"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cached = m.state.meta(MACHINE_KEY)?.filter(|s| !s.is_empty());
    let Some(new_id) = live else {
        return Ok((cached.unwrap_or_default(), false));
    };
    if cached.as_deref() == Some(new_id.as_str()) {
        return Ok((new_id, false));
    }
    m.state.set_meta(MACHINE_KEY, &new_id)?;
    if let Some(old_id) = cached {
        invalidate_for_identity_change(m, true, None)?;
        let short = aigit_plugin_kit::short_id;
        let text = format!(
            "本机中心的机器号从 {} 变为 {}，已作废旧缓存重新同步；此前发往旧机器号的信不会自动送达",
            short(&old_id),
            short(&new_id)
        );
        m.state
            .alarm("machine_changed", &text, aigit_plugin_kit::now())?;
        return Ok((new_id, true));
    }
    Ok((new_id, false))
}

/// 核对 `hello` 返回的服务器机器号与信箱标识：
/// - 与本机同号时记 `duplicate_machine` 警报并拒绝同步；
/// - 服务器标识变了时作废按旧服务器记的全部缓存（信、`requests.server_entry`、`sent`、`imported`、
///   `SERVER_SEQ`、`SEEN_MAIN`）并记 `server_changed` 警报，返回 `Ok(true)` 触发重新引导；
/// - 仅信箱标识变了（服务器重建 `mail.db`）时清旧信箱缓存并记 `mailbox_reset` 警报。
pub fn verify_server(m: &mut Machine, my_id: &str, hello: &Value) -> Result<bool> {
    let new_srv = hello["server_machine"].as_str().filter(|s| !s.is_empty());
    let new_box = hello["mail_box"].as_str().filter(|s| !s.is_empty());
    if !my_id.is_empty() && new_srv == Some(my_id) {
        let short = aigit_plugin_kit::short_id(my_id);
        let text = format!(
            "本机机器号 {short} 与服务器中心相同（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
             请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
        );
        m.state
            .alarm("duplicate_machine", &text, aigit_plugin_kit::now())?;
        return crate::err("duplicate_machine", text);
    }
    m.state.clear_alarm("duplicate_machine")?;
    m.mail_box = new_box.map(String::from);

    let old_srv = m.state.meta(SERVER_MACHINE_KEY)?.filter(|s| !s.is_empty());
    let old_box = m.state.meta(MAIL_BOX_KEY)?.filter(|s| !s.is_empty());

    if let (Some(old_s), Some(new_s)) = (old_srv.as_deref(), new_srv)
        && old_s != new_s
    {
        invalidate_for_identity_change(m, false, new_box)?;
        m.state.set_meta(SERVER_MACHINE_KEY, new_s)?;
        match new_box {
            Some(nb) => m.state.set_meta(MAIL_BOX_KEY, nb)?,
            None => m.state.delete_meta(MAIL_BOX_KEY)?,
        }
        let short = aigit_plugin_kit::short_id;
        let text = format!(
            "上游服务器标识从 {} 变为 {}，已作废按旧服务器记的缓存并重新同步",
            short(old_s),
            short(new_s)
        );
        m.state
            .alarm("server_changed", &text, aigit_plugin_kit::now())?;
        return Ok(true);
    }
    if old_srv.is_none()
        && let Some(new_s) = new_srv
    {
        m.state.set_meta(SERVER_MACHINE_KEY, new_s)?;
    }

    if let (Some(old_b), Some(new_b)) = (old_box.as_deref(), new_box)
        && old_b != new_b
    {
        m.state.set_meta(MAIL_BOX_KEY, new_b)?;
        m.state.clear_mail_except(new_b)?;
        let short = aigit_plugin_kit::short_id;
        let text = format!(
            "服务器信箱标识从 {} 变为 {}（服务器信箱可能被重建），已按新信箱重新防重",
            short(old_b),
            short(new_b)
        );
        m.state
            .alarm("mailbox_reset", &text, aigit_plugin_kit::now())?;
    } else if old_box.is_none()
        && let Some(new_b) = new_box
    {
        m.state.set_meta(MAIL_BOX_KEY, new_b)?;
    }
    Ok(false)
}

/// 作废按旧身份记下的库缓存和主干引用，并把本机仍开着的自有改动标回 `up_dirty` 以便重送。
fn invalidate_for_identity_change(
    m: &Machine,
    clear_local_seq: bool,
    keep_mail_box: Option<&str>,
) -> Result<()> {
    m.state.invalidate_caches(clear_local_seq, keep_mail_box)?;
    let _ = m.run.git(&["update-ref", "-d", SEEN_MAIN]);
    let _ = m.run.git(&["update-ref", "-d", UPSTREAM_MAIN]);
    let open = m.run.request(&json!({"op": "changes", "all": false}));
    if open["ok"] != true {
        return Ok(());
    }
    let ids: Vec<String> = open["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["id"].as_str().map(String::from))
        .collect();
    for chunk in ids.chunks(batch::MAX) {
        let shown = batch::local(m, chunk)?;
        for (id, item) in chunk.iter().zip(&shown) {
            if item["ok"] == true && item["dir"]["gone"].is_boolean() {
                m.state.mark_dirty("up_dirty", id)?;
            }
        }
    }
    Ok(())
}
