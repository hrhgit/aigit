//! 一台机器的本机这一边：一次同步（`pass`）往上送、往下拿各一遍。
//!
//! 一次同步只用到 `Link`，不管它是真的进程还是测试里的假网络。中途断了就
//! 报错返回；做到哪一步都记在 `upstream/state.db` 里，下一次接着做。

use crate::link::{Link, answer};
use crate::local::State;
use crate::run::Runner;
use crate::{PROTOCOL, Result, down, up};
use aigit_plugin_kit::center::{Stream, StreamBreak};
use aigit_plugin_kit::fsutil::{FileLock, lock_exclusive, try_lock_exclusive};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::path::Path;
use std::sync::Mutex;

/// 本机中心那一边要的东西。
pub struct Machine {
    pub git: Git,
    pub run: Runner,
    pub state: State,
    /// 本次同步时服务器的主干（`hello` 的回答）。
    pub server_main: Option<String>,
    /// 当前服务器信箱的持久标识（`hello` 或 `mail` 的回答）。
    pub mail_box: Option<String>,
    /// 服务器在 `hello` 中声明支持的操作清单（`None` 表示尚未 `hello`，`Some([])` 表示旧服）。
    pub server_ops: Option<Vec<String>>,
    /// 本机同步见过或处理过的最大信件编号（供常驻服务过滤本轮已收到的信箱推送）。
    pub seen_mail_id: i64,
    /// 常驻服务自身持有的会话实例标识（仅在 `_daemon` 内设置；前台按需同步时为 `None`）。
    pub daemon_instance: Option<String>,
    /// 单轮 `pass` 内已现取的本机机器号（`pass` 结束即清，绝不跨轮复用旧缓存）。
    pass_machine_id: Mutex<Option<String>>,
    /// 一轮同步内复用的本机 `aigit request --stream` 长流；每轮 `pass` 结束自动关闭。
    local_stream: Mutex<Option<Stream>>,
}

/// 一次同步做了什么，给人看、测试量。
#[derive(Debug, Default, Clone)]
pub struct Report {
    pub sent_versions: usize,
    pub closed: usize,
    pub enqueued: usize,
    pub results: usize,
    pub imported: usize,
    pub main_moved: bool,
    pub mail: usize,
    pub calls: usize,
    /// 本次同步发现本机机器号变化，常驻服务应重连长连接。
    pub reconnect: bool,
}

impl Report {
    pub fn to_json(&self) -> Value {
        json!({
            "sent_versions": self.sent_versions, "closed": self.closed, "enqueued": self.enqueued,
            "results": self.results, "imported": self.imported, "main_moved": self.main_moved,
            "mail": self.mail,
        })
    }
}

pub const MACHINE_KEY: &str = "machine";
pub const LOCAL_SEQ: &str = "local_seq";
pub const SERVER_SEQ: &str = "server_seq";
pub const MERGE_RULES_KEY: &str = "merge_rules";
pub const UPSTREAM_MERGE_RULES_KEY: &str = "upstream_merge_rules";

/// 串行化本机同步、重置与取消确认的文件锁（`upstream/pass.lock`，走 kit `FileLock`）。
/// 锁顺序统一为：`pass.lock` -> `upstream/state.db`（短事务）-> 本机中心 CLI / 网络 RPC。
/// `pre-land` 绝不阻塞等 `pass.lock`，只用 [`try_acquire_pass_lock`]，消除 AB-BA 死锁（S3）。
pub(crate) fn acquire_pass_lock(data_dir: &Path) -> Result<FileLock> {
    Ok(lock_exclusive(
        &data_dir.join("upstream").join("pass.lock"),
    )?)
}

/// 非阻塞尝试拿 `pass.lock`：已被同步进程持有时立刻返回 `Ok(None)`（S3）。
pub(crate) fn try_acquire_pass_lock(data_dir: &Path) -> Result<Option<FileLock>> {
    Ok(try_lock_exclusive(
        &data_dir.join("upstream").join("pass.lock"),
    )?)
}

