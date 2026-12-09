//! 请求结果核对与收尾：服务器已落的先记 `settling` 跟上主干再核对本机条目（S7），
//! 判撤回前先查拉回来的服务器主干 `refs/aigit/upstream/main` 上这一版是否仍在（upformal3 #18）；
//! 取消转发与收尾统一放在同目录的 `cancel.rs`。

use super::cancel::{finish_canceling, forward_cancels};
use super::local_target_matches;
use crate::Result;
use crate::link::{Link, answer};
use crate::local::Request;
use crate::machine::Machine;
use aigit_plugin_kit::git::MAIN_REF;
use serde_json::{Value, json};

/// 看服务器上排着的请求有没有结果：落了先记 `settling` 跟上主干再核对本机条目（S7）；
/// `canceled` 或被服务器原位顶替的本机也取消（S3）；`noop` 在主干追上后自然结成 `noop`；
/// `rejected` 照抄原因退回。
pub fn check_requests(m: &mut Machine, link: &mut dyn Link) -> Result<usize> {
    forward_cancels(m, link)?;
    let mut count = 0;
    let mut need_follow_main = false;
    for r in m.state.requests(&["sent"])? {
        let Some(entry) = r.server_entry else {
            continue;
        };
        let said = link.call(json!({"op": "entry", "entry": entry}))?;
        let Ok(e) = answer(&said) else { continue };
        // 服务器上这一条已被更新版本原位顶替：旧请求当作被顶替，绝不把新版的结果张冠李戴。
        if r.is_land() && !local_target_matches(e, &r) {
            m.state
                .move_request(r.entry, &r.version, "sent", "canceling", None, "")?;
            count += 1;
            continue;
        }
        match e["state"].as_str() {
            Some("landed") => {
                m.state
                    .move_request(r.entry, &r.version, "sent", "settling", None, "")?;
                need_follow_main = true;
                count += 1;
            }
            Some("noop") => {
                m.state
                    .move_request(r.entry, &r.version, "sent", "noop", None, "")?;
                need_follow_main = true;
                count += 1;
            }
            Some("canceled") => {
                m.state
                    .move_request(r.entry, &r.version, "sent", "canceling", None, "")?;
                count += 1;
            }
            Some("rejected") => {
                let reason = denial(e);
                m.state
                    .move_request(r.entry, &r.version, "sent", "denied", None, &reason)?;
                count += 1;
            }
            _ => {}
        }
    }
    if need_follow_main {
        m.server_main = None;
        let _ = crate::down::follow_main(m, link)?;
    }
    finish_canceling(m)?;
    finish_settling(m, link, need_follow_main)?;
    retry_waiting(m)?;
    Ok(count)
}

