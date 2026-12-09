//! 服务器那一端做的事：一行请求进来，给一行回答。
//!
//! 服务器上是一个普通的 aigit 中心。`aigit request` 的请求原样转给它；另外
//! 有六个服务器自己的操作：`hello`（连上）、`client_alarms`（客户端补报分叉警报）、
//! `main_in`（并进本机 `main` 分支上的提交）、`mail`、`mail_take` 和 `mail_done`（信箱）。
//! 不起任何常驻的东西，`serve` 跟着连接活着。
//!
//! 会话把关只在服务器入口（[`Server::handle_in_session`]）做一处：除明确列为只读的
//! 操作外一律视为写操作，缺少会话或会话代数过期一律拒绝（`stale_session`）。

mod mail;
mod main_in;

use crate::mail::MailBox;
use crate::run::Runner;
use crate::server_state::ServerState;
use crate::{PROTOCOL, Result};
use aigit_plugin_kit::center::{Stream, StreamBreak};
use aigit_plugin_kit::git::{Git, MAIN_REF};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Mutex;

/// 原样转给中心的请求。只读的和本机要用到的写操作（含带 `who` 的撤回/退回主干）。
pub const FORWARDED: [&str; 13] = [
    "publish", "close", "enqueue", "revert", "cancel", "entry", "show", "latest", "events", "main",
    "queue", "changes", "status",
];

/// 服务器自身实现的操作（`hello` 连同 `FORWARDED` 一起返回给客户端作为支持清单）。
pub const SERVER_OPS: [&str; 6] = [
    "hello",
    "client_alarms",
    "main_in",
    "mail",
    "mail_take",
    "mail_done",
];

/// 明确声明为只读（或建会话的 `hello`）的操作；除此之外的一切已知与新加操作都算写操作。
pub const READ_ONLY_OPS: [&str; 10] = [
    "hello", "mail", "entry", "show", "latest", "events", "main", "queue", "changes", "status",
];

/// 除明确列为只读的那几个外，全都算写操作（新加的操作如 `client_alarms` 自然在内）。
pub(crate) fn is_write_op(op: &str) -> bool {
    !READ_ONLY_OPS.contains(&op)
}

fn needs_server_role_check(op: &str) -> bool {
    op == "hello" || op == "mail" || is_write_op(op)
}

fn supported_ops() -> Vec<&'static str> {
    SERVER_OPS.into_iter().chain(FORWARDED).collect()
}

/// 一条服务器连接持有的会话状态：仅在服务器侧由 `hello` 确立并在本连接上核对。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ConnSession {
    pub machine: String,
    pub epoch: Option<i64>,
}

pub struct Server {
    pub run: Runner,
    pub git: Git,
    /// 复用同一条 `aigit request --stream` 子进程；流断了自动重开。
    stream: Mutex<Option<Stream>>,
}

pub(super) fn can_retry_after_send(req: &Value) -> bool {
    let op = req["op"].as_str().unwrap_or("");
    matches!(
        op,
        "main" | "show" | "latest" | "entry" | "events" | "queue" | "changes" | "status"
    ) || req["request_id"].as_str().is_some_and(|s| !s.is_empty())
}

pub(super) fn fail(code: &str, message: impl Into<String>) -> Value {
    json!({"ok": false, "error": code, "message": message.into(), "data": null})
}

impl Server {
    /// 服务器上的仓库 `path`（可以是裸仓库）。通过中心 `{"op":"main"}` 核对是否已初始化，
    /// 不探测内核私有文件名。
    pub fn open(path: &Path) -> Result<Self> {
        let git = Git::discover(path, false)?;
        let run = Runner::new(&git.common_dir);
        Self::open_with_git(path, git, run)
    }

    /// 同 `open`，用指定的 `Runner` 调 aigit（测试用来指向刚编出来的 `aigit`）。
    pub fn open_with(path: &Path, run: Runner) -> Result<Self> {
        let git = Git::discover(path, false)?;
        Self::open_with_git(path, git, run)
    }

