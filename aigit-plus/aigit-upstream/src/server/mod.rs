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

use crate::config::Config;
use crate::mail::MailBox;
use crate::run::Runner;
use crate::server_state::ServerState;
use crate::{PROTOCOL, Result};
use aigit_plugin_kit::center::{Stream, StreamBreak};
use aigit_plugin_kit::fsutil::{FileLock, lock_exclusive, try_lock_exclusive};
use aigit_plugin_kit::git::{ConfigWatch, Git, MAIN_REF};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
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
#[derive(Debug, Default)]
pub struct ConnSession {
    pub machine: String,
    pub epoch: Option<i64>,
    /// 本连接持有的机器会话独占锁（`<data_dir>/upstream/sessions/<machine>.lock`），
    /// 随连接断开自动释放，用于抓住同主机名、同路径拷贝同时开着两个会话的情形。
    session_lock: Option<FileLock>,
}

impl Clone for ConnSession {
    /// 克隆只读会话快照（仅复制 `machine`/`epoch`，不转移连接锁），供模拟测试重放迟到写。
    fn clone(&self) -> Self {
        Self {
            machine: self.machine.clone(),
            epoch: self.epoch,
            session_lock: None,
        }
    }
}

impl ConnSession {
    /// 断开连接时释放会话排他锁，保留 `(machine, epoch)` 供模拟测试投递晚到包。
    pub fn disconnect(&mut self) {
        self.session_lock = None;
    }
}

