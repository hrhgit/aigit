//! 往下拿信箱：取信、核对目录、向服务器登记 `taken`（扛住 `state.db` 丢失）、执行并回报。
//!
//! 信的状态以服务器 `mail.db` 为准；本机 `state.db:mail` 只记待领/正在跑的口令（`new`/`taken`）
//! 与尚未确认回报的结果，服务器确认收到即删。

use crate::Result;
use crate::db::truncate_utf8;
use crate::link::Link;
use crate::machine::Machine;
use crate::mail::{MAIL_KEEP_SECS, Mail, MailState};
use serde_json::{Value, json};
use std::collections::HashSet;

const ABORTED_CRASH: &str = "中断：本机服务在跑这封信时被停掉，不知道跑完了没有，没有再跑";
const ABORTED_DB_LOST: &str =
    "中断：这封信之前已被取走但本机状态库丢失，不知道跑完了没有，没有再跑";
/// 失败命令回传结果的字节上限（64 KiB），防超大 stderr 撑爆管道和信箱（S17/L7）。
const MAX_FAILED_RESULT_BYTES: usize = 64 * 1024;

/// 过渡兼容（集中在一处）：根据 `hello` 返回的 `ops` 清单判断服务器是否支持 `mail_take`。
/// 旧服务器不返回 `ops` 时跳过 `mail_take`、仅靠本机记 `taken` 执行；不再靠猜测 `error == "usage"` 判断。
/// 删除条件：2027-03-01 后确认不再兼容不返回 `hello.ops` 的旧服务器时删除本函数及跳过分支。
fn server_supports_mail_take(m: &Machine) -> bool {
    m.supports_op("mail_take")
}