    fn open_with_git(path: &Path, git: Git, run: Runner) -> Result<Self> {
        let server = Self {
            run,
            git,
            stream: Mutex::new(None),
        };
        let said = server.request(&json!({"op": "main"}));
        if said["ok"] != true {
            if said["error"] == "not_initialized" {
                return crate::err(
                    "not_a_center",
                    format!(
                        "{} 还不是 aigit 中心，先在那里运行 aigit init",
                        path.display()
                    ),
                );
            }
            crate::machine::checked(said)?;
        }
        Ok(server)
    }

    /// 经持有的 `aigit request --stream` 向中心发一句请求；流断了自动重开。
    pub fn request(&self, req: &Value) -> Value {
        self.request_checked(req, None)
    }

    /// 统一的流发送与断流重开路径：`FORWARDED` 与 `main_in` 的写操作共用。
    /// 若 `write_conn` 为 `Some`，断流重开后重发前重新核对会话，拒绝旧会话晚到写。
    pub(super) fn request_checked(&self, req: &Value, write_conn: Option<&ConnSession>) -> Value {
        let mut guard = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..2 {
            if attempt > 0
                && let Some(conn) = write_conn
            {
                match self.check_session(conn) {
                    Ok(Some(rejected)) => return rejected,
                    Ok(None) => {}
                    Err(e) => return e.to_json(),
                }
            }
            if guard.is_none() {
                match Stream::open_command(self.run.aigit_command(&["request", "--stream"])) {
                    Ok(s) => *guard = Some(s),
                    Err(e) => return e.to_json(),
                }
            }
            match guard.as_mut().expect("opened").raw_ask(req) {
                Ok(v) => return v,
                Err(StreamBreak::BeforeSend(why)) => {
                    *guard = None;
                    if attempt == 1 {
                        return fail("aigit", why);
                    }
                }
                Err(StreamBreak::AfterSend(why)) => {
                    *guard = None;
                    if attempt == 0 && can_retry_after_send(req) {
                        continue;
                    }
                    return fail("aigit", why);
                }
            }
        }
        fail("aigit", "aigit request --stream 重开后仍中断")
    }