impl Machine {
    pub fn open(start: &Path) -> Result<Self> {
        let git = Git::discover(start, false)?;
        Self::from_git(git)
    }

    pub fn from_git(git: Git) -> Result<Self> {
        let state = State::open(&git.data_dir)?;
        Ok(Self {
            run: Runner::new(&git.common_dir),
            git,
            state,
            server_main: None,
            mail_box: None,
            server_ops: None,
            seen_mail_id: 0,
            daemon_instance: None,
            pass_machine_id: Mutex::new(None),
            local_stream: Mutex::new(None),
        })
    }

    /// 服务器是否支持某项操作：以 `hello` 回答的 `ops` 清单为准；
    /// 尚未经历 `hello` 时默认按当前协议视为支持，经历过 `hello` 但旧服未带 `ops` 时返回 `false`。
    pub fn supports_op(&self, op: &str) -> bool {
        match self.server_ops.as_deref() {
            None => true,
            Some(ops) => ops.iter().any(|x| x == op),
        }
    }

    /// 本机中心的机器号：每次从本机中心 `{"op":"main"}` 现取（单轮 `pass` 内复用本轮刚取的值，
    /// 不读 `state.db` 旧缓存；`state.db` 里的 `machine` 仅用于 `refresh_local` 发现换号）。
    pub fn machine_id(&self) -> Result<Option<String>> {
        if let Some(id) = self
            .pass_machine_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Ok(Some(id));
        }
        let info = self.local_raw(&json!({"op": "main"}));
        Ok(info["machine"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from))
    }

    /// 经复用的本机 `aigit request --stream` 发一句请求（断流时自动重开，与服务器侧规则一致）。
    pub fn local_raw(&self, req: &Value) -> Value {
        let mut guard = self.local_stream.lock().unwrap_or_else(|e| e.into_inner());
        for attempt in 0..2 {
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
                        return json!({"ok": false, "error": "aigit", "message": why, "data": null});
                    }
                }
                Err(StreamBreak::AfterSend(why)) => {
                    *guard = None;
                    if attempt == 0 && can_retry_local(req) {
                        continue;
                    }
                    return json!({"ok": false, "error": "aigit", "message": why, "data": null});
                }
            }
        }
        json!({"ok": false, "error": "aigit", "message": "本机 aigit request --stream 重开后仍中断", "data": null})
    }

    /// 关闭并回收持有的本机 `aigit request --stream` 子进程。
    pub fn close_local_stream(&self) {
        *self.local_stream.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// 本机中心的一个请求；失败时报错，错误码照中心的。
    pub fn local(&self, req: Value) -> Result<Value> {
        checked(self.local_raw(&req))
    }

    /// 一次同步：连上、往上送、往下拿。一轮同步内共用一条本机 `aigit request --stream`，结束自动关闭。
    pub fn pass(&mut self, link: &mut dyn Link) -> Result<Report> {
        let cfg = crate::config::Config::load(&self.git)?;
        self.pass_with_config(link, &cfg)
    }

    /// 同 [`pass`](Self::pass)，复用调用方已读好的单次配置快照，本轮不再起 `git config`。
    pub fn pass_with_config(
        &mut self,
        link: &mut dyn Link,
        cfg: &crate::config::Config,
    ) -> Result<Report> {
        *self
            .pass_machine_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        let res = self.pass_inner(link, cfg);
        *self
            .pass_machine_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        self.close_local_stream();
        res
    }

    fn pass_inner(&mut self, link: &mut dyn Link, cfg: &crate::config::Config) -> Result<Report> {
        // 一次只有一个同步在做（本机服务和前台的 `aigit upstream` 可能同时来）。
        let _lock = acquire_pass_lock(&self.git.data_dir)?;
        // 只看本机的配置，断网时也看。
        self.check_installed_with(cfg)?;
        let mut report = Report::default();
        // 发 `hello` 前先核对本机中心当前的机器号（M14）：变了就更新上次所见、作废旧缓存并提示重连。
        let local_info = self.local_raw(&json!({"op": "main"}));
        let (id, local_changed) = crate::identity::refresh_local(self, &local_info)?;
        *self
            .pass_machine_id
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (!id.is_empty()).then(|| id.clone());
        report.reconnect = local_changed;
        let first_sync = self.state.meta(SERVER_SEQ)?.is_none();
        let since = self.state.seq(SERVER_SEQ)?;
        // 新机首次同步传 `since: null`，让服务端从当前尾号起监听，不把全量历史事件推下来。
        let hello_since = if first_sync {
            Value::Null
        } else {
            json!(since)
        };
        let site = crate::identity::client_site(&self.git);
        let mut client_alarms = apart_alarms(&self.state)?;
        client_alarms.sort();
        let hello = self.handshake(link, &id, hello_since, &site, &local_info, &client_alarms)?;
        self.server_ops = Some(
            hello["ops"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(String::from))
                .collect(),
        );
        let _server_reset = crate::identity::verify_server(self, &id, &hello)?;
        self.server_main = hello["main"].as_str().map(String::from);
        self.check_merge_rules(&hello, &local_info)?;
        // 推下来的只当成“该去看看了”；版本、关闭与排队请求直接比对两边内核，事件序号只留作等待书签。
        link.pushes();
        up::main(self, link)?;
        let local_queue = up::read_local_queue(self, &id)?;
        let mut local_open = crate::batch::local_open(self)?;
        let server_open = crate::batch::server_open(link)?;
        let follow_closes = up::sync_versions(
            self,
            link,
            &local_open,
            &server_open,
            &local_queue.waiting,
            &mut report,
        )?;
        up::reconcile_requests(self, link, &id, &local_queue, &mut report)?;
        crate::dismiss::clear_reverted_cancel_late(self)?;
        if report.main_moved {
            local_open = crate::batch::local_open(self)?;
        }
        up::sync_closes(
            self,
            link,
            &local_open,
            &server_open,
            &follow_closes,
            &mut report,
        )?;
        report.imported += down::sync_remote(self, link, &local_open, &server_open)?;
        if let Some(last) = hello["last_event"].as_i64() {
            self.state.set_meta(SERVER_SEQ, &last.max(0).to_string())?;
        }
        report.mail += down::mail(self, link)?;
        self.sync_changed_apart_alarms(link, &id, &site, &client_alarms)?;
        for kind in crate::alarms::client_auto_clear_on_sync_success() {
            self.state.clear_alarm(kind)?;
        }
        self.state
            .set_meta("last_ok", &aigit_plugin_kit::now().to_string())?;
        Ok(report)
    }

    /// 供 `pre-land(stage="cancel")` 复用的轻量 `hello` 握手：共用同一协议与同号校验，
    /// 并核对服务器机器号未变（变化时返回独立错误码 `"server_changed"`，绝不伪装成 `"offline"`）。
    pub(crate) fn handshake_for_cancel(&self, link: &mut dyn Link, id: &str) -> Result<Value> {
        let site = crate::identity::client_site(&self.git);
        let hello = self.send_hello(
            link,
            json!({
                "op": "hello",
                "machine": id,
                "since": Value::Null,
                "site": site,
            }),
            false,
        )?;
        let cached_srv = self
            .state
            .meta(crate::identity::SERVER_MACHINE_KEY)?
            .filter(|s| !s.is_empty());
        let live_srv = hello["server_machine"].as_str().filter(|s| !s.is_empty());
        if let (Some(old), Some(new)) = (cached_srv.as_deref(), live_srv)
            && old != new
        {
            return crate::err(
                "server_changed",
                "上游服务器标识已变化，无法确认取消，请先同步",
            );
        }
        Ok(hello)
    }

    fn handshake(
        &self,
        link: &mut dyn Link,
        id: &str,
        hello_since: Value,
        site: &str,
        local_info: &Value,
        client_alarms: &[String],
    ) -> Result<Value> {
        self.send_hello(
            link,
            json!({
                "op": "hello",
                "machine": id,
                "since": hello_since,
                "site": site,
                "local_main": local_info["main"],
                "client_alarms": client_alarms,
            }),
            true,
        )
    }

    fn send_hello(
        &self,
        link: &mut dyn Link,
        mut req: Value,
        record_alarms: bool,
    ) -> Result<Value> {
        let (has_daemon, instance) =
            crate::daemon::client_hello_identity(&self.git, self.daemon_instance.as_deref())?;
        if let Some(obj) = req.as_object_mut() {
            obj.insert("daemon".into(), json!(has_daemon));
            obj.insert("instance".into(), json!(instance));
        }
        let hello = link.call(req)?;
        if hello["ok"] != true && hello["error"] == "duplicate_machine" {
            let msg = hello["message"]
                .as_str()
                .unwrap_or("两台机器共用了同一个机器号，拒绝同步");
            if record_alarms {
                self.state
                    .alarm("duplicate_machine", msg, aigit_plugin_kit::now())?;
            }
            return crate::err("duplicate_machine", msg);
        }
        let hello = checked(hello)?;
        if hello["protocol"].as_i64() != Some(PROTOCOL) {
            let text = format!(
                "服务器的协议版本是 {}，这里是 {PROTOCOL}",
                hello["protocol"]
            );
            if record_alarms {
                self.state
                    .alarm("protocol", &text, aigit_plugin_kit::now())?;
            }
            return crate::err("protocol", text);
        }
        if record_alarms {
            self.state.clear_alarm("protocol")?;
        }
        Ok(hello)
    }

    /// 若本轮同步中分叉警报集合相对 `hello` 时有变化，末尾补报一次消除服务器 `apart:<id>` 滞后一轮（L3）。
    fn sync_changed_apart_alarms(
        &self,
        link: &mut dyn Link,
        id: &str,
        site: &str,
        before: &[String],
    ) -> Result<()> {
        let mut after = apart_alarms(&self.state)?;
        after.sort();
        if !id.is_empty() && after != before {
            let local_main = self.run.rev(aigit_plugin_kit::git::MAIN_REF)?;
            let _ = link.call(json!({
                "op": "client_alarms",
                "machine": id,
                "site": site,
                "local_main": local_main,
                "client_alarms": after,
            }));
        }
        Ok(())
    }
}

