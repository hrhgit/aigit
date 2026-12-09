//! 服务器那一端做的事：一行请求进来，给一行回答。
//!
//! 服务器上是一个普通的 aigit 中心。`aigit request` 的请求原样转给它；另外
//! 有几个这里自己的操作：`hello`（连上）、`main_in`（并进本机 `main` 分支上的
//! 提交）、`mail` 和 `mail_done`（信箱）。不起任何常驻的东西，`serve` 跟着
//! 连接活着。

use crate::mail::MailBox;
use crate::run::Runner;
use crate::server_state::ServerState;
use crate::{PROTOCOL, Result};
use aigit_plugin_kit::center::{Stream, StreamBreak};
use aigit_plugin_kit::git::{Git, MAIN_REF};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Mutex;

const REWOUND_SEQ: &str = "rewound_seq";
const LAST_MAIN: &str = "last_main";

/// `sync_rewound` 只关心 `main_advanced` 事件，排除其余全部已知高频事件。
const EXCLUDE_NON_MAIN: [&str; 15] = [
    "opened",
    "version",
    "closed",
    "conflict_found",
    "conflict_cleared",
    "enqueued",
    "candidate",
    "waiting",
    "landed",
    "rejected",
    "canceled",
    "noop",
    "reverted",
    "landings_dropped",
    "queue_alarm",
];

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

fn supported_ops() -> Vec<&'static str> {
    SERVER_OPS.into_iter().chain(FORWARDED).collect()
}

/// 会改写服务器状态的操作：旧会话（代数低于该机器最新 `hello`）的这类请求一律拒绝。
pub(crate) fn is_write_op(op: &str) -> bool {
    matches!(
        op,
        "main_in"
            | "mail_take"
            | "mail_done"
            | "publish"
            | "close"
            | "enqueue"
            | "revert"
            | "cancel"
    )
}

pub struct Server {
    pub run: Runner,
    pub git: Git,
    /// 复用同一条 `aigit request --stream` 子进程；流断了自动重开。
    stream: Mutex<Option<Stream>>,
}

fn can_retry_after_send(req: &Value) -> bool {
    let op = req["op"].as_str().unwrap_or("");
    matches!(
        op,
        "main" | "show" | "latest" | "entry" | "events" | "queue" | "changes" | "status"
    ) || req["request_id"].as_str().is_some_and(|s| !s.is_empty())
}