    /// 显式关闭并回收持有的 `aigit request --stream` 子进程（`serve` 退出前调用）。
    pub fn close_stream(&self) {
        *self.stream.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// 当前持有的 `aigit request --stream` 子进程号（供测试核对重开）。
    pub fn stream_pid(&self) -> Option<u32> {
        self.stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(Stream::pid)
    }

    pub fn mailbox(&self) -> Result<MailBox> {
        MailBox::open(&self.git.data_dir)
    }

    /// 服务器唯一请求入口：在连接会话 `conn` 上核对权限并处理请求。
    /// 出了错也给一个回答（`ok` 是 `false`），不断开连接。
    pub fn handle_in_session(&self, conn: &mut ConnSession, req: &Value) -> Value {
        let op = req["op"].as_str().unwrap_or("");
        if !SERVER_OPS.contains(&op) && !FORWARDED.contains(&op) {
            return fail("usage", format!("服务器不认识的请求：{op}"));
        }
        if needs_server_role_check(op) {
            let cfg = match crate::config::Config::load(&self.git) {
                Ok(c) => c,
                Err(e) => return e.to_json(),
            };
            if let Err(e) = crate::role::check(&cfg, crate::role::Need::ServerRpc) {
                return e.to_json();
            }
        }
        if is_write_op(op) {
            match self.check_session(conn) {
                Ok(Some(rejected)) => return rejected,
                Ok(None) => {}
                Err(e) => return e.to_json(),
            }
        }
        let answer = match op {
            "hello" => self.hello(conn, req),
            "client_alarms" => self.report_client_alarms(conn, req),
            "main_in" => match req["commit"].as_str() {
                Some(c) => self.main_in(
                    conn,
                    c,
                    req["machine"].as_str().unwrap_or(&conn.machine),
                    req["base"].as_str(),
                ),
                None => Ok(fail("usage", "main_in 要写 commit")),
            },
            "mail" => self.mail(req),
            "mail_take" => self.mail_take(req),
            "mail_done" => self.mail_done(req),
            _ => {
                let mut forwarded = req.clone();
                if let Some(o) = forwarded.as_object_mut() {
                    o.remove("call");
                    o.remove("session");
                    o.remove("session_machine");
                }
                let write_conn = is_write_op(op).then_some(&*conn);
                Ok(self.request_checked(&forwarded, write_conn))
            }
        };
        answer.unwrap_or_else(|e| e.to_json())
    }

    /// 核对当前连接的会话代数：没带会话、会话记录缺失或低于该机器最新 `hello` 代数一律拒绝。
    pub(super) fn check_session(&self, conn: &ConnSession) -> Result<Option<Value>> {
        let (Some(epoch), false) = (conn.epoch, conn.machine.is_empty()) else {
            return Ok(Some(fail(
                "stale_session",
                "写请求缺少有效会话（请先发 hello 建立会话）",
            )));
        };
        let Some(st) = ServerState::open_readonly(&self.git.data_dir)? else {
            return Ok(Some(fail(
                "stale_session",
                "服务器会话记录不存在，请重新 hello 建立会话",
            )));
        };
        match st.current_session(&conn.machine)? {
            Some(cur) if epoch < cur => {
                let mut v = fail(
                    "stale_session",
                    format!("会话已过期（当前代数 {cur}，收到 {epoch}），旧连接的写请求已拒绝"),
                );
                v["data"] = json!({"session": epoch, "current": cur, "machine": conn.machine});
                Ok(Some(v))
            }
            None => Ok(Some(fail(
                "stale_session",
                "服务器会话记录不存在，请重新 hello 建立会话",
            ))),
            Some(_) => Ok(None),
        }
    }

    pub(super) fn main_commit(&self) -> Result<String> {
        match self.run.rev(MAIN_REF)? {
            Some(m) => Ok(m),
            None => crate::err("no_main", "服务器上还没有主干"),
        }
    }

    fn hello(&self, conn: &mut ConnSession, req: &Value) -> Result<Value> {
        // 内核 `request --stream` 每行经 `CenterSession` 核对配置与主干，这里只读一次即可。
        let info = self.request(&json!({"op": "main"}));
        if info["lands"] == Value::Bool(false) {
            return Ok(fail(
                "lands_here_disabled",
                "服务器仓库设置了 aigit.landHere false，无法推进主干落地，已拒绝同步；请检查服务器 git config aigit.landHere",
            ));
        }
        let main = match info["main"].as_str() {
            Some(m) => m.to_string(),
            None => self.main_commit()?,
        };
        let merge_rules = info["merge_rules"].clone();
        let server_machine = info["machine"].as_str().filter(|s| !s.is_empty());
        let client_machine = req["machine"].as_str().unwrap_or("");
        let client_site = req["site"].as_str().unwrap_or("");
        let mut session = None;
        if !client_machine.is_empty() {
            let st = ServerState::open(&self.git.data_dir)?;
            if let Some(rejected) =
                self.register_client_on_hello(&st, server_machine, client_machine, client_site)?
            {
                return Ok(rejected);
            }
            self.sync_client_apart_alarm(&st, client_machine, client_site, req)?;
            let epoch = st.next_session(client_machine)?;
            conn.machine = client_machine.to_string();
            conn.epoch = Some(epoch);
            session = Some(epoch);
        } else {
            conn.machine.clear();
            conn.epoch = None;
        }
        let mail_box = match MailBox::open_readonly(&self.git.data_dir)? {
            Some(mb) => mb.box_id_opt()?,
            None => None,
        };
        // 服务器现在最后一个事件的序号：本机读到的位置比它还大，就是服务器的事件
        // 从头来过了（重建、从备份恢复），本机从头读。
        let last = info["last_event"].clone();
        Ok(json!({
            "ok": true,
            "protocol": PROTOCOL,
            "ops": supported_ops(),
            "main": main,
            "last_event": last,
            "merge_rules": merge_rules,
            "server_machine": server_machine,
            "mail_box": mail_box,
            "session": session,
        }))
    }

    fn register_client_on_hello(
        &self,
        st: &ServerState,
        server_machine: Option<&str>,
        client_machine: &str,
        client_site: &str,
    ) -> Result<Option<Value>> {
        let short = aigit_plugin_kit::short_id(client_machine);
        if let Some(sm) = server_machine {
            let _ = st.set_meta(crate::server_state::SERVER_MACHINE_META, sm);
        }
        if server_machine == Some(client_machine) {
            let srv_text = format!(
                "机器号 {short} 与服务器中心相同（来自 {client_site}），已拒绝同步；请清理重复仓库的 .git/aigit/ 并重建中心，处理后运行 aigit upstream dismiss duplicate_machine:{client_machine}"
            );
            st.alarm(
                &format!("duplicate_machine:{client_machine}"),
                &srv_text,
                aigit_plugin_kit::now(),
            )?;
            return Ok(Some(fail(
                "duplicate_machine",
                format!(
                    "本机机器号 {short} 与服务器中心相同（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
                     请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
                ),
            )));
        }
        if !client_site.is_empty()
            && let Some(known_site) = st.check_or_record_machine(client_machine, client_site)?
        {
            let srv_text = format!(
                "机器号 {short} 同时出现在 {known_site} 和 {client_site}，已拒绝同步；请清理重复仓库的 .git/aigit/ 并重建中心，处理后运行 aigit upstream dismiss duplicate_machine:{client_machine}"
            );
            st.alarm(
                &format!("duplicate_machine:{client_machine}"),
                &srv_text,
                aigit_plugin_kit::now(),
            )?;
            let mut v = fail(
                "duplicate_machine",
                format!(
                    "机器号 {short} 已被另一个仓库位置（{known_site}）使用，当前位置是 {client_site}：\
                     两台机器不能共用同一个机器号（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
                     请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
                ),
            );
            v["data"] = json!({
                "machine": client_machine,
                "known_site": known_site,
                "site": client_site,
            });
            return Ok(Some(v));
        }
        Ok(None)
    }

    /// 客户端在同步末尾分叉警报集合发生变化时补报状态（受会话代数保护，不递增代数，消除 L3 滞后一轮）。
    fn report_client_alarms(&self, conn: &ConnSession, req: &Value) -> Result<Value> {
        let client_machine = req["machine"].as_str().unwrap_or(&conn.machine);
        if client_machine.is_empty() {
            return Ok(fail("usage", "client_alarms 要写 machine"));
        }
        let client_site = req["site"].as_str().unwrap_or("");
        let st = ServerState::open(&self.git.data_dir)?;
        self.sync_client_apart_alarm(&st, client_machine, client_site, req)?;
        Ok(json!({"ok": true}))
    }

    /// 同步客户端上报的分叉警报状态：
    /// - 客户端上报的分叉写入 `client_apart:<machine>`，绝不覆盖服务器自己查出的 `apart:<machine>`；
    /// - 客户端上报分叉已清（`client_alarms: []`）时一并清除 `client_apart:<machine>` 与
    ///   `apart:<machine>`，不拿客户端未推送的 `local_main` 在服务器上判祖先（F-07 #4）。
    fn sync_client_apart_alarm(
        &self,
        st: &ServerState,
        client_machine: &str,
        client_site: &str,
        req: &Value,
    ) -> Result<()> {
        let Some(arr) = req["client_alarms"].as_array() else {
            return Ok(());
        };
        let active: Vec<&str> = arr
            .iter()
            .filter_map(Value::as_str)
            .filter(|k| crate::alarms::is_divergence(k))
            .collect();
        let client_kind = format!("client_apart:{client_machine}");
        let server_kind = format!("apart:{client_machine}");
        if !active.is_empty() {
            let short = aigit_plugin_kit::short_id(client_machine);
            let where_s = if client_site.is_empty() {
                String::new()
            } else {
                format!("（{client_site}）")
            };
            let text = format!(
                "机器 {short}{where_s} 报告本机主干与服务器分叉（{}）：需在该机器对齐主干并同步",
                active.join("、")
            );
            st.alarm(&client_kind, &text, aigit_plugin_kit::now())?;
        } else {
            st.clear_alarm(&client_kind)?;
            st.clear_alarm(&server_kind)?;
        }
        Ok(())
    }
}