impl Machine {
    /// 比对本机和服务器的合并规则指纹（`merge.*` 配置和 `info/attributes`）：不一致记警报。
    fn check_merge_rules(&self, hello: &Value, local_info: &Value) -> Result<()> {
        let server = hello["merge_rules"].as_str().filter(|s| !s.is_empty());
        let local = local_info["merge_rules"].as_str().filter(|s| !s.is_empty());
        if let Some(s) = server {
            self.state.set_meta(UPSTREAM_MERGE_RULES_KEY, s)?;
        }
        if let Some(l) = local {
            self.state.set_meta(MERGE_RULES_KEY, l)?;
        }
        match compare_merge_rules(local, server) {
            MergeRulesCheck::Unknown => Ok(()),
            MergeRulesCheck::Matched => self.state.clear_alarm("merge_rules_mismatch"),
            MergeRulesCheck::Mismatch(text) => {
                self.state
                    .alarm("merge_rules_mismatch", &text, aigit_plugin_kit::now())
            }
        }
    }

    /// 配了上游，本机不落地由内核 `aigit.landHere false` 兜底，转发、事件与状态靠
    /// `aigit.preLand`/`aigit.onEvent`/`aigit.status` 登记：缺任一项就记 `not_installed`（断网也查）。
    /// 非客户端角色或未配 `remote` 时绝不执行（防止污染服务器仓，S13）。
    pub fn check_installed(&self) -> Result<()> {
        let cfg = crate::config::Config::load(&self.git)?;
        self.check_installed_with(&cfg)
    }

