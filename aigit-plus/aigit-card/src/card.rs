mod current;

use crate::state::State;
use crate::wait::Wait;
use aigit_plugin_kit::{Error, Result, err, fsutil, git::Git, now};
use clap::Args;

pub const FORMAT: u32 = 2;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Args, Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Plan {
    /// 要做成什么，只写一行。步骤和背景放 --plan
    #[arg(long)]
    pub goal: Option<String>,
    /// 怎样算做完，写能核对的结果，包括要跑通哪些测试。目标本身说清了就不写
    #[arg(long)]
    pub done_when: Option<String>,
    /// 打算怎么做：步骤、背景、先读哪些文件。派给别人做时写在这里，小事不写
    #[arg(long)]
    pub plan: Option<String>,
    /// 这件事特有的、不能越过的边界，一条写一个。项目说明（如 AGENTS.md）里已有的不用重复
    #[arg(long = "bound")]
    #[serde(default)]
    pub bounds: Vec<String>,
    /// 预计要改的文件，仓库相对路径，一条写一个。说不准的写目录，以 / 结尾
    #[arg(long = "file")]
    pub files: Vec<String>,
    /// 会改变的接口、格式或数值含义，一条写一个。别人照旧写就会出错的才填，比如“Input 不再带 state 字段”，没有就不填
    #[arg(long = "alters")]
    pub alters: Vec<String>,
    /// 哪些已有测试的预期会变、要删或停用，写成“测试名：怎么变”，没有就不填。要跑的测试写进 --done-when
    #[arg(long = "test-change")]
    pub tests: Vec<String>,
    /// 旧卡和旧版机器可能带着它，命令行不再收。
    #[arg(skip)]
    pub minutes: Option<u32>,
    /// 要等哪张卡做完并落地才开始，写卡号
    #[arg(long = "after")]
    pub after: Vec<String>,
    /// 接着哪张已结束的卡做，写卡号
    #[arg(long)]
    pub follows: Option<String>,
    /// 追加卡的直接前一张卡。开卡后由原会话认领。
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append: Option<String>,
    /// 由自动派工规则创建时保留触发依据。
    #[arg(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<crate::watch::Origin>,
    /// 派给哪家 agent，写了就自动开工
    #[arg(long)]
    pub to: Option<String>,
    /// 用哪个模型。新派卡时可只写快捷词，见 aigit card aliases
    #[arg(long)]
    pub model: Option<String>,
    /// 思考强度
    #[arg(long)]
    pub effort: Option<String>,
    /// 用标准速度还是快速
    #[arg(long, value_parser = ["standard", "fast"])]
    pub speed: Option<String>,
    /// 在哪台机器上做，默认本机
    #[arg(long)]
    pub on: Option<String>,
}

impl Plan {
    pub fn update(&mut self, patch: Self) {
        self.goal = patch.goal.or(self.goal.take());
        self.done_when = patch.done_when.or(self.done_when.take());
        self.plan = patch.plan.or(self.plan.take());
        self.minutes = patch.minutes.or(self.minutes);
        self.follows = patch.follows.or(self.follows.take());
        self.to = patch.to.or(self.to.take());
        self.model = patch.model.or(self.model.take());
        self.effort = patch.effort.or(self.effort.take());
        self.speed = patch.speed.or(self.speed.take());
        self.on = patch.on.or(self.on.take());
        if !patch.bounds.is_empty() {
            self.bounds = patch.bounds
        }
        if !patch.files.is_empty() {
            self.files = patch.files
        }
        if !patch.alters.is_empty() {
            self.alters = patch.alters
        }
        if !patch.tests.is_empty() {
            self.tests = patch.tests
        }
        if !patch.after.is_empty() {
            self.after = patch.after;
            if let Some(id) = &self.append
                && !self.after.contains(id)
            {
                self.after.push(id.clone());
            }
        }
    }
    /// 目标的第一行，列表和提醒里用。
    pub fn headline(&self) -> Option<&str> {
        self.goal.as_deref()?.trim().lines().next()
    }
    pub fn assigns(&self) -> bool {
        self.to.is_some()
            || self.model.is_some()
            || self.effort.is_some()
            || self.speed.is_some()
            || self.on.is_some()
    }
}

