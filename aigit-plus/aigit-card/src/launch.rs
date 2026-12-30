//! 续做只改指定项。执行机核对原会话和模型，宿主另行报告本轮实际使用的配置。
use crate::card::{Card, Cards, Plan};
use aigit_plugin_kit::{Error, Result, err, fsutil, git::Git};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Args, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub effort: Option<String>,
    #[arg(long, value_parser = ["standard", "fast"])]
    pub speed: Option<String>,
}

impl Settings {
    pub fn requested(&self) -> bool {
        self.model.is_some() || self.effort.is_some() || self.speed.is_some()
    }

    pub fn prepare(&self, card: &Card) -> Result<Option<String>> {
        if !card.here() {
            return err("not_dispatched", "只有派工卡可以调整续做配置");
        }
        if !card.can_resume() || card.moving.is_some() {
            return err("not_stopped", "请先停下任务，等交接结束后再续做");
        }
        if card.dir.is_empty()
            || !card.agent.as_deref().is_some_and(|agent| {
                agent.split_once('/').is_some_and(|(host, session)| {
                    Some(host) == card.plan.to.as_deref() && !session.trim().is_empty()
                })
            })
        {
            return err("no_session", "找不到原会话，无法按新配置续做");
        }
        if self
            .speed
            .as_deref()
            .is_some_and(|s| !matches!(s, "standard" | "fast"))
            || self
                .model
                .iter()
                .chain(&self.effort)
                .any(|s| s.trim().is_empty())
        {
            return err("usage", "模型和强度不能为空，速度须为 standard 或 fast");
        }
        let mut plan = card.plan.clone();
        self.apply(&mut plan);
        crate::target::vet(Path::new(&card.dir), &mut plan)
    }

    pub fn apply(&self, plan: &mut Plan) {
        plan.update(Plan {
            model: self.model.clone(),
            effort: self.effort.clone(),
            speed: self.speed.clone(),
            ..Plan::default()
        });
    }
}

#[derive(Args, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Destination {
    #[arg(long)]
    pub to: Option<String>,
    #[command(flatten)]
    pub settings: Settings,
}

impl Destination {
    pub fn requested(&self) -> bool {
        self.to.is_some() || self.settings.requested()
    }

    pub fn apply(&self, plan: &mut Plan) {
        if let Some(host) = &self.to {
            plan.to = Some(host.clone());
        }
        self.settings.apply(plan);
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    execution: String,
    confirmed: bool,
    reason: Option<String>,
    error: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    speed: Option<String>,
}

#[derive(Deserialize)]
struct Report {
    protocol: u32,
    host: String,
    session: Option<String>,
    confirmed: bool,
    error: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    speed: Option<String>,
}

impl Card {
    pub fn failed_to_launch(&self) -> bool {
        let confirmed = self.launch.as_ref().is_some_and(|launch| launch.confirmed);
        let rejected = self
            .launch
            .as_ref()
            .is_some_and(|launch| launch.error.is_some());
        self.paused()
            && !confirmed
            && (self.state == crate::state::State::Paused(crate::state::Pause::Failed) || rejected)
    }

    pub fn launch_view(&self) -> Value {
        if let Some(report) = &self.launch {
            return json!(report);
        }
        let reason = if self.paused() || self.closed() || self.execution.is_some() {
            "no_report"
        } else {
            "not_started"
        };
        json!({"confirmed":false,"reason":reason})
    }

    fn record_launch(&mut self, report: Report, execution: &str, work: &Path) -> Result<()> {
        if self.plan.to.as_deref() != Some(&report.host) {
            return err("changed", "宿主与本轮派工不符");
        }
        let agent = report
            .session
            .as_deref()
            .map(|session| {
                aigit_plugin_kit::aigit::identity::host_agent(&report.host, session)
                    .ok_or_else(|| Error::new("session", "会话号无效"))
            })
            .transpose()?;
        self.expect_executor(Some(execution), &work.to_string_lossy(), agent.as_deref())?;
        if report.confirmed && (agent.is_none() || report.error.is_some()) {
            return err("protocol", "确认启动需要会话号，且不能同时报告失败");
        }
        if self.agent.is_none() {
            self.agent = agent;
        }
        let mut evidence = self
            .launch
            .take()
            .filter(|e| e.execution == execution)
            .unwrap_or(Evidence {
                execution: execution.into(),
                confirmed: false,
                reason: None,
                error: None,
                model: None,
                effort: None,
                speed: None,
            });
        if (evidence.confirmed || evidence.error.is_some())
            && !report.confirmed
            && report.error.is_none()
        {
            self.launch = Some(evidence);
            return Ok(());
        }
        evidence.model = report.model;
        evidence.effort = report.effort;
        evidence.speed = report.speed;
        evidence.error = report.error;
        let fields = [
            (&self.plan.model, &evidence.model),
            (&self.plan.effort, &evidence.effort),
            (&self.plan.speed, &evidence.speed),
        ];
        let reason = if evidence.error.is_some() {
            Some("launch_failed")
        } else if !report.confirmed {
            Some("unconfirmed")
        } else if fields
            .iter()
            .any(|(asked, actual)| asked.is_some() && actual.is_none())
        {
            Some("incomplete")
        } else if fields
            .iter()
            .any(|(asked, actual)| asked.is_some() && asked != actual)
        {
            Some("mismatch")
        } else {
            None
        };
        evidence.confirmed = reason.is_none();
        evidence.reason = reason.map(str::to_owned);
        self.launch = Some(evidence);
        Ok(())
    }
}

pub fn receive(git: &Git, root: &Path, work: &Path) -> Result<Value> {
    let report: Report = serde_json::from_reader(std::io::stdin().lock())?;
    if report.protocol != 1 {
        return err("protocol", "需要启动回报协议 1");
    }
    let id = std::env::var("AIGIT_CARD_ID").map_err(|_| Error::new("changed", "缺少任务卡号"))?;
    let execution =
        std::env::var("AIGIT_CARD_EXECUTION").map_err(|_| Error::new("changed", "缺少执行号"))?;
    let history = crate::history::History::read(git, work);
    let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut cards = Cards::load(root)?;
    crate::facts::load(root, &mut cards)?;
    let index = cards.find(&id)?;
    let card = &cards.items[index];
    if card.id != id || !std::ptr::eq(cards.worker(card), card) {
        return err("changed", "任务卡已换机或卡号不符");
    }
    let card = &mut cards.items[index];
    card.record_launch(report, &execution, work)?;
    card.save(root)?;
    let answer = json!({"ok":true,"protocol":1,"launch":card.launch_view()});
    if let Err(error) = history
        .collect(git, work, &mut cards)
        .and_then(|()| crate::facts::publish(git, &cards, &history))
    {
        aigit_plugin_kit::warn!(code = error.code, "更新任务卡事实失败：{error}");
    }
    drop(_lock);
    if cards.items[index].edit_pending {
        crate::changes::notify(git, &cards.items[index]);
    }
    Ok(answer)
}