    /// 同 [`check_installed`](Self::check_installed)，直接复用单次读出的配置快照。
    pub fn check_installed_with(&self, cfg: &crate::config::Config) -> Result<()> {
        if cfg.role.role != crate::role::Role::Client || cfg.remote.is_none() {
            return Ok(());
        }
        let mut lands_here_disabled = !cfg.lands_here;
        if !cfg.land_here_set && crate::compat::ensure_land_here_compat(&self.git, cfg)? {
            lands_here_disabled = true;
        }
        if lands_here_disabled && cfg.has_pre_land && cfg.has_on_event && cfg.has_status {
            return self.state.clear_alarm("not_installed");
        }
        let mut missing = vec![];
        if !lands_here_disabled {
            missing.push("aigit.landHere false");
        }
        if !cfg.has_pre_land {
            missing.push("aigit.preLand");
        }
        if !cfg.has_on_event {
            missing.push("aigit.onEvent");
        }
        if !cfg.has_status {
            missing.push("aigit.status");
        }
        let text = format!(
            "配了 aigit-upstream.remote，但客户端未装全（缺少 {}）：运行 aigit upstream install",
            missing.join("、")
        );
        self.state
            .alarm("not_installed", &text, aigit_plugin_kit::now())
    }
}

fn apart_alarms(state: &State) -> Result<Vec<String>> {
    Ok(state
        .alarms()?
        .into_iter()
        .map(|(k, _, _)| k)
        .filter(|k| crate::alarms::is_divergence(k))
        .collect())
}