/// 叫停或叫继续。只由当前执行机修改，其余机器跟随显示。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    pub at: i64,
    /// 继续时补充的话。
    pub say: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionResult {
    execution: String,
    result: String,
    lessons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    left: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Card {
    pub format: u32,
    pub id: String,
    #[serde(flatten)]
    pub plan: Plan,
    pub agent: Option<String>,
    pub dir: String,
    pub main: String,
    pub start: i64,
    pub end: Option<i64>,
    #[serde(flatten)]
    pub state: State,
    pub result: Option<String>,
    pub lessons: Vec<String>,
    /// 做完时还没做的或没验证的，由写结果的 agent 列出，不影响关卡。
    #[serde(default)]
    pub left: Vec<String>,
    /// 接替这张卡的新卡号。
    #[serde(default)]
    pub replaced_by: Option<String>,
    /// 派出去的卡是谁发的，人发的或不知道是 `None`。
    pub by: Option<String>,
    /// 发卡的会话在哪个目录，做完了到那里告诉它。只在发卡的那台机器上有。
    pub by_dir: Option<String>,
    /// 和收场一起写。确认发卡人已收到待办后才清除。
    #[serde(default)]
    pub report_pending: bool,
    /// 派出去的卡什么时候发的。`start` 是开工时间。
    pub published: Option<i64>,
    pub log: Option<String>,
    /// 接受派工的机器沿用原卡号。换机时递增，用来排除前一个工作目录的迟到结果。
    #[serde(default)]
    pub generation: u64,
    /// 编辑与写结果的版本号。执行中的改卡不改变本轮的收场凭据。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edit_pending: bool,
    /// 每次实际启动都换号，恢复同一会话也一样。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<crate::launch::Evidence>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resume_only: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_results: Vec<ExecutionResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<crate::handoff::Transfer>,
    /// 从实际执行端收到的全卡交付，供发卡机和旧执行机转述。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<crate::delivery::Delivery>,
    /// 本机这一段，从版本和落地重新读取。
    #[serde(skip)]
    pub local_delivery: Option<crate::delivery::Delivery>,
    /// 手动写结果后，最后一次是否核对到目录已记齐。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_record_clean: Option<bool>,
    /// 本机受理的交接和已答复的请求。快照不发布原执行目录或本地进度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moving: Option<crate::handoff::progress::Moving>,
    /// 成功交接后本机保留的两条指令号，用于转送途中发出的停卡。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_orders: Option<crate::handoff::progress::HandoffOrders>,
    /// 请求答复与卡片一同落盘，快照清理后仍能识别重放。
    #[serde(
        rename = "move_results",
        default,
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    pub relay_results: std::collections::BTreeMap<String, serde_json::Value>,
    /// 接手机在真实文件核对或拒绝后落盘。下一轮也保留本机的先前结论。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub handoff_receipts: std::collections::BTreeMap<String, crate::handoff::progress::Receipt>,
    #[serde(skip)]
    pub running: Option<bool>,
    /// 来自外部的消息号。只有发给已有会话时，排队前就有会话和工作目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Order>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<Wait>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// 仅在查询时为无卡改动临时拼出的内存卡（未落盘）。
    #[serde(skip)]
    pub ephemeral: bool,
    #[serde(skip)]
    pub actual: Vec<String>,
    #[serde(skip)]
    pub pending: Vec<String>,
    #[serde(skip)]
    pub landed: Vec<String>,
    #[serde(skip)]
    pub live_landings: Vec<String>,
    #[serde(skip)]
    pub turns: Vec<usize>,
    #[serde(skip)]
    pub machine: Option<String>,
    #[serde(skip)]
    pub unavailable: bool,
    #[serde(skip)]
    pub last: i64,
    #[serde(skip)]
    pub actual_total: usize,
    #[serde(skip)]
    pub from_reply: bool,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl Card {
    pub fn new(
        id: String,
        plan: Plan,
        agent: Option<String>,
        dir: String,
        main: String,
        start: i64,
    ) -> Self {
        Self {
            format: FORMAT,
            id,
            plan,
            agent,
            dir,
            main,
            start,
            end: None,
            state: State::Active,
            result: None,
            lessons: vec![],
            left: vec![],
            replaced_by: None,
            by: None,
            by_dir: None,
            report_pending: false,
            published: None,
            log: None,
            generation: 0,
            revision: 0,
            edit_pending: false,
            execution: None,
            launch: None,
            resume_only: false,
            execution_results: vec![],
            assigned_by: None,
            handoff: None,
            delivery: None,
            local_delivery: None,
            manual_record_clean: None,
            moving: None,
            handoff_orders: None,
            relay_results: Default::default(),
            handoff_receipts: Default::default(),
            running: None,
            message: None,
            order: None,
            wait: None,
            auto: false,
            ephemeral: false,
            actual: vec![],
            pending: vec![],
            landed: vec![],
            live_landings: vec![],
            turns: vec![],
            machine: None,
            unavailable: false,
            last: start,
            actual_total: 0,
            from_reply: false,
        }
    }
    /// 派出去、还没开工的卡。目录和会话开工后才有。
    pub fn queue(id: String, plan: Plan, by: Option<String>, main: String) -> Self {
        let at = now();
        let mut card = Self::new(id, plan, None, String::new(), main, at);
        card.state = State::Waiting;
        card.by = by;
        card.published = Some(at);
        card
    }
    /// 接单或换机接手时保留卡上全部内容，只重设执行目录、会话、日志等本机字段。
    pub fn adopt_for_local(&self, source: Option<String>, main: String) -> Self {
        let at = now();
        let mut card = self.clone();
        card.format = FORMAT;
        card.plan.on = None;
        card.agent = None;
        card.dir.clear();
        card.main = main;
        card.start = at;
        card.end = None;
        card.state = State::Waiting;
        card.wait = None;
        card.result = None;
        card.left.clear();
        card.by_dir = None;
        card.report_pending = false;
        card.log = None;
        card.assigned_by = source;
        card.execution = None;
        card.launch = None;
        card.resume_only = false;
        card.moving = None;
        card.handoff_orders = None;
        card.relay_results.clear();
        card.edit_pending = false;
        card.handoff_receipts.clear();
        card.running = None;
        card.ephemeral = false;
        card.actual.clear();
        card.pending.clear();
        card.landed.clear();
        card.live_landings.clear();
        card.delivery = None;
        card.local_delivery = None;
        card.turns.clear();
        card.machine = None;
        card.unavailable = false;
        card.last = at;
        card.actual_total = 0;
        card.from_reply = false;
        card
    }
    /// 当前由别的机器执行。
    pub fn away(&self) -> bool {
        !self.closed() && self.plan.on.is_some()
    }
    /// 派给本机的 agent 做的。
    pub fn here(&self) -> bool {
        self.machine.is_none() && self.plan.to.is_some() && self.plan.on.is_none()
    }
    pub fn fresh(&self) -> bool {
        self.active() && self.last >= now() - 86400
    }
    pub fn location(&self) -> String {
        self.machine.as_ref().map_or_else(String::new, |id| {
            format!(" 在 {} 上", aigit_plugin_kit::short_id(id))
        })
    }
    pub fn owns(&self, agent: Option<&str>, dir: &str) -> bool {
        if self.machine.is_some() || self.plan.on.is_some() {
            return false;
        }
        match self.agent.as_deref() {
            Some(id) => Some(id) == agent,
            None => !self.dir.is_empty() && self.dir == dir,
        }
    }
    pub fn save(&self, root: &Path) -> Result<()> {
        let durable = (self.plan.watch.is_some() && self.dir.is_empty())
            || self.moving.is_some()
            || !self.relay_results.is_empty()
            || !self.handoff_receipts.is_empty();
        fsutil::write_atomic(
            &root.join(format!("{}.json", self.id)),
            &serde_json::to_vec(self)?,
            durable,
            durable,
        )?;
        self.remember_current(root);
        Ok(())
    }
    pub fn dispatch_revision(&self) -> String {
        let mut revision = format!(
            "{}:{}:{}:{:?}",
            self.generation,
            self.ordered_at(),
            self.execution.as_deref().unwrap_or_default(),
            self.state,
        );
        if self.waiting() && self.revision != 0 {
            revision.push_str(&format!(":{}", self.revision));
        }
        revision
    }

    pub fn expect_dispatch(&self, revision: &str) -> Result<()> {
        if !self.here() || revision != self.dispatch_revision() {
            return err("changed", "任务卡已有更新的执行轮次或指令");
        }
        Ok(())
    }

    pub fn expect_executor(
        &self,
        execution: Option<&str>,
        dir: &str,
        agent: Option<&str>,
    ) -> Result<()> {
        let dir = aigit_plugin_kit::platform::normalize_windows_verbatim(dir);
        if !self.here()
            || !self.active()
            || execution.is_none()
            || self.execution.as_deref() != execution
            || self.dir != dir
            || agent.is_some_and(|agent| {
                self.agent
                    .as_deref()
                    .is_some_and(|expected| expected != agent)
                    || agent.split_once('/').map(|(host, _)| host) != self.plan.to.as_deref()
            })
        {
            return err("changed", "结果或操作来自旧的或不同的执行轮次、目录或会话");
        }
        Ok(())
    }

    pub fn record_result(&mut self, result: String, lessons: Vec<String>, left: Vec<String>) {
        if let Some(execution) = &self.execution {
            let record = ExecutionResult {
                execution: execution.clone(),
                result: result.clone(),
                lessons: lessons.clone(),
                left: left.clone(),
            };
            if let Some(last) = self
                .execution_results
                .last_mut()
                .filter(|last| last.execution == *execution)
            {
                *last = record;
            } else {
                self.execution_results.push(record);
            }
        }
        self.result = Some(result);
        self.lessons = lessons;
        self.left = left;
    }

    pub fn handoff_receipt(&self, generation: u64) -> Option<&crate::handoff::progress::Receipt> {
        self.handoff_receipts.get(&generation.to_string())
    }
    pub fn record_handoff(&mut self, receipt: crate::handoff::progress::Receipt) {
        self.handoff_receipts
            .insert(self.generation.to_string(), receipt);
    }
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.plan
            .files
            .iter()
            .chain(&self.actual)
            .map(String::as_str)
    }
}

pub(crate) fn read(path: &Path) -> Result<Card> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    if value["format"] != FORMAT {
        return err("format", "不支持的任务卡格式，需要格式 2，原文件已保留");
    }
    let mut card: Card = serde_json::from_value(value)?;
    card.last = card.start;
    if path.file_stem().and_then(|s| s.to_str()) != Some(&card.id) || card.plan.goal.is_none() {
        return err("format", "任务卡号或目标有误");
    }
    Ok(card)
}

