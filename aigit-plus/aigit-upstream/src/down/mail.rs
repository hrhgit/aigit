//! 往下拿信箱：取信、核对目录、向服务器登记 `taken`（扛住 `state.db` 丢失）、执行并回报。

use crate::Result;
use crate::link::Link;
use crate::machine::Machine;
use crate::mail::Mail;
use serde_json::json;

const ABORTED_CRASH: &str = "中断：本机服务在跑这封信时被停掉，不知道跑完了没有，没有再跑";
const ABORTED_DB_LOST: &str =
    "中断：这封信之前已被取走但本机状态库丢失，不知道跑完了没有，没有再跑";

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
    for v in got["mail"].as_array().cloned().unwrap_or_default() {
        let Some(mail) = Mail::from_json(&v) else {
            continue;
        };
        match handle_one_mail(m, link, &box_id, &mail)? {
            MailStep::Ran => count += 1,
            MailStep::Done => {}
            MailStep::Retry(err) => {
                if deferred_err.is_none() {
                    deferred_err = Some(err);
                }
            }
            MailStep::StaleBox => break,
        }
    }
    let _ = m
        .state
        .prune_mail(aigit_plugin_kit::now() - crate::local::MAIL_KEEP_SECS);
    if let Some(err) = deferred_err {
        return Err(err);
    }
    Ok(count)
}

enum MailStep {
    Ran,
    Done,
    Retry(crate::Error),
    StaleBox,
}

fn report_mail_done(
    m: &Machine,
    link: &mut dyn Link,
    box_id: &str,
    id: i64,
    state: &str,
    result: &str,
) -> Result<()> {
    let mut req = json!({"op": "mail_done", "mail": id, "state": state, "result": result});
    if !box_id.is_empty() {
        req["mail_box"] = json!(box_id);
    }
    let said = link.call(req)?;
    if said["ok"] == true {
        m.state.mail_reported(box_id, id)?;
    }
    Ok(())
}

fn handle_one_mail(
    m: &Machine,
    link: &mut dyn Link,
    box_id: &str,
    mail: &Mail,
) -> Result<MailStep> {
    if let Some(local) = m.state.mail_entry(box_id, mail.id)? {
        match local.state.as_str() {
            "claiming" => {}
            "running" => {
                m.state
                    .finish_mail(box_id, mail.id, "aborted", ABORTED_CRASH)?;
                report_mail_done(m, link, box_id, mail.id, "aborted", ABORTED_CRASH)?;
                return Ok(MailStep::Done);
            }
            state => {
                report_mail_done(m, link, box_id, mail.id, state, &local.result)?;
                return Ok(MailStep::Done);
            }
        }
    } else if mail.state == "taken" {
        // 服务器已经标成 taken 但本机 state.db 里没有记录（state.db 丢失）：绝不重跑，报 aborted。
        m.state
            .finish_mail(box_id, mail.id, "aborted", ABORTED_DB_LOST)?;
        report_mail_done(m, link, box_id, mail.id, "aborted", ABORTED_DB_LOST)?;
        return Ok(MailStep::Done);
    }

    match check_mail_dir(&m.run, mail) {
        MailDir::Retry(err) => return Ok(MailStep::Retry(err)),
        MailDir::Gone(reason) => {
            m.state.finish_mail(box_id, mail.id, "dir_gone", &reason)?;
            report_mail_done(m, link, box_id, mail.id, "dir_gone", &reason)?;
            return Ok(MailStep::Ran);
        }
        MailDir::Ready => {}
    }

    let claim = m.state.prepare_mail(box_id, mail.id)?;
    let mut take_req = json!({"op": "mail_take", "mail": mail.id, "claim": claim});
    if !box_id.is_empty() {
        take_req["mail_box"] = json!(box_id);
    }
    let taken = link.call(take_req)?;
    if taken["ok"] == true {
        if taken["taken"] != true {
            let srv_state = taken["state"].as_str().unwrap_or("");
            if srv_state == "taken" {
                m.state
                    .finish_mail(box_id, mail.id, "aborted", ABORTED_DB_LOST)?;
                report_mail_done(m, link, box_id, mail.id, "aborted", ABORTED_DB_LOST)?;
            } else if !srv_state.is_empty() {
                m.state.finish_mail(box_id, mail.id, srv_state, "")?;
                m.state.mail_reported(box_id, mail.id)?;
            }
            return Ok(MailStep::Done);
        }
    } else if taken["error"] == "stale_mailbox" {
        return Ok(MailStep::StaleBox);
    } else if taken["error"] != "usage" {
        // 过渡兼容：旧服务器不认识 `mail_take` 时回 `usage`，退回仅本机记 `running`；
        // 确认不再兼容旧服务器后删去 `!= "usage"` 分支，直接报服务器错误。
        crate::machine::checked(taken)?;
    }

    m.state.mark_mail_running(box_id, mail.id)?;
    link.fault("mail_before_exec")?;
    let (state, result) = exec_mail(m, mail);
    link.fault("mail_after_exec")?;
    m.state.finish_mail(box_id, mail.id, state, &result)?;
    report_mail_done(m, link, box_id, mail.id, state, &result)?;
    Ok(MailStep::Ran)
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
fn exec_mail(m: &Machine, mail: &Mail) -> (&'static str, String) {
    let runner = m.run.at(std::path::Path::new(&mail.path));
    let mut args = vec!["-C", mail.path.as_str()];
    args.extend(mail.args.iter().map(String::as_str));
    let stdin = mail.stdin.as_deref().map(str::as_bytes);
    match runner.aigit_out(&args, stdin) {
        Ok(out) if out.code == 0 => ("done", out.text()),
        Ok(out) => (
            "failed",
            format!("退出码 {}：{}{}", out.code, out.text(), out.stderr.trim()),
        ),
        Err(e) => ("failed", e.message),
    }
}