fn fail(code: &str, message: impl Into<String>) -> Value {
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
    /// 写请求在发出后断流且未带 `request_id` 时不盲目重试，只清掉断流供下次重开。
    pub fn request(&self, req: &Value) -> Value {
        self.request_with_session(req, None)
    }

    fn request_with_session(&self, req: &Value, session_req: Option<&Value>) -> Value {
        let mut guard = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..2 {
            if attempt > 0
                && let Some(orig) = session_req
                && is_write_op(orig["op"].as_str().unwrap_or(""))
            {
                match self.check_session(orig) {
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

    /// 处理一个请求。出了错也给一个回答（`ok` 是 `false`），不断开连接。
    pub fn handle(&self, req: &Value) -> Value {
        let op = req["op"].as_str().unwrap_or("");
        if is_write_op(op) {
            match self.check_session(req) {
                Ok(Some(rejected)) => return rejected,
                Ok(None) => {}
                Err(e) => return e.to_json(),
            }
        }
        let answer = match op {
            "hello" => self.hello(req),
            "client_alarms" => self.report_client_alarms(req),
            "main_in" => match req["commit"].as_str() {
                Some(c) => self.main_in(
                    c,
                    req["machine"].as_str().unwrap_or(""),
                    req["base"].as_str(),
                ),
                None => Ok(fail("usage", "main_in 要写 commit")),
            },
            "mail" => self.mail(req),
            "mail_take" => self.mail_take(req),
            "mail_done" => self.mail_done(req),
            op if FORWARDED.contains(&op) => {
                let mut forwarded = req.clone();
                if let Some(o) = forwarded.as_object_mut() {
                    o.remove("call");
                    o.remove("session");
                    o.remove("session_machine");
                }
                Ok(self.request_with_session(&forwarded, Some(req)))
            }
            _ => Ok(fail("usage", format!("服务器不认识的请求：{op}"))),
        };
        answer.unwrap_or_else(|e| e.to_json())
    }

    /// 核对写请求携带的会话代数：若低于该机器最新 `hello` 推进到的代数，拒绝旧连接晚到的写。
    fn check_session(&self, req: &Value) -> Result<Option<Value>> {
        let Some(epoch) = req["session"].as_i64() else {
            return Ok(None);
        };
        let machine = req["session_machine"]
            .as_str()
            .or_else(|| req["machine"].as_str())
            .unwrap_or("");
        if machine.is_empty() {
            return Ok(None);
        }
        let Some(st) = ServerState::open_readonly(&self.git.data_dir)? else {
            return Ok(None);
        };
        if let Some(cur) = st.current_session(machine)?
            && epoch < cur
        {
            let mut v = fail(
                "stale_session",
                format!("会话已过期（当前代数 {cur}，收到 {epoch}），旧连接的写请求已拒绝"),
            );
            v["data"] = json!({"session": epoch, "current": cur, "machine": machine});
            return Ok(Some(v));
        }
        Ok(None)
    }

    fn main_commit(&self) -> Result<String> {
        match self.run.rev(MAIN_REF)? {
            Some(m) => Ok(m),
            None => crate::err("no_main", "服务器上还没有主干"),
        }
    }

    fn hello(&self, req: &Value) -> Result<Value> {
        // 先让中心对齐一次（主干和 main 分支），回答的才是现在的主干、落地开关和合并规则指纹。
        let info = self.request(&json!({"op": "main"}));
        if info["lands"] == Value::Bool(false) {
            return Ok(fail(
                "lands_here_disabled",
                "服务器仓库设置了 aigit.landHere false，无法推进主干落地，已拒绝同步；请检查服务器 git config aigit.landHere",
            ));
        }
        let role_info = crate::role::inspect(&self.git)?;
        if role_info.role == crate::role::Role::Client {
            return Ok(fail(
                "role_conflict",
                "目标仓库配置为客户端角色（含 aigit-upstream.remote 或 role=client），拒绝作为服务器同步",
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
            let short = aigit_plugin_kit::short_id(client_machine);
            let st = ServerState::open(&self.git.data_dir)?;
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
                return Ok(fail(
                    "duplicate_machine",
                    format!(
                        "本机机器号 {short} 与服务器中心相同（疑似拷贝了 .git/aigit/state.db），拒绝同步。\
                         请不要跨机拷贝 .git/aigit/；在重复的仓库删掉 .git/aigit/ 后重新 git clone 并各自运行 aigit init 重建中心"
                    ),
                ));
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
                return Ok(v);
            }
            self.sync_client_apart_alarm(&st, client_machine, client_site, &main, req)?;
            session = Some(st.next_session(client_machine)?);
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

    /// 客户端在同步末尾分叉警报集合发生变化时补报状态（不递增会话代数，消除 L3 滞后一轮）。
    fn report_client_alarms(&self, req: &Value) -> Result<Value> {
        let client_machine = req["machine"].as_str().unwrap_or("");
        if client_machine.is_empty() {
            return Ok(fail("usage", "client_alarms 要写 machine"));
        }
        let client_site = req["site"].as_str().unwrap_or("");
        let main = self.main_commit()?;
        let st = ServerState::open(&self.git.data_dir)?;
        self.sync_client_apart_alarm(&st, client_machine, client_site, &main, req)?;
        Ok(json!({"ok": true}))
    }

    /// 同步客户端在 `hello` 中上报的主干分叉警报状态，并记录或自动清除服务器上的 `apart:<machine>`。
    fn sync_client_apart_alarm(
        &self,
        st: &ServerState,
        client_machine: &str,
        client_site: &str,
        main: &str,
        req: &Value,
    ) -> Result<()> {
        let Some(arr) = req["client_alarms"].as_array() else {
            return Ok(());
        };
        let active: Vec<&str> = arr
            .iter()
            .filter_map(Value::as_str)
            .filter(|k| matches!(*k, "apart" | "rewound" | "main_conflict"))
            .collect();
        let kind = format!("apart:{client_machine}");
        if !active.is_empty() {
            let short = aigit_plugin_kit::short_id(client_machine);
            let where_s = if client_site.is_empty() {
                String::new()
            } else {
                format!("（{client_site}）")
            };
            let text = format!(
                "机器 {short}{where_s} 的主干与服务器分叉（{}）：需在该机器对齐主干并同步",
                active.join("、")
            );
            st.alarm(&kind, &text, aigit_plugin_kit::now())?;
        } else if req["local_main"]
            .as_str()
            .is_some_and(|lm| self.run.is_ancestor(lm, main).unwrap_or(false))
        {
            st.clear_alarm(&kind)?;
        }
        Ok(())
    }

    /// 扫描中心主干改写事件并核对上次记录的 `last_main`，把被 git 退回掉的旧主干 tip 记入 `server.db`。
    fn sync_rewound(&self, main: &str) -> Result<ServerState> {
        let st = ServerState::open(&self.git.data_dir)?;
        let mut tips = vec![];
        if let Some(prev) = st.meta(LAST_MAIN)?
            && prev != main
            && self.run.rev(&prev)?.is_some()
            && !self.run.is_ancestor(&prev, main)?
        {
            tips.push(prev);
        }
        for _ in 0..100 {
            let since = st.seq(REWOUND_SEQ)?;
            let got = self.request(&json!({
                "op": "events",
                "since": since,
                "limit": 1000,
                "exclude": EXCLUDE_NON_MAIN,
            }));
            if got["ok"] != true {
                break;
            }
            let events = got["events"].as_array().cloned().unwrap_or_default();
            let next = got["next"].as_i64().unwrap_or(since);
            for e in &events {
                if e["kind"] == "main_advanced"
                    && e["data"]["rewritten"] == true
                    && let Some(from) = e["data"]["from"].as_str().filter(|s| !s.is_empty())
                {
                    tips.push(from.to_string());
                }
            }
            st.note_rewound(&tips, Some((REWOUND_SEQ, next)))?;
            tips.clear();
            if events.len() < 1000 {
                break;
            }
        }
        if !tips.is_empty() {
            st.note_rewound(&tips, None)?;
        }
        Ok(st)
    }

    /// 检查 `commit` 是否带着服务器曾被 git 退回掉的提交；顺带清理已经回到 `main` 上的记录。
    fn carries_rewound(
        &self,
        st: &ServerState,
        commit: &str,
        main: &str,
    ) -> Result<Option<String>> {
        for tip in st.rewound_tips()? {
            if self.run.rev(&tip)?.is_some() && self.run.is_ancestor(&tip, main)? {
                st.drop_rewound(&tip)?;
                continue;
            }
            if crate::mainline::carries_from(&self.run, commit, &tip, main)? {
                return Ok(Some(tip));
            }
        }
        Ok(None)
    }

    /// 本机 `main` 分支上用 git 做的提交（已经推到服务器上）：并进主干。并的规则是内核的
    /// `advance`（`docs/core/main-branch.md`）：带着本机看到的服务器主干 `base`，服务器主干
    /// 中间被退回过就不收；主干在它的第一父提交线上就直接前进，不然做一个第一父提交是主干的
    /// 合并提交；冲突、带落地说明行时不动。这里只多查一样内核不知道的：带着服务器曾被 git
    /// 退回掉的提交（`rewound_tips`）时不收。
    pub fn main_in(&self, commit: &str, machine: &str, base: Option<&str>) -> Result<Value> {
        let Some(commit) = self.run.rev(commit)? else {
            return Ok(fail("not_found", format!("服务器上找不到提交 {commit}")));
        };
        // 先让中心核对一次主干，确保刚发生的 git 退回已经记成 `main_advanced(rewritten=true)`。
        let info = self.request(&json!({"op": "main"}));
        if info["lands"] == Value::Bool(false) {
            return Ok(fail(
                "lands_here_disabled",
                "服务器仓库设置了 aigit.landHere false，无法推进主干，拒绝并入",
            ));
        }
        let main = self.main_commit()?;
        let st = self.sync_rewound(&main)?;
        if !self.run.is_ancestor(&commit, &main)?
            && let Some(tip) = self.carries_rewound(&st, &commit, &main)?
        {
            return Ok(reject_rewound_main_in(&st, machine, &commit, &tip, &main));
        }
        let author = self
            .run
            .git_ok(&["log", "-1", "--format=%an%x00%ae", &commit])?;
        let (name, email) = author.split_once('\0').unwrap_or(("aigit-upstream", ""));
        let mut req = json!({
            "op": "advance", "commit": commit, "merge": true,
            "message": format!("aigit-upstream: 并入机器 {machine} 的 main 分支上的提交"),
            "who": {"name": name, "email": email},
        });
        if let Some(base) = base {
            req["base"] = json!(base);
        }
        let said = self.request(&req);
        if said["ok"] == true {
            let new = said["main"].as_str().unwrap_or(&main).to_string();
            let _ = st.set_meta(LAST_MAIN, &new);
            if !machine.is_empty() {
                let _ = st.clear_alarm(&format!("apart:{machine}"));
            }
            let _ = self.request(&json!({"op": "main"}));
            let merged = said["advanced"] == true;
            return Ok(json!({"ok": true, "main": new, "merged": merged}));
        }
        Ok(handle_main_in_advance_error(&st, machine, base, said))
    }

    /// 给 `machine` 的、还没回报的信，连同信箱持久标识 `mail_box` 一起返回（只读打开，不建库）。
    fn mail(&self, req: &Value) -> Result<Value> {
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
    fn mail_take(&self, req: &Value) -> Result<Value> {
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

    fn mail_done(&self, req: &Value) -> Result<Value> {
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

    /// 序号 `since` 之后的事件，最多 1000 个。
    pub fn events(&self, since: i64) -> Value {
        self.request(&json!({"op": "events", "since": since, "limit": 1000}))
    }
}

fn reject_rewound_main_in(
    st: &ServerState,
    machine: &str,
    commit: &str,
    tip: &str,
    main: &str,
) -> Value {
    let short = aigit_plugin_kit::short_id;
    if !machine.is_empty() {
        let srv_text = format!(
            "机器 {} 的主干 {} 带着服务器已退回的提交 {}，已拒绝并入：需在该机器运行 aigit upstream reset",
            short(machine),
            short(commit),
            short(tip)
        );
        let _ = st.alarm(
            &format!("apart:{machine}"),
            &srv_text,
            aigit_plugin_kit::now(),
        );
    }
    let text = format!(
        "服务器主干曾从 {} 退回到 {}，本机主干 {} 还带着被退掉的提交，不收。\
         要跟服务器：在本机运行 aigit upstream reset",
        short(tip),
        short(main),
        short(commit)
    );
    let mut v = fail("rewound", text);
    v["data"] = json!({"dropped": tip, "main": main});
    v
}

fn handle_main_in_advance_error(
    st: &ServerState,
    machine: &str,
    base: Option<&str>,
    said: Value,
) -> Value {
    let short = aigit_plugin_kit::short_id;
    let data = &said["data"];
    let err_code = said["error"].as_str().unwrap_or("");
    let text = match err_code {
        "rewound" => format!(
            "本机看到的服务器主干 {} 已经被退回掉了（现在是 {}），不收，免得把退掉的提交送回去。\
             要跟服务器：在本机运行 aigit upstream reset",
            short(base.unwrap_or("")),
            short(data["main"].as_str().unwrap_or(""))
        ),
        "landing_outside" => {
            let marked: Vec<&str> = data["commits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c.as_str().map(short))
                .collect();
            format!(
                "本机 main 分支上的提交 {} 带着落地的说明行（Aigit-Change、Aigit-Version 等），落地只能经服务器的队列，不收。\
                 本机中心自己落了地时先 aigit upstream install，再把本机 main 退到服务器的主干、重新请求落地；\
                 手写的说明行改掉提交说明再提交",
                marked.join("、")
            )
        }
        "conflict" => "本机 main 分支上的提交和服务器的主干冲突，在检出 main 的目录里 git merge refs/aigit/upstream/main、解决后提交，下次同步会接过去".to_string(),
        "main_moved" => return fail("busy", "主干一直在动，下次再并"),
        _ => return said,
    };
    if !machine.is_empty() && matches!(err_code, "rewound" | "landing_outside" | "conflict") {
        let srv_text = format!(
            "机器 {} 并入主干失败（{err_code}）：需在该机器处理主干分叉后重同步",
            short(machine)
        );
        let _ = st.alarm(
            &format!("apart:{machine}"),
            &srv_text,
            aigit_plugin_kit::now(),
        );
    }
    let mut v = fail(err_code, text);
    v["data"] = data.clone();
    v
}
