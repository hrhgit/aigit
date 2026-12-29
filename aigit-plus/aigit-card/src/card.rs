use aigit_plugin_kit::{Error, Result, err, fsutil, now};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

#[derive(Args, Clone, Serialize, Deserialize, Default)]
pub struct Plan {
    #[arg(long)]
    pub goal: Option<String>,
    #[arg(long)]
    pub done_when: Option<String>,
    #[arg(long)]
    pub plan: Option<String>,
    /// 做的时候不能越过的边界，一条写一个
    #[arg(long = "bound")]
    #[serde(default)]
    pub bounds: Vec<String>,
    #[arg(long = "file")]
    pub files: Vec<String>,
    #[arg(long = "alters")]
    pub alters: Vec<String>,
    #[arg(long = "test")]
    pub tests: Vec<String>,
    #[arg(long)]
    pub minutes: Option<u32>,
    #[arg(long = "after")]
    pub after: Vec<String>,
    #[arg(long)]
    pub follows: Option<String>,
    /// 派给哪家 agent，写了就自动开工
    #[arg(long)]
    pub to: Option<String>,
    /// 用哪个模型
    #[arg(long)]
    pub model: Option<String>,
    /// 思考强度
    #[arg(long)]
    pub effort: Option<String>,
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
            self.after = patch.after
        }
    }
    /// 目标的第一行，列表和提醒里用。
    pub fn headline(&self) -> Option<&str> {
        self.goal.as_deref()?.trim().lines().next()
    }
    pub fn assigns(&self) -> bool {
        self.to.is_some() || self.model.is_some() || self.effort.is_some() || self.on.is_some()
    }
}

/// 叫停或叫继续。发卡和干活在两台机器上时各有一张卡，都照晚的那条来。
#[derive(Clone, Serialize, Deserialize)]
pub struct Order {
    pub at: i64,
    pub stopped: bool,
    /// 继续时补充的话。
    pub say: Option<String>,
}

#[derive(Serialize, Deserialize)]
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
    pub state: String,
    pub result: Option<String>,
    pub lessons: Vec<String>,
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
    /// 来自外部的消息号。只有发给已有会话时，排队前就有会话和工作目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Order>,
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
    pub turns: Vec<usize>,
    #[serde(skip)]
    pub machine: Option<String>,
    #[serde(skip)]
    pub last: i64,
    #[serde(skip)]
    pub actual_total: usize,
    #[serde(skip)]
    pub from_reply: bool,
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
            format: 1,
            id,
            plan,
            agent,
            dir,
            main,
            start,
            end: None,
            state: "open".into(),
            result: None,
            lessons: vec![],
            by: None,
            by_dir: None,
            report_pending: false,
            published: None,
            log: None,
            message: None,
            order: None,
            auto: false,
            ephemeral: false,
            actual: vec![],
            pending: vec![],
            landed: vec![],
            turns: vec![],
            machine: None,
            last: start,
            actual_total: 0,
            from_reply: false,
        }
    }
    /// 派出去、还没开工的卡。目录和会话开工后才有。
    pub fn queue(id: String, plan: Plan, by: Option<String>, main: String) -> Self {
        let at = now();
        let mut card = Self::new(id, plan, None, String::new(), main, at);
        card.state = "queued".into();
        card.by = by;
        card.published = Some(at);
        card
    }
    pub fn queued(&self) -> bool {
        self.state == "queued"
    }
    pub fn ended(&self) -> bool {
        !self.open() && !self.queued()
    }
    /// 停着的卡还没做完，工作目录给它留着。
    pub fn stopped(&self) -> bool {
        !self.ended() && self.order.as_ref().is_some_and(|o| o.stopped)
    }
    pub fn ordered_at(&self) -> i64 {
        self.order.as_ref().map_or(0, |o| o.at)
    }
    pub fn order(&mut self, stopped: bool, say: Option<String>) {
        // 两台机器的钟不一样，后一条总要比看到的那条晚。
        let at = now().max(self.ordered_at() + 1);
        self.obey(Order { at, stopped, say });
    }
    pub fn obey(&mut self, order: Order) {
        if !order.stopped {
            if self.state == "failed" {
                let state = if self.dir.is_empty() {
                    "queued"
                } else {
                    "open"
                };
                self.state = state.into();
                self.end = None;
                self.result = None;
            } else if order.say.is_some() {
                self.result = None;
            }
        }
        self.order = Some(order);
        self.mark_report();
    }
    /// 正在别的机器上做，那边另有一张接着它的卡。
    pub fn away(&self) -> bool {
        self.open() && self.plan.on.is_some()
    }
    /// 派给本机的 agent 做的。
    pub fn here(&self) -> bool {
        self.machine.is_none() && self.plan.to.is_some() && self.plan.on.is_none()
    }
    pub fn fresh(&self) -> bool {
        self.open() && self.last >= now() - 86400
    }
    pub fn location(&self) -> String {
        self.machine.as_ref().map_or_else(String::new, |id| {
            format!(" 在 {} 上", aigit_plugin_kit::short_id(id))
        })
    }
    pub fn open(&self) -> bool {
        self.state == "open"
    }
    pub fn owns(&self, agent: Option<&str>, dir: &str) -> bool {
        if self.machine.is_some() {
            return false;
        }
        match self.agent.as_deref() {
            Some(id) => Some(id) == agent,
            None => !self.dir.is_empty() && self.dir == dir,
        }
    }
    pub fn mark_report(&mut self) {
        self.report_pending = (self.stopped()
            || matches!(self.state.as_str(), "done" | "failed" | "dropped"))
            && self.by_dir.is_some()
            && self.by.as_deref().is_some_and(|by| by.contains('/'));
    }
    pub fn finish(&mut self, state: &str, result: Option<String>, lessons: Vec<String>) {
        self.end = Some(now());
        self.state = state.into();
        self.result = result;
        self.lessons = lessons;
        self.mark_report();
    }
    pub fn save(&self, root: &Path) -> Result<()> {
        fsutil::write_atomic(
            &root.join(format!("{}.json", self.id)),
            &serde_json::to_vec(self)?,
            false,
            false,
        )?;
        Ok(())
    }
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.plan
            .files
            .iter()
            .chain(&self.actual)
            .map(String::as_str)
    }
}

fn read(path: &Path) -> Result<Card> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    if value["format"] != 1 {
        return err("format", "不支持的任务卡格式");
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
}

impl Cards {
    pub fn load(root: &Path) -> Result<Self> {
        let mut cards = Self::default();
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
                    eprintln!("{report}");
                    cards.errors.push(report);
                }
            }
        }
        cards
            .items
            .sort_by(|a, b| b.start.cmp(&a.start).then_with(|| a.id.cmp(&b.id)));
        Ok(cards)
    }
    pub fn find(&self, id: &str) -> Result<usize> {
        let mut matches = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, c)| c.id.starts_with(id));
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
    pub fn current(&self, agent: Option<&str>, dir: &str) -> Option<usize> {
        self.owned(agent, dir, Card::open)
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
    pub fn id(&self) -> Result<String> {
        loop {
            let id = format!(
                "{:08x}",
                getrandom::u32().map_err(|e| Error::new("random", e.to_string()))?
            );
            if !self.items.iter().any(|c| c.id == id) {
                return Ok(id);
            }
        }
    }
}