fn safe_machine_file_stem(machine_id: &str) -> String {
    machine_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn session_lock_path(data_dir: &Path, machine_id: &str) -> PathBuf {
    data_dir
        .join("upstream")
        .join("sessions")
        .join(format!("{}.lock", safe_machine_file_stem(machine_id)))
}

/// 每台机器一把跨进程阻塞写锁：把该机器的写操作（从会话检查到写完）和 `hello` 换会话串行化。
fn write_lock_path(data_dir: &Path, machine_id: &str) -> PathBuf {
    data_dir
        .join("upstream")
        .join("sessions")
        .join(format!("{}.write.lock", safe_machine_file_stem(machine_id)))
}

pub struct Server {
    pub run: Runner,
    pub git: Git,
    /// 复用同一条 `aigit request --stream` 子进程；流断了自动重开。
    stream: Mutex<Option<Stream>>,
    /// 配置文件戳未变时复用上次读到的 `Config`，不起 `git config`。
    config_watch: Mutex<ConfigWatch<Config>>,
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
        let config_watch = Mutex::new(ConfigWatch::new(&git.common_dir));
        let server = Self {
            run,
            git,
            stream: Mutex::new(None),
            config_watch,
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

    fn check_server_role(&self) -> Result<()> {
        let mut watch = self.config_watch.lock().unwrap_or_else(|e| e.into_inner());
        let cfg = watch.get_or_load(|| Config::load(&self.git))?;
        crate::role::check(cfg, crate::role::Need::ServerRpc)
    }

    /// 服务器唯一请求入口：在连接会话 `conn` 上核对权限并处理请求。
    /// 出了错也给一个回答（`ok` 是 `false`），不断开连接。
    pub fn handle_in_session(&self, conn: &mut ConnSession, req: &Value) -> Value {
        let op = req["op"].as_str().unwrap_or("");
        if !SERVER_OPS.contains(&op) && !FORWARDED.contains(&op) {
            return fail("usage", format!("服务器不认识的请求：{op}"));
        }
        if needs_server_role_check(op)
            && let Err(e) = self.check_server_role()
        {
            return e.to_json();
        }
        let _write_lock = if is_write_op(op) {
            if conn.epoch.is_none() || conn.machine.is_empty() {
                return fail(
                    "stale_session",
                    "写请求缺少有效会话（请先发 hello 建立会话）",
                );
            }
            let lock = match lock_exclusive(&write_lock_path(&self.git.data_dir, &conn.machine)) {
                Ok(lock) => lock,
                Err(e) => return crate::Error::from(e).to_json(),
            };
            match self.check_session(conn) {
                Ok(Some(rejected)) => return rejected,
                Ok(None) => {}
                Err(e) => return e.to_json(),
            }
            Some(lock)
        } else {
            None
        };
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
            "mail" => self.mail(conn, req),
            "mail_take" => self.mail_take(conn, req),
            "mail_done" => self.mail_done(conn, req),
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
        let has_daemon = req["daemon"].as_bool().unwrap_or(true);
        let req_instance = req["instance"].as_str().unwrap_or("").trim();
        let mut session = None;
        if !client_machine.is_empty() {
            let st = ServerState::open(&self.git.data_dir)?;
            let new_lock = match self.register_client_on_hello(
                conn,
                &st,
                server_machine,
                client_machine,
                client_site,
                has_daemon,
                req_instance,
            )? {
                Ok(lock) => lock,
                Err(rejected) => return Ok(rejected),
            };
            let _write_lock = lock_exclusive(&write_lock_path(&self.git.data_dir, client_machine))?;
            self.sync_client_apart_alarm(&st, client_machine, client_site, req)?;
            let epoch = st.next_session(client_machine, req_instance)?;
            if conn.machine != client_machine {
                conn.session_lock = None;
            }
            if let Some(lock) = new_lock {
                conn.session_lock = Some(lock);
            }
            conn.machine = client_machine.to_string();
            conn.epoch = Some(epoch);
            session = Some(epoch);
        } else {
            conn.machine.clear();
            conn.epoch = None;
            conn.session_lock = None;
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

    #[allow(clippy::too_many_arguments)]
    fn register_client_on_hello(
        &self,
        conn: &ConnSession,
        st: &ServerState,
        server_machine: Option<&str>,
        client_machine: &str,
        client_site: &str,
        has_daemon: bool,
        req_instance: &str,
    ) -> Result<std::result::Result<Option<FileLock>, Value>> {
        let short = aigit_plugin_kit::short_id(client_machine);
        if server_machine == Some(client_machine) {
            let srv_text = format!(
                "机器号 {short} 与服务器中心相同（来自 {client_site}），已拒绝同步；请清理重复仓库的 .git/aigit/ 并重建中心，处理后运行 aigit upstream dismiss duplicate_machine:{client_machine}"
            );
            st.alarm(
                &format!("duplicate_machine:{client_machine}"),
                &srv_text,
                aigit_plugin_kit::now(),
            )?;
            return Ok(Err(fail(
                "duplicate_machine",
                format!(
                    "本机机器号 {short} 与服务器中心相同（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
                     请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
                ),
            )));
        }
        // 并发双会话检测：同一机器号同时开着两个不同实例的活跃会话时，即使主机名和路径相同也判重号。
        let acquired_lock = match self.acquire_or_check_session_lock(
            conn,
            st,
            client_machine,
            client_site,
            req_instance,
        )? {
            Ok(lock) => lock,
            Err(rejected) => return Ok(Err(rejected)),
        };
        if !client_site.is_empty()
            && let Some(known_site) =
                st.check_or_record_machine(client_machine, client_site, has_daemon)?
        {
            let srv_text = format!(
                "机器号 {short} 在 {known_site} 和 {client_site} 之间来回切换，已拒绝同步；请清理重复仓库的 .git/aigit/ 并重建中心，处理后运行 aigit upstream dismiss duplicate_machine:{client_machine}"
            );
            st.alarm(
                &format!("duplicate_machine:{client_machine}"),
                &srv_text,
                aigit_plugin_kit::now(),
            )?;
            let mut v = fail(
                "duplicate_machine",
                format!(
                    "机器号 {short} 在两个仓库位置（{known_site} 与 {client_site}）之间来回切换：\
                     两台机器不能共用同一个机器号（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
                     请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
                ),
            );
            v["data"] = json!({
                "machine": client_machine,
                "known_site": known_site,
                "site": client_site,
            });
            return Ok(Err(v));
        }
        Ok(Ok(acquired_lock))
    }

    fn acquire_or_check_session_lock(
        &self,
        conn: &ConnSession,
        st: &ServerState,
        client_machine: &str,
        client_site: &str,
        req_instance: &str,
    ) -> Result<std::result::Result<Option<FileLock>, Value>> {
        if conn.machine == client_machine && conn.session_lock.is_some() {
            return Ok(Ok(None));
        }
        let lock_path = session_lock_path(&self.git.data_dir, client_machine);
        if let Some(lock) = try_lock_exclusive(&lock_path)? {
            return Ok(Ok(Some(lock)));
        }
        for _ in 0..3 {
            let holder = st.current_session_instance(client_machine)?;
            let holder_str = holder.as_deref().unwrap_or("");
            let same_owner = holder.is_some() && holder_str == req_instance;
            let legacy_both_empty = holder.is_none() && req_instance.is_empty();
            if same_owner || legacy_both_empty {
                return Ok(Ok(None));
            }
            // 短等正在收尾退出的旧 `serve` 放锁（如 ssh 刚断），避免刚断开重连被误判并发双会话。
            std::thread::sleep(std::time::Duration::from_millis(30));
            if let Some(lock) = try_lock_exclusive(&lock_path)? {
                return Ok(Ok(Some(lock)));
            }
        }
        let short = aigit_plugin_kit::short_id(client_machine);
        let srv_text = format!(
            "机器号 {short} 同时开着两个活跃会话（来自 {client_site}），疑似拷贝了 .git/aigit/，已拒绝同步；请清理重复仓库的 .git/aigit/ 并重建中心，处理后运行 aigit upstream dismiss duplicate_machine:{client_machine}"
        );
        st.alarm(
            &format!("duplicate_machine:{client_machine}"),
            &srv_text,
            aigit_plugin_kit::now(),
        )?;
        let mut v = fail(
            "duplicate_machine",
            format!(
                "机器号 {short} 已有另一个活跃会话连着服务器（来自 {client_site}）：\
                 同一个机器号不能同时开两个会话（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
                 请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
            ),
        );
        v["data"] = json!({
            "machine": client_machine,
            "site": client_site,
            "reason": "concurrent_session",
        });
        Ok(Err(v))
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