#[derive(Default)]
pub struct Cards {
    pub items: Vec<Card>,
    pub errors: Vec<String>,
    unreadable: Vec<String>,
    pub mail: std::collections::BTreeMap<String, crate::relay::Mail>,
    pub append_workers: std::collections::BTreeSet<String>,
    pub outgoing: crate::relay::Outbox,
    pub(crate) root: Option<PathBuf>,
    pub(crate) local_machine: std::cell::OnceCell<Option<String>>,
    pub(crate) collected: bool,
    pub(crate) trunk: Option<crate::history::TrunkState>,
}

impl Cards {
    pub fn load(root: &Path) -> Result<Self> {
        let mut cards = Self {
            root: Some(root.to_path_buf()),
            ..Self::default()
        };
        if !root.exists() {
            return Ok(cards);
        }
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path.extension().is_none_or(|s| s != "json") {
                continue;
            }
            match read(&path) {
                Ok(card) => cards.items.push(card),
                Err(e) => {
                    let report = format!("{}：{}", path.display(), e);
                    aigit_plugin_kit::warn!("{report}");
                    cards.errors.push(report);
                    if let Some(id) = path.file_stem().and_then(|s| s.to_str()) {
                        cards.unreadable.push(id.to_owned());
                    }
                }
            }
        }
        cards
            .items
            .sort_by(|a, b| b.start.cmp(&a.start).then_with(|| a.id.cmp(&b.id)));
        Ok(cards)
    }
    pub fn find(&self, id: &str) -> Result<usize> {
        if self.unreadable.iter().any(|bad| bad.starts_with(id)) {
            return err(
                "format",
                format!("无法读取任务卡 {id}，请检查文件和格式版本（需要格式 2）"),
            );
        }
        let mut matches = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, c)| c.id.starts_with(id) && self.visible(c));
        let Some((index, first)) = matches.next() else {
            return err("not_found", format!("找不到任务卡 {id}"));
        };
        let candidates = std::iter::once(first)
            .chain(matches.map(|(_, c)| c))
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>();
        if candidates.len() > 1 {
            return err(
                "ambiguous",
                format!("卡号不唯一：{}", candidates.join("、")),
            );
        }
        Ok(index)
    }
    /// 写过结果、只等落地的卡让位给还在做的那张。
    pub fn current(&self, agent: Option<&str>, dir: &str) -> Option<usize> {
        self.owned(agent, dir, |card| {
            !card.closed() && !card.awaiting_landing()
        })
        .or_else(|| self.owned(agent, dir, |card| !card.closed()))
    }
    /// 落盘的卡（含手写与写前自动建的）里归这个会话的那张。同一个目录里还可能有没主人的卡，会话对得上的先认。
    pub fn owned(
        &self,
        agent: Option<&str>,
        dir: &str,
        fits: impl Fn(&Card) -> bool,
    ) -> Option<usize> {
        let mine = |c: &Card| !c.ephemeral && c.owns(agent, dir) && fits(c);
        self.items
            .iter()
            .position(|c| c.agent.is_some() && mine(c))
            .or_else(|| self.items.iter().position(mine))
    }
    pub(crate) fn git(&self) -> Option<Git> {
        Self::git_from_root(self.root.as_deref()?)
    }
    pub(crate) fn git_from_root(root: &Path) -> Option<Git> {
        let data_dir = root.parent()?.to_path_buf();
        let common_dir = data_dir.parent()?.to_path_buf();
        Some(Git {
            data_dir,
            common_dir,
            config_error: Some("config"),
        })
    }
    pub(crate) fn invalidate_collected(&mut self) {
        self.collected = false;
    }
    pub fn id(&self) -> Result<String> {
        loop {
            let id = format!(
                "{:08x}",
                getrandom::u32().map_err(|e| Error::new("random", e.to_string()))?
            );
            if !self.items.iter().any(|c| c.id == id) && !self.unreadable.contains(&id) {
                return Ok(id);
            }
        }
    }
}
