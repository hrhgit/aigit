//! 服务器那一端做的事：一行请求进来，给一行回答。
//!
//! 服务器上是一个普通的 aigit 中心。`aigit request` 的请求原样转给它；另外
//! 有七个服务器自己的操作：`info`（只读查服务器事实）、`hello`（连上建会话）、
//! `client_alarms`（客户端补报分叉警报）、`main_in`（并进本机 `main` 分支上的提交）、
//! `mail`、`mail_take` 和 `mail_done`（信箱）。不起任何常驻的东西，`serve` 跟着连接活着。
//!
//! 会话把关与角色把关只在服务器入口（[`Server::handle_in_session`]）做一处，
//! 所有支持清单、路由、会话检查与每机写锁均由 [`OPS`] 一张表算出。

mod mail;
mod main_in;
mod ops;
mod session;

pub use ops::{OPS, OpRoute, OpSession, OpSpec};
pub use session::ConnSession;

use crate::config::Config;
use crate::mail::MailBox;
use crate::run::Runner;
use crate::server_state::ServerState;
use crate::{PROTOCOL, Result};
use aigit_plugin_kit::center::{Stream, StreamBreak};
use aigit_plugin_kit::fsutil::lock_exclusive;
use aigit_plugin_kit::git::{ConfigWatch, Git};
use serde_json::{Value, json};
use session::write_lock_path;
use std::path::Path;
use std::sync::Mutex;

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

    /// 服务器唯一请求入口：查操作表、过角色把关，再按表的会话类持锁核对会话并分派。
    /// 出了错也给一个回答（`ok` 是 `false`），不断开连接。
    pub fn handle_in_session(&self, conn: &mut ConnSession, req: &Value) -> Value {
        let op = req["op"].as_str().unwrap_or("");
        let Some(spec) = ops::lookup(op) else {
            return fail("usage", format!("服务器不认识的请求：{op}"));
        };
        if let Err(e) = self.check_server_role() {
            return e.to_json();
        }
        let needs_session = spec.requires_session();
        let _write_lock = if needs_session {
            if !conn.has_session() {
                return fail("stale_session", "请求缺少有效会话（请先发 hello 建立会话）");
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
            if let Some(asked) = req.get("machine").and_then(Value::as_str)
                && asked != conn.machine
            {
                return fail(
                    "machine_mismatch",
                    format!(
                        "请求里的机器号 {asked} 与当前会话的机器号 {} 不一致",
                        conn.machine
                    ),
                );
            }
            Some(lock)
        } else {
            None
        };
        let answer = match spec.route {
            OpRoute::Server => match spec.name {
                "info" => self.info(),
                "hello" => self.hello(conn, req),
                "client_alarms" => self.report_client_alarms(conn, req),
                "main_in" => match req["commit"].as_str() {
                    Some(c) => self.main_in(conn, c, &conn.machine, req["base"].as_str()),
                    None => Ok(fail("usage", "main_in 要写 commit")),
                },
                "mail" => self.mail(conn, req),
                "mail_take" => self.mail_take(conn, req),
                "mail_done" => self.mail_done(conn, req),
                other => Ok(fail("usage", format!("服务器不认识的请求：{other}"))),
            },
            OpRoute::Forward => {
                let mut forwarded = req.clone();
                if let Some(o) = forwarded.as_object_mut() {
                    o.remove("call");
                    o.remove("session");
                    o.remove("session_machine");
                }
                let write_conn = needs_session.then_some(&*conn);
                Ok(self.request_checked(&forwarded, write_conn))
            }
        };
        answer.unwrap_or_else(|e| e.to_json())
    }

    /// 读取服务器中心只读事实（`info` 与 `hello` 共用）：
    /// `op:"main"` 回答不是 `ok` 时直接回 `aigit` 码，不再退回 `git rev-parse`。
    fn read_server_facts(&self) -> Result<std::result::Result<Value, Value>> {
        // 内核 `request --stream` 每行经 `CenterSession` 核对配置与主干，这里只读一次即可。
        let info = self.request(&json!({"op": "main"}));
        if info["ok"] != true {
            let msg = info["message"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("读取服务器主干信息失败");
            return Ok(Err(fail("aigit", msg)));
        }
        let Some(main) = info["main"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(Err(fail("aigit", "服务器 op:main 回答缺少 main")));
        };
        let merge_rules = info["merge_rules"].clone();
        let server_machine = info["machine"].as_str().filter(|s| !s.is_empty());
        let last_event = info["last_event"].clone();
        let lands = info["lands"].clone();
        let mail_box = match MailBox::open_readonly(&self.git.data_dir)? {
            Some(mb) => mb.box_id_opt()?,
            None => None,
        };
        Ok(Ok(json!({
            "ok": true,
            "protocol": PROTOCOL,
            "ops": ops::supported_ops(),
            "main": main,
            "last_event": last_event,
            "merge_rules": merge_rules,
            "lands": lands,
            "server_machine": server_machine,
            "mail_box": mail_box,
        })))
    }

    /// 不要会话的只读操作：返回服务器事实（协议、机器号、主干、事件尾号、合并规则、落地开关、信箱与支持清单）。
    fn info(&self) -> Result<Value> {
        match self.read_server_facts()? {
            Ok(facts) => Ok(facts),
            Err(reply) => Ok(reply),
        }
    }

    fn hello(&self, conn: &mut ConnSession, req: &Value) -> Result<Value> {
        if crate::compat::is_legacy_empty_machine_hello(req) {
            return self.info();
        }
        let Some(client_machine) = req["machine"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(fail("usage", "hello 要写非空 machine"));
        };
        let mut facts = match self.read_server_facts()? {
            Ok(facts) => facts,
            Err(reply) => return Ok(reply),
        };
        let server_machine = facts["server_machine"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from);
        let client_site = req["site"].as_str().unwrap_or("");
        let has_daemon = req["daemon"].as_bool().unwrap_or(true);
        let req_instance = req["instance"].as_str().unwrap_or("").trim();
        let st = ServerState::open(&self.git.data_dir)?;
        let new_lock = match self.register_client_on_hello(
            conn,
            &st,
            server_machine.as_deref(),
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
        let mail_box = facts["mail_box"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from);
        conn.on_hello(
            client_machine,
            epoch,
            new_lock,
            mail_box,
            req["since"].as_i64(),
            facts["last_event"].as_i64(),
        );
        facts["session"] = json!(epoch);
        Ok(facts)
    }

    /// 客户端在同步末尾分叉警报集合发生变化时补报状态（只认会话机器 `conn.machine`）。
    fn report_client_alarms(&self, conn: &ConnSession, req: &Value) -> Result<Value> {
        let client_site = req["site"].as_str().unwrap_or("");
        let st = ServerState::open(&self.git.data_dir)?;
        self.sync_client_apart_alarm(&st, &conn.machine, client_site, req)?;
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