/// 取信箱里给本机的信，在那个目录里跑，跑完回报。同一封只跑一次（按 `(box_id, id)` 与服务器 `mail_take` 防重）。
pub fn mail(m: &mut Machine, link: &mut dyn Link) -> Result<usize> {
    let Some(me) = m.machine_id()? else {
        return Ok(0);
    };
    let said = link.call(json!({"op": "mail", "machine": me}))?;
    let got = crate::machine::checked(said)?;
    let box_id = got["mail_box"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(m.mail_box.as_deref())
        .unwrap_or("")
        .to_string();
    let mut count = 0;
    let mut deferred_err = None;
    let mut seen_ids = HashSet::new();
    let mut stale_box = false;
    for v in got["mail"].as_array().cloned().unwrap_or_default() {
        let Some(mail) = Mail::from_json(&v) else {
            continue;
        };
        seen_ids.insert(mail.id);
        m.seen_mail_id = m.seen_mail_id.max(mail.id);
        match handle_one_mail(m, link, &box_id, &mail)? {
            MailStep::Ran => count += 1,
            MailStep::Done => {}
            MailStep::Retry(err) => {
                if deferred_err.is_none() {
                    deferred_err = Some(err);
                }
            }
            MailStep::StaleBox => {
                stale_box = true;
                break;
            }
        }
    }
    if !stale_box && !box_id.is_empty() {
        reconcile_unreported_local_mail(m, link, &box_id, &seen_ids)?;
    }
    let _ = m.state.prune_mail(aigit_plugin_kit::now() - MAIL_KEEP_SECS);
    if let Some(err) = deferred_err {
        return Err(err);
    }
    Ok(count)
}

/// 收到 `stale_mailbox` 时丢掉属于旧信箱的待报结果（已经报不过去）并写一行日志。
fn drop_stale_box_results(m: &Machine, box_id: &str) -> Result<()> {
    let dropped = if box_id.is_empty() {
        0
    } else {
        m.state.clear_mail_for_box(box_id)?
    };
    eprintln!(
        "aigit-upstream：服务器信箱已更换（旧标识 {}），已丢弃 {dropped} 条旧信箱待报结果",
        aigit_plugin_kit::short_id(box_id)
    );
    Ok(())
}

/// 补报服务器 `pending` 列表里已经不再出现的本机待报记录（S21）：
/// 例如服务器已收走终态但 `mail_done` 回答在半路丢失，避免 `local_mail:aborted:*` 永远滞留。
fn reconcile_unreported_local_mail(
    m: &Machine,
    link: &mut dyn Link,
    box_id: &str,
    seen_ids: &HashSet<i64>,
) -> Result<()> {
    for local in m.state.unreported_mail(box_id)? {
        if seen_ids.contains(&local.id) {
            continue;
        }
        match MailState::parse(&local.state) {
            Some(MailState::New) => {
                m.state.delete_mail(box_id, local.id)?;
            }
            Some(MailState::Taken) => {
                m.state.finish_mail(
                    box_id,
                    local.id,
                    MailState::Aborted.as_str(),
                    ABORTED_CRASH,
                )?;
                if report_mail_done(
                    m,
                    link,
                    box_id,
                    local.id,
                    MailState::Aborted.as_str(),
                    ABORTED_CRASH,
                )? {
                    break;
                }
            }
            _ => {
                if report_mail_done(m, link, box_id, local.id, &local.state, &local.result)? {
                    break;
                }
            }
        }
    }
    Ok(())
}

enum MailStep {
    Ran,
    Done,
    Retry(crate::Error),
    StaleBox,
}

/// 向服务器回报一封信的终态；返回 `Ok(true)` 表示服务器回答 `stale_mailbox`（已清旧箱记录并停止本轮回报）。
/// 其他服务器错误（如 `usage`/`busy`）显式向上报错而不删本地记录（L7）。
fn report_mail_done(
    m: &Machine,
    link: &mut dyn Link,
    box_id: &str,
    id: i64,
    state: &str,
    result: &str,
) -> Result<bool> {
    let mut req = json!({"op": "mail_done", "mail": id, "state": state, "result": result});
    if !box_id.is_empty() {
        req["mail_box"] = json!(box_id);
    }
    let said = link.call(req)?;
    if said["ok"] != true && said["error"] == "stale_mailbox" {
        drop_stale_box_results(m, box_id)?;
        return Ok(true);
    }
    crate::machine::checked(said)?;
    m.state.delete_mail(box_id, id)?;
    Ok(false)
}

fn handle_one_mail(
    m: &Machine,
    link: &mut dyn Link,
    box_id: &str,
    mail: &Mail,
) -> Result<MailStep> {
    if let Some(local) = m.state.mail_entry(box_id, mail.id)? {
        match MailState::parse(&local.state) {
            Some(MailState::New) => {}
            Some(MailState::Taken) => {
                m.state
                    .finish_mail(box_id, mail.id, MailState::Aborted.as_str(), ABORTED_CRASH)?;
                if report_mail_done(
                    m,
                    link,
                    box_id,
                    mail.id,
                    MailState::Aborted.as_str(),
                    ABORTED_CRASH,
                )? {
                    return Ok(MailStep::StaleBox);
                }
                return Ok(MailStep::Done);
            }
            _ => {
                if report_mail_done(m, link, box_id, mail.id, &local.state, &local.result)? {
                    return Ok(MailStep::StaleBox);
                }
                return Ok(MailStep::Done);
            }
        }
    } else if mail.state == MailState::Taken.as_str() {
        // 服务器已经标成 taken 但本机 state.db 里没有记录（state.db 丢失）：绝不重跑，报 aborted。
        m.state.finish_mail(
            box_id,
            mail.id,
            MailState::Aborted.as_str(),
            ABORTED_DB_LOST,
        )?;
        if report_mail_done(
            m,
            link,
            box_id,
            mail.id,
            MailState::Aborted.as_str(),
            ABORTED_DB_LOST,
        )? {
            return Ok(MailStep::StaleBox);
        }
        return Ok(MailStep::Done);
    }

    match check_mail_dir(&m.run, mail) {
        MailDir::Retry(err) => return Ok(MailStep::Retry(err)),
        MailDir::Gone(reason) => {
            m.state
                .finish_mail(box_id, mail.id, MailState::DirGone.as_str(), &reason)?;
            if report_mail_done(
                m,
                link,
                box_id,
                mail.id,
                MailState::DirGone.as_str(),
                &reason,
            )? {
                return Ok(MailStep::StaleBox);
            }
            return Ok(MailStep::Ran);
        }
        MailDir::Ready => {}
    }

    if let Some(step) = claim_mail(m, link, box_id, mail)? {
        return Ok(step);
    }

    m.state.mark_mail_taken(box_id, mail.id)?;
    link.fault("mail_before_exec")?;
    let (state, result) = exec_mail(m, mail);
    link.fault("mail_after_exec")?;
    m.state
        .finish_mail(box_id, mail.id, state.as_str(), &result)?;
    if report_mail_done(m, link, box_id, mail.id, state.as_str(), &result)? {
        return Ok(MailStep::StaleBox);
    }
    Ok(MailStep::Ran)
}

fn claim_mail(
    m: &Machine,
    link: &mut dyn Link,
    box_id: &str,
    mail: &Mail,
) -> Result<Option<MailStep>> {
    if !server_supports_mail_take(m) {
        return Ok(None);
    }
    let claim = m.state.prepare_mail(box_id, mail.id)?;
    let mut take_req = json!({"op": "mail_take", "mail": mail.id, "claim": claim});
    if !box_id.is_empty() {
        take_req["mail_box"] = json!(box_id);
    }
    let taken = link.call(take_req)?;
    if taken["ok"] != true {
        if taken["error"] == "stale_mailbox" {
            drop_stale_box_results(m, box_id)?;
            return Ok(Some(MailStep::StaleBox));
        }
        crate::machine::checked(taken)?;
        return Ok(None);
    }
    if taken["taken"] == true {
        return Ok(None);
    }
    let srv_state = taken["state"].as_str().unwrap_or("");
    if srv_state == MailState::Taken.as_str() {
        m.state.finish_mail(
            box_id,
            mail.id,
            MailState::Aborted.as_str(),
            ABORTED_DB_LOST,
        )?;
        if report_mail_done(
            m,
            link,
            box_id,
            mail.id,
            MailState::Aborted.as_str(),
            ABORTED_DB_LOST,
        )? {
            return Ok(Some(MailStep::StaleBox));
        }
    } else {
        m.state.delete_mail(box_id, mail.id)?;
    }
    Ok(Some(MailStep::Done))
}

enum MailDir {
    Ready,
    Gone(String),
    Retry(crate::Error),
}

/// 查本机中心确认信写明的目录还在不在：只有 `not_found` 或目录确实没了才算 `dir_gone`，
/// 别的瞬时错误（锁忙、拉起失败等）留待下次重试，绝不把可执行的信判死。
fn check_mail_dir(run: &crate::run::Runner, mail: &Mail) -> MailDir {
    let shown = run.request(&json!({"op": "show", "id": mail.change}));
    if shown["ok"] != true {
        if shown["error"] == "not_found" {
            return MailDir::Gone(format!(
                "改动 {} 不在本机，目录 {} 已经没了",
                aigit_plugin_kit::short_id(&mail.change),
                mail.path
            ));
        }
        let err = crate::machine::checked(shown)
            .err()
            .unwrap_or_else(|| crate::Error::new("aigit", "查询本机改动失败"));
        return MailDir::Retry(err);
    }
    let dir = &shown["dir"];
    let here = dir["path"].as_str() == Some(mail.path.as_str()) && dir["gone"] == false;
    if !here || !std::path::Path::new(&mail.path).is_dir() {
        return MailDir::Gone(format!("目录 {} 已经没了", mail.path));
    }
    MailDir::Ready
}

/// 在已核对存在的目录里跑那条 aigit 命令（有标准输入时原样透传）。
/// 命令输出了含布尔 `ok` 的 JSON 对象时按 `ok` 判成败，否则按退出码判成败；失败输出按 64 KiB 截断。
fn exec_mail(m: &Machine, mail: &Mail) -> (MailState, String) {
    let runner = m.run.at(std::path::Path::new(&mail.path));
    let mut args = vec!["-C", mail.path.as_str()];
    args.extend(mail.args.iter().map(String::as_str));
    let stdin = mail.stdin.as_deref().map(str::as_bytes);
    match runner.aigit_out(&args, stdin) {
        Ok(out) => {
            let stdout = out.text();
            let json_ok = serde_json::from_str::<Value>(stdout.trim())
                .ok()
                .filter(Value::is_object)
                .and_then(|v| v.get("ok").and_then(Value::as_bool));
            let succeeded = json_ok.unwrap_or(out.code == 0);
            if succeeded {
                return (MailState::Done, stdout);
            }
            let stdout_t = stdout.trim();
            let stderr = out.stderr.trim();
            let body = match (stdout_t.is_empty(), stderr.is_empty()) {
                (false, false) => format!("{stdout_t}\n{stderr}"),
                (false, true) => stdout_t.to_string(),
                (true, false) => stderr.to_string(),
                (true, true) => String::new(),
            };
            let (head, truncated) = truncate_utf8(&body, MAX_FAILED_RESULT_BYTES);
            let msg = if truncated {
                format!("退出码 {}：{head}\n…（输出已截断）", out.code)
            } else {
                format!("退出码 {}：{head}", out.code)
            };
            (MailState::Failed, msg)
        }
        Err(e) => (MailState::Failed, e.message),
    }
}