/// S7 + upformal3 #18：核对服务器已落地的请求（`settling`）：
/// - 本机已结束直接记成 `landed`；
/// - 若本机主干包含服务器主干（`caught_up`）、本机条目却仍在队里：
///   先检查拉回来的服务器主干 `refs/aigit/upstream/main` 上这一版（或这次撤回）是否仍有效；
///   若服务器主干上仍然落着（例如服务器把撤回提交 git-rewind 退回掉了，本机还带着旧撤回提交），
///   保留在 `settling` 不误判为“撤回了”，等 `aigit upstream reset` 后自然结成 `landed`（#18）；
///   只有服务器主干上确实不再落着时才判 `denied` 并收尾。
fn finish_settling(m: &mut Machine, link: &mut dyn Link, followed: bool) -> Result<()> {
    let settling = m.state.requests(&["settling"])?;
    if settling.is_empty() {
        return Ok(());
    }
    if !followed {
        let any_still_in_line = settling.iter().any(|r| {
            let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
            local["ok"] == true
                && local_target_matches(&local, r)
                && matches!(
                    local["state"].as_str(),
                    Some("waiting" | "queued" | "asking")
                )
        });
        if any_still_in_line {
            m.server_main = None;
            let _ = crate::down::follow_main(m, link)?;
        }
    }
    let caught_up = match (m.run.rev(MAIN_REF)?, m.run.rev(crate::up::UPSTREAM_MAIN)?) {
        (Some(loc), Some(srv)) => loc == srv || m.run.is_ancestor(&srv, &loc)?,
        _ => false,
    };
    for r in settling {
        let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
        if local["ok"] != true {
            if local["error"] == "not_found" {
                m.state
                    .move_request(r.entry, &r.version, "settling", "landed", None, "")?;
            }
            continue;
        }
        if !local_target_matches(&local, &r) {
            m.state
                .move_request(r.entry, &r.version, "settling", "landed", None, "")?;
            continue;
        }
        match local["state"].as_str() {
            Some("landed" | "canceled" | "rejected" | "noop") => {
                m.state
                    .move_request(r.entry, &r.version, "settling", "landed", None, "")?;
            }
            Some("waiting" | "queued" | "asking") if caught_up => {
                if r.is_rollback() {
                    if local["state"] == "waiting" {
                        let entry = r.entry.to_string();
                        let said = m.run.aigit(&["queue", "retry", &entry, "--json"]);
                        let state = said["entry"]["state"].as_str().or(said["state"].as_str());
                        if said["ok"] == true
                            && state.is_some_and(|s| s != "waiting" && s != "queued")
                        {
                            m.state.move_request(
                                r.entry, &r.version, "settling", "landed", None, "",
                            )?;
                        }
                    }
                } else if !still_effective_on_upstream_main(m, &r)? {
                    let why = "服务器已落地但随后被撤回或退回，请同步后按需重新请求";
                    m.state
                        .move_request(r.entry, &r.version, "settling", "denied", None, why)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// 核对拉回来的服务器主干（`refs/aigit/upstream/main` 第一父提交线）上 `r` 是否仍处于有效落地状态
/// （upformal3 #18，`Cfg.settleCheck`）：
/// - 普通落地：存在一条未在之后被 `Aigit-Revert: <H>` 撤回的 `Aigit-Change`/`Aigit-Version` 落地提交；
/// - 单次撤回：存在一条 `Aigit-Revert: <r.reverts>` 提交。
fn still_effective_on_upstream_main(m: &Machine, r: &Request) -> Result<bool> {
    if m.run.rev(crate::up::UPSTREAM_MAIN)?.is_none() {
        return Ok(false);
    }
    if r.is_revert() {
        return has_revert_trailer_in_range(m, &r.reverts, crate::up::UPSTREAM_MAIN);
    }
    if !r.is_land() || r.version.is_empty() {
        return Ok(false);
    }
    let grep = format!("Aigit-Version: {}", r.version);
    let out = m.run.git(&[
        "log",
        "--first-parent",
        "--fixed-strings",
        "--grep",
        &grep,
        "--format=%H%x1f%(trailers:key=Aigit-Change,valueonly,separator=,)%x1f%(trailers:key=Aigit-Version,valueonly,separator=,)%x00",
        crate::up::UPSTREAM_MAIN,
    ])?;
    if out.code != 0 {
        return Ok(false);
    }
    let text = out.text();
    for rec in text.split('\0') {
        let rec = rec.trim();
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.split('\x1f');
        let Some(commit) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let changes = parts.next().unwrap_or("");
        let versions = parts.next().unwrap_or("");
        let change_ok = changes.split(',').any(|c| c.trim() == r.change);
        let version_ok = versions.split(',').any(|v| v.trim() == r.version);
        if !change_ok || !version_ok {
            continue;
        }
        let range = format!("{commit}..{}", crate::up::UPSTREAM_MAIN);
        if !has_revert_trailer_in_range(m, commit, &range)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_revert_trailer_in_range(m: &Machine, landing_sha: &str, rev_spec: &str) -> Result<bool> {
    let grep = format!("Aigit-Revert: {landing_sha}");
    let out = m.run.git(&[
        "log",
        "--first-parent",
        "--fixed-strings",
        "--grep",
        &grep,
        "--format=%(trailers:key=Aigit-Revert,valueonly,separator=,)%x00",
        rev_spec,
    ])?;
    if out.code != 0 {
        return Ok(false);
    }
    let text = out.text();
    Ok(text
        .split('\0')
        .flat_map(|rec| rec.split(','))
        .any(|v| v.trim() == landing_sha))
}

fn retry_waiting(m: &Machine) -> Result<()> {
    for (from, to) in [("noop", "told"), ("denied", "told")] {
        for r in m.state.requests(&[from])? {
            let local = m.run.request(&json!({"op": "entry", "entry": r.entry}));
            if local["ok"] == true && !local_target_matches(&local, &r) {
                m.state
                    .move_request(r.entry, &r.version, from, to, None, &r.reason)?;
                continue;
            }
            let entry = r.entry.to_string();
            let said = m.run.aigit(&["queue", "retry", &entry, "--json"]);
            let state = said["entry"]["state"].as_str().or(said["state"].as_str());
            if said["ok"] == true && state.is_some_and(|s| s != "waiting" && s != "queued") {
                m.state
                    .move_request(r.entry, &r.version, from, to, None, &r.reason)?;
            }
        }
    }
    Ok(())
}

/// 服务器没落的原因，照抄它的话。
fn denial(e: &Value) -> String {
    let detail = &e["detail"];
    if let Some(msg) = detail["message"].as_str().filter(|s| !s.is_empty()) {
        return msg.to_string();
    }
    let reason = e["reason"].as_str().unwrap_or("");
    match detail {
        Value::Null => format!("服务器没有落地：{reason}"),
        d => format!("服务器没有落地：{reason} {d}"),
    }
}