/// 合并规则指纹比对结果（同步与只读 `status` 共用这一个判定函数）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeRulesCheck {
    /// 缺少本机或服务器任一方指纹，暂无法比对。
    Unknown,
    /// 两边指纹一致。
    Matched,
    /// 两边指纹不一致，附统一报警说明。
    Mismatch(String),
}

/// 统一的合并规则指纹比对（纯函数，不写库）：`Machine::check_merge_rules` 与 `status` 共用。
pub fn compare_merge_rules(local: Option<&str>, server: Option<&str>) -> MergeRulesCheck {
    let local = local.filter(|s| !s.is_empty());
    let server = server.filter(|s| !s.is_empty());
    match (local, server) {
        (Some(l), Some(s)) if l == s => MergeRulesCheck::Matched,
        (Some(l), Some(s)) => MergeRulesCheck::Mismatch(merge_rules_mismatch_text(l, s)),
        _ => MergeRulesCheck::Unknown,
    }
}

/// 回答是 `ok` 就给它，不然变成错误（错误码原样透传，缺码时兜底成 `"server"`）。
pub fn checked(v: Value) -> Result<Value> {
    match answer(&v) {
        Ok(_) => Ok(v),
        Err((code, msg)) => {
            let code = if code.is_empty() {
                Cow::Borrowed("server")
            } else {
                Cow::Owned(code)
            };
            Err(crate::Error::new(code, msg))
        }
    }
}

/// 合并规则指纹不一致时的警报说明（`pass` 和 `status` 共用）。
pub fn merge_rules_mismatch_text(local: &str, server: &str) -> String {
    format!(
        "本机和服务器的合并规则指纹不同（本机 {local}，服务器 {server}）：检查两边的 merge.* 配置（如 aigit-mergedriver）和 info/attributes，免得两边算出的冲突不一样"
    )
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.close_local_stream();
    }
}

fn can_retry_local(req: &Value) -> bool {
    let op = req["op"].as_str().unwrap_or("");
    matches!(
        op,
        "main" | "show" | "latest" | "entry" | "events" | "queue" | "changes" | "status"
    ) || req["request_id"].as_str().is_some_and(|s| !s.is_empty())
}
