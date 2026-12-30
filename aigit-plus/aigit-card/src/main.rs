mod actions;
mod assign;
mod card;
mod delivery;
mod dispatch;
mod facts;
mod handoff;
mod history;
mod launch;
mod listing;
mod on_write;
mod origin;
mod register;
mod related;
mod relay;
mod shared;
mod state;
mod target;
mod wait;
use aigit_plugin_kit::{
    Error, Global, Result, err, fsutil,
    git::{self, Git},
    now, settings,
};
use card::{Card, Cards, Plan};
use clap::{Parser, Subcommand};
use history::History;
use serde::Deserialize;
use serde_json::{Value, json};
use state::{Close, Pause, State};
use std::{fs, path::Path};

#[derive(Parser)]
#[command(name = "aigit card", about = "开任务卡、查相关改动、写结果")]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    New {
        #[command(flatten)]
        plan: Plan,
        /// 派出去的卡是谁发的，默认取当前会话
        #[arg(long, hide = true)]
        by: Option<String>,
    },
    Edit {
        id: Option<String>,
        #[command(flatten)]
        plan: Plan,
    },
    Done {
        id: Option<String>,
        #[arg(long)]
        result: String,
        #[arg(long)]
        lesson: Vec<String>,
    },
    Drop {
        id: Option<String>,
        #[arg(long)]
        result: Option<String>,
    },
    /// 暂停任务。做不下去时用 --blocked 写明原因
    Stop {
        id: Option<String>,
        #[arg(long)]
        blocked: Option<String>,
    },
    /// 派工程序等待自动续跑
    #[command(hide = true)]
    Retry {
        id: String,
        #[arg(long = "wait")]
        wait_reason: Option<String>,
        #[arg(long)]
        check_at: Option<i64>,
        #[arg(long)]
        expect: String,
        #[arg(long)]
        order_at: Option<i64>,
    },
    /// 让停着的或没做成的卡在原来的会话里接着做
    Continue {
        id: String,
        #[command(flatten)]
        settings: launch::Settings,
        /// 补充告诉它的话
        #[arg(long)]
        say: Option<String>,
    },
    Ls {
        #[arg(long)]
        all: bool,
        /// 省去各卡的请求原话和回复明细
        #[arg(long, conflicts_with = "related")]
        summary: bool,
        #[arg(long, conflicts_with = "all")]
        related: Option<String>,
        /// 与上次的 revision 相同时只返回 unchanged，供反复读总览的程序使用
        #[arg(long, requires = "all")]
        if_revision: Option<String>,
    },
    Show {
        id: String,
        /// 带上做这张卡的会话最近的几句话和几次工具调用，不写条数是各 5 条
        #[arg(long, num_args = 0..=1, default_missing_value = "5")]
        recent: Option<usize>,
        /// 读取任务原文和回复
        #[arg(long)]
        full: bool,
        /// 读取派工日志内容
        #[arg(long)]
        log: bool,
    },
    /// 给做这张卡的会话补话
    Say {
        id: String,
        #[arg(long)]
        text: String,
    },
    /// 让另一台机器带着记录和改动接着做
    Move {
        id: String,
        #[arg(long)]
        on: String,
    },
    /// 派工用的本机执行状态和已占用目录，一次查询多张卡
    #[command(hide = true)]
    DispatchState {
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// 派工插件认领一张排着的卡
    #[command(hide = true)]
    Start {
        id: String,
        // 不能叫 dir，和公共选项 -C 重名。
        #[arg(long = "dir")]
        at: String,
        #[arg(long)]
        log: Option<String>,
        #[arg(long)]
        expect: Option<String>,
        #[arg(long)]
        fresh_session: bool,
        #[arg(long, requires = "expect")]
        sync_dir: bool,
    },
    /// 派工插件报告 agent 已退出
    #[command(hide = true)]
    End {
        id: String,
        #[arg(long)]
        error: Option<String>,
        #[arg(long, conflicts_with_all = ["error", "blocked"])]
        dropped: Option<String>,
        #[arg(long, conflicts_with = "error")]
        blocked: Option<String>,
        #[arg(long)]
        expect: String,
    },
    /// 有编号的消息，给宿主时开新会话，给宿主/会话号时接着做。
    #[command(hide = true)]
    FollowUp {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        text: String,
    },
    Install,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    Uninstall,
    Status {
        #[arg(long)]
        all_machines: bool,
    },
    #[command(hide = true)]
    Launched,
    #[command(hide = true)]
    AgentTurnStart,
    #[command(hide = true)]
    AgentOnWrite,
    #[command(hide = true)]
    AgentOrigin,
    #[command(hide = true)]
    MultiFacts,
    #[command(name = "_tick", hide = true)]
    Tick,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(e) = run(&cli.global, cli.action) {
        cli.global.fail("aigit-card", &e, 1)
    }
}

fn run(global: &Global, mut action: Action) -> Result<()> {
    if matches!(action, Action::Settings) {
        let all = register::declared();
        global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let start = global.start()?;
    let dirs = git::discover_dirs(&start, false)?;
    let git = Git {
        data_dir: dirs.data_dir(),
        common_dir: dirs.common_dir,
        config_error: Some("config"),
    };
    let root = git.data_dir.join("card");
    if matches!(action, Action::Install | Action::Uninstall) {
        return register::register(global, &git, matches!(action, Action::Install));
    }
    if let Action::Status { all_machines } = action {
        let mut cards = Cards::checked(&root, &start)?;
        if all_machines
            || cards
                .items
                .iter()
                .any(|c| c.plan.on.is_some() || !c.plan.after.is_empty())
        {
            facts::load(&root, &mut cards)?;
        }
        cards.prepare_prerequisites(&git, &start, None)?;
        return status(global, &git, &cards, all_machines);
    }
    if let Action::DispatchState { ids } = action {
        return dispatch::state(global, &git, &root, &start, &ids);
    }
    if let Action::FollowUp { agent, key, text } = action {
        let answer = assign::follow_up(&git, &start, &root, &agent, &key, &text)?;
        global.say(&answer, &answer);
        return Ok(());
    }
    if matches!(action, Action::Tick) {
        let mut cards = Cards::checked(&root, &start)?;
        facts::load(&root, &mut cards)?;
        cards.prepare_prerequisites(&git, &start, None)?;
        let told = assign::notify(&git, &start, &cards, &[])?;
        if told.iter().any(|v| v["ok"] != true) {
            return err("dispatch", format!("派工失败：{}", json!(told)));
        }
        return Ok(());
    }
    if matches!(action, Action::MultiFacts) {
        let answer = facts::serve(&git, &start, &root)?;
        global.say(&answer, &answer);
        return Ok(());
    }
    let work = match (dirs.worktree.as_deref(), &action) {
        (Some(work), _) => work,
        (
            None,
            Action::Launched
            | Action::AgentTurnStart
            | Action::AgentOnWrite
            | Action::AgentOrigin
            | Action::New { .. }
            | Action::Edit { id: None, .. }
            | Action::Done { id: None, .. }
            | Action::Stop { id: None, .. }
            | Action::Drop { id: None, .. },
        ) => return err("not_a_worktree", "请在工作目录中运行"),
        (None, _) => &start,
    };
    if matches!(action, Action::Launched) {
        let answer = launch::receive(&git, &root, work)?;
        global.say(&answer, &answer);
        return Ok(());
    }
    if matches!(action, Action::AgentTurnStart) {
        return opening(&git, &root, work);
    }
    if matches!(action, Action::AgentOnWrite) {
        return on_write::run(&git, &root, work);
    }
    if matches!(action, Action::AgentOrigin) {
        return origin::run(&git, &root, work);
    }
    if let Action::Ls {
        all,
        summary,
        related: None,
        if_revision,
    } = &action
    {
        return listing::run(
            global,
            &git,
            work,
            &root,
            *all,
            *summary,
            if_revision.as_deref(),
        );
    }
    let history = History::read(&git, work);
    let writing = matches!(
        action,
        Action::New { .. }
            | Action::Edit { .. }
            | Action::Done { .. }
            | Action::Drop { .. }
            | Action::Stop { .. }
            | Action::Continue { .. }
            | Action::Move { .. }
            | Action::Retry { .. }
            | Action::Start { .. }
            | Action::End { .. }
    );
    // 公共 git 目录只供查仓库，不能用继承的 AIGIT_AGENT 认领当前会话。
    let agent = if writing {
        dirs.worktree
            .as_deref()
            .and_then(|dir| aigit_plugin_kit::aigit::identity::current_agent(dir, None))
    } else {
        None
    };
    let mut vetted = None;
    if let Action::New { plan, .. } | Action::Edit { plan, .. } = &action
        && plan.assigns()
    {
        let mut whole = card::Plan::default();
        if let Action::Edit { id: Some(id), .. } = &action {
            let cards = Cards::load(&root)?;
            whole = cards.items[cards.find(id)?].plan.clone();
        }
        whole.update(plan.clone());
        vetted = target::vet(work, &mut whole)?;
        match &mut action {
            Action::New { plan, .. } | Action::Edit { plan, .. } => plan.on = whole.on,
            _ => unreachable!(),
        }
    }
    let mut resume = None;
    if let Action::Continue { id, settings, .. } = &action
        && settings.requested()
    {
        let mut cards = Cards::load(&root)?;
        facts::load(&root, &mut cards)?;
        let worker = cards.worker(&cards.items[cards.find(id)?]);
        if worker.here() {
            vetted = settings.prepare(worker)?;
            resume = Some(worker.dispatch_revision());
        }
    }
    if let Action::Move { id, on } = &mut action {
        vetted = actions::prepare_move(&root, work, id, on)?;
    }
    let mut lock = if writing {
        fs::create_dir_all(&root)?;
        Some(fsutil::lock_exclusive(&root.join("write.lock"))?)
    } else {
        None
    };
    let mut cards = if writing {
        let mut cards = Cards::load(&root)?;
        cards.finish_manual(&root, work, &history)?;
        cards
    } else {
        Cards::checked_with(&root, work, Some(&history))?
    };
    facts::load(&root, &mut cards)?;
    if let Action::Say { id, text } = &action {
        return actions::say(global, work, &cards, &history, id, text);
    }
    if let Action::Stop {
        id: Some(id),
        blocked: Some(_),
    } = &action
        && let Ok(execution) = std::env::var("AIGIT_CARD_EXECUTION")
    {
        let card = &cards.items[cards.find(id)?];
        if card.plan.to.is_some() {
            card.expect_executor(Some(&execution), &work.to_string_lossy(), agent.as_deref())?;
        }
    }
    if writing
        && actions::route(
            global,
            &git,
            work,
            &mut cards,
            &history,
            &action,
            vetted.as_deref(),
            &mut lock,
        )?
    {
        return Ok(());
    }
    let mut answer = json!({"ok":true,"errors":cards.errors,"turns_available":history.available});
    let mut lines = Vec::new();
    let created = matches!(action, Action::New { .. });
    if writing {
        let ending = matches!(action, Action::End { .. } | Action::Retry { .. });
        let stopping = matches!(action, Action::Stop { .. });
        let dropping = matches!(action, Action::Drop { .. });
        let done = matches!(action, Action::Done { .. });
        let mut received_stop = false;
        let starting_handoff = if let Action::Start { id, .. } = &action {
            let index = cards.find(id)?;
            let incoming = handoff::progress::awaiting_claim(&cards.items[index]);
            if incoming {
                let main = aigit_plugin_kit::center::request(work, &json!({"op":"main"}))?;
                if let Some(me) = main["machine"].as_str()
                    && relay::stop_in_inbox(&cards, me, &cards.items[index].id)
                {
                    relay::receive(&git, work, &root, &mut cards, me, &history)?;
                    received_stop = true;
                }
            }
            cards.prepare_prerequisites(&git, work, Some(&history))?;
            incoming
        } else {
            false
        };
        if let Action::Continue { id, settings, .. } = &action
            && settings.requested()
        {
            let Some(revision) = resume else {
                return err("changed", "执行机已变化，请重新核对续做配置");
            };
            let index = cards.find(id)?;
            if !std::ptr::eq(cards.worker(&cards.items[index]), &cards.items[index]) {
                return err("changed", "任务卡执行机已经更换");
            }
            let card = &mut cards.items[index];
            card.expect_dispatch(&revision)?;
            if card.moving.is_some() {
                return err("changed", "任务卡正在交接，请等执行机确认");
            }
            settings.apply(&mut card.plan);
        }
        let index = match write(&git, &root, &mut cards, action, agent, work) {
            Ok(index) => index,
            Err(error)
                if starting_handoff && (received_stop || !error.is_code("handoff_waiting")) =>
            {
                let mut saved = Cards::load(&root)?;
                facts::load(&root, &mut saved)?;
                history.collect(&git, work, &mut saved)?;
                facts::publish(&git, &saved, &history)?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        if done {
            cards.finish_manual(&root, work, &history)?;
        }
        cards.settle(&root, Some(&history))?;
        if ending {
            let card = &mut cards.items[index];
            if card.agent.is_none()
                && let Some(agent) = history.worker(card)
            {
                card.agent = Some(agent);
                card.save(&root)?;
            }
        }
        if let Err(error) = history
            .collect(&git, work, &mut cards)
            .and_then(|()| facts::publish(&git, &cards, &history))
        {
            aigit_plugin_kit::warn!(code = error.code, "更新任务卡事实失败：{error}");
        }
        drop(lock);
        let dropped = dropping.then(|| cards.items[index].id.clone());
        let told = assign::notify(&git, work, &cards, dropped.as_slice())?;
        let card = &cards.items[index];
        lines.push(format!(
            "{} {} {}{}",
            card.id,
            card.label(),
            card.plan.headline().unwrap_or_default(),
            wait::line_tag(wait::effective(&cards, card), now())
        ));
        answer["card"] = history.detail(card);
        cards.observe(card, &mut answer["card"]);
        if (stopping || dropping)
            && let Some(note) = told.iter().find_map(|t| t["message"].as_str())
        {
            answer["note"] = json!(note);
            lines.push(note.into());
        }
        answer["told"] = json!(told);
        if let Some(note) = vetted {
            answer["note"] = json!(note);
            lines.push(note);
        }
        if card.active() && card.result.is_some() {
            let note = "结果已记下。改动落到主干后，这张卡自动结束，不用再处理";
            answer["note"] = json!(note);
            lines.push(note.into());
        }
        if !created {
            global.say(answer, lines.join("\n"));
            return Ok(());
        }
        describe_related(&cards, index, false, &mut answer, &mut lines);
    } else {
        history.collect(&git, work, &mut cards)?;
        match action {
            Action::Show {
                id,
                recent,
                full,
                log,
            } => {
                let card = &cards.items[cards.find(&id)?];
                answer["card"] = history.detail(card);
                cards.observe(card, &mut answer["card"]);
                if let Some(hint) = wait::hint(&git, card, &mut None) {
                    answer["card"]["wait_hint"] = json!(hint);
                }
                actions::details(
                    &git,
                    work,
                    &cards,
                    &history,
                    cards.worker(card),
                    relay::Operation::Read { full, log, recent },
                    &mut answer["card"],
                )?;
                lines.push(serde_json::to_string_pretty(&answer["card"])?);
            }
            Action::Ls {
                related: Some(id), ..
            } => describe_related(&cards, cards.find(&id)?, true, &mut answer, &mut lines),
            _ => unreachable!(),
        }
    }
    global.say(answer, lines.join("\n"));
    Ok(())
}

fn describe_related(
    cards: &Cards,
    index: usize,
    all: bool,
    answer: &mut Value,
    lines: &mut Vec<String>,
) {
    let (rows, more) = related::related(cards, index, all);
    answer["related"] = json!(rows);
    answer["more"] = json!(more);
    lines.extend(rows.iter().map(|r| r.display()));
    if more > 0 {
        lines.push(format!(
            "另有 {more} 张，查看用 aigit card ls --related {}",
            cards.items[index].id
        ))
    }
}

fn write(
    git: &Git,
    root: &Path,
    cards: &mut Cards,
    action: Action,
    agent: Option<String>,
    work: &Path,
) -> Result<usize> {
    let dir = &*work.to_string_lossy();
    let execution = std::env::var("AIGIT_CARD_EXECUTION").ok();
    let index = match action {
        Action::New { mut plan, by } => {
            if plan.goal.is_none() {
                return err("usage", "需要 --goal");
            }
            references(cards, &mut plan)?;
            assign::check(git, work, &mut plan)?;
            let id = cards.id()?;
            let main = git.ok(&["rev-parse", git::MAIN_REF])?;
            if plan.to.is_some() {
                let mut card = Card::queue(id, plan, by.or(agent), main);
                card.by_dir = Some(dir.into());
                card.save(root)?;
                cards.items.insert(0, card);
                return Ok(0);
            }
            let current = cards.current(agent.as_deref(), dir);
            let mut card = Card::new(id, plan, agent, dir.into(), main, now());
            if !card.plan.after.is_empty() {
                card.state = State::Waiting;
            }
            if let Some(old) = current {
                cards.items[old].finish(Close::Replaced, None, vec![]);
                cards.items[old].save(root)?;
            }
            cards.items.insert(0, card);
            0
        }
        action => {
            let id = match &action {
                Action::Edit { id, .. }
                | Action::Done { id, .. }
                | Action::Drop { id, .. }
                | Action::Stop { id, .. } => id.as_ref(),
                Action::Retry { id, .. }
                | Action::Continue { id, .. }
                | Action::Start { id, .. }
                | Action::End { id, .. } => Some(id),
                _ => unreachable!(),
            };
            let index = match id {
                Some(id) => cards.find(id)?,
                None => cards
                    .current(agent.as_deref(), dir)
                    .ok_or_else(|| Error::new("not_found", "当前没有开着的任务卡"))?,
            };
            if let Some(machine) = &cards.items[index].machine {
                return err(
                    "remote",
                    format!("任务卡在 {machine} 上，只能在来源机器修改"),
                );
            }
            let card = &cards.items[index];
            if matches!(
                action,
                Action::Start { .. }
                    | Action::End { .. }
                    | Action::Retry { .. }
                    | Action::Done { .. }
            ) && card.plan.to.is_some()
                && !std::ptr::eq(cards.worker(card), card)
            {
                return err("changed", "任务卡已交给更新的执行轮次");
            }
            match &action {
                Action::End { expect, .. }
                | Action::Retry { expect, .. }
                | Action::Start {
                    expect: Some(expect),
                    ..
                } => card.expect_dispatch(expect)?,
                _ => {}
            }
            match &action {
                Action::Start { expect, .. }
                    if !card.here()
                        || !(cards.ready(card) || card.active() && expect.is_some()) =>
                {
                    return err("not_queued", format!("任务卡 {} 还不能在本机开工", card.id));
                }
                Action::End { .. } => {}
                _ if card.closed() => {
                    return err(
                        "closed",
                        "任务卡已经结束，要接着改就发一张带 --follows 的新卡",
                    );
                }
                Action::Continue { .. } if !card.can_resume() => {
                    return err(
                        "not_stopped",
                        "任务卡没有停着，要改方向先用 aigit card stop",
                    );
                }
                _ if card.away() => {
                    return err("remote", "任务卡正在别的机器上做，只能在那边修改");
                }
                Action::Done { .. } if !card.active() => {
                    return err("queued", "只有正在做的任务卡可以写完成结果");
                }
                Action::Edit { plan, .. } if plan.assigns() && !card.dir.is_empty() => {
                    return err("started", "已经开工，不能再改派给谁");
                }
                _ => {}
            }
            match action {
                Action::Edit { mut plan, .. } => {
                    references(cards, &mut plan)?;
                    let assigns = plan.assigns();
                    let manual_edit = plan.goal.is_some()
                        || plan.plan.is_some()
                        || plan.done_when.is_some()
                        || !plan.bounds.is_empty()
                        || !plan.files.is_empty()
                        || !plan.alters.is_empty()
                        || !plan.tests.is_empty();
                    let mut merged = cards.items[index].plan.clone();
                    if !plan.after.is_empty() && cards.items[index].active() {
                        if cards.items[index].here() && execution.is_some() {
                            cards.items[index].expect_executor(
                                execution.as_deref(),
                                dir,
                                agent.as_deref(),
                            )?;
                        }
                        cards.items[index].state = State::Waiting;
                        cards.items[index].execution = None;
                        cards.items[index].launch = None;
                        cards.items[index].result = None;
                    }
                    merged.update(plan);
                    if assigns {
                        assign::check(git, work, &mut merged)?;
                    }
                    cards.items[index].plan = merged;
                    if manual_edit {
                        cards.items[index].auto = false;
                    }
                }
                Action::Done { result, lesson, .. } => {
                    let card = &mut cards.items[index];
                    if card.plan.to.is_some() {
                        card.expect_executor(execution.as_deref(), dir, agent.as_deref())?;
                        if card.agent.is_none() {
                            card.agent = agent;
                        }
                    }
                    card.record_result(result, lesson);
                }
                Action::Drop { result, .. } => {
                    let card = &mut cards.items[index];
                    handoff::progress::drop_unclaimed(card, result.clone());
                    card.finish(Close::Dropped, result, vec![]);
                    card.report_pending &= agent != card.by;
                }
                Action::Stop { blocked, .. } => {
                    let card = &mut cards.items[index];
                    if handoff::progress::stop(card, blocked) {
                        card.report_pending &= agent != card.by;
                    }
                }
                Action::Continue { say, settings, .. } => {
                    let card = &mut cards.items[index];
                    card.resume_only = settings.requested();
                    card.resume(say);
                }
                Action::Retry {
                    wait_reason,
                    check_at,
                    order_at,
                    ..
                } => wait::retry(&mut cards.items[index], wait_reason, check_at, order_at)?,
                Action::Start {
                    at,
                    log,
                    fresh_session,
                    expect,
                    sync_dir,
                    ..
                } => {
                    if expect.is_some() && cards.items[index].dir.is_empty() {
                        dispatch::prepare_dir(cards, Path::new(&at), sync_dir)?;
                    }
                    let card = &mut cards.items[index];
                    if let Err(error) = assign::start(git, card, &at, log, fresh_session) {
                        if handoff::progress::rejected(card) {
                            card.save(root)?;
                        }
                        return Err(error);
                    }
                }
                Action::End {
                    error,
                    dropped,
                    blocked,
                    ..
                } => {
                    let card = &mut cards.items[index];
                    if let Some(reason) = blocked {
                        if !card.closed() && !card.paused() {
                            card.pause(Pause::Blocked, Some(reason));
                        }
                    } else {
                        assign::end(card, error, dropped);
                    }
                }
                _ => unreachable!(),
            }
            index
        }
    };
    cards.items[index].save(root)?;
    cards.invalidate_collected();
    Ok(index)
}

fn references(cards: &Cards, plan: &mut Plan) -> Result<()> {
    for id in plan.after.iter_mut().chain(plan.follows.iter_mut()) {
        *id = cards.items[cards.find(id)?].id.clone();
    }
    Ok(())
}

fn status(global: &Global, git: &Git, cards: &Cards, all_machines: bool) -> Result<()> {
    let reg = register::check(git)?;
    let open = cards
        .items
        .iter()
        .filter(|c| c.machine.is_none() && c.active())
        .collect::<Vec<_>>();
    let at = now();
    let overdue = open
        .iter()
        .filter(|c| {
            c.plan
                .minutes
                .is_some_and(|m| at - c.start > i64::from(m) * 120)
        })
        .map(|c| &c.id)
        .collect::<Vec<_>>();
    let queued = cards
        .items
        .iter()
        .filter(|c| c.machine.is_none() && c.waiting())
        .count();
    let paused = cards
        .items
        .iter()
        .filter(|c| c.machine.is_none() && c.paused())
        .count();
    let mut text = format!(
        "{}，正在做 {} 张，暂停 {paused} 张",
        reg.format_status(),
        open.len()
    );
    if queued > 0 {
        text.push_str(&format!("，排着 {queued} 张"))
    }
    for id in &overdue {
        text.push_str(&format!("\n{id} 已超过预计用时两倍"))
    }
    let mut daemon = None;
    let sent = cards
        .items
        .iter()
        .filter(|c| {
            (c.machine.is_none() || all_machines && cards.visible(c))
                && c.plan.to.is_some()
                && c.end.is_none_or(|end| end > at - 86400)
        })
        .map(|c| {
            let mut row = c.public();
            row["machine"] = json!(c.machine);
            cards.observe(c, &mut row);
            if let Some(hint) = wait::hint(git, c, &mut daemon) {
                row["wait_hint"] = json!(hint);
            }
            row
        })
        .collect::<Vec<_>>();
    global.say(json!({"ok":true,"paused":paused,"sent":sent,"installed":reg.complete,"registration":reg.to_json(),"open":open.len(),"queued":queued,"overdue":overdue,"errors":cards.errors,"alarms":[],"held":[]}),text);
    Ok(())
}

#[derive(Deserialize)]
struct Start {
    protocol: u32,
    agent: String,
    session: String,
    dir: String,
    start: i64,
}

fn opening(git: &Git, root: &Path, work: &Path) -> Result<()> {
    let start: Start = serde_json::from_reader(std::io::stdin().lock())?;
    if start.protocol != 1 {
        return err("protocol", "不支持的请求开头协议");
    }
    let mut cards = Cards::checked(root, work)?;
    let agent = format!("{}/{}", start.agent, start.session);
    let text = if let Some(mut index) = cards.current(Some(&agent), &start.dir) {
        // 派出去的卡开工时还不知道会话，由它的第一次请求认上。
        if cards.items[index].agent.is_none() && cards.items[index].plan.to.is_some() {
            let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
            let id = cards.items[index].id.clone();
            cards = Cards::load(root)?;
            index = cards.find(&id)?;
            let card = &mut cards.items[index];
            if card
                .expect_executor(
                    std::env::var("AIGIT_CARD_EXECUTION").ok().as_deref(),
                    &start.dir,
                    Some(&agent),
                )
                .is_ok()
            {
                card.agent = Some(agent.clone());
                card.save(root)?;
            }
        }
        facts::load(root, &mut cards)?;
        // 没有别的活跃任务时只需本卡标题，省去整次会话与版本查询。
        let has_other = cards
            .items
            .iter()
            .any(|card| card.fresh() && !card.owns(Some(&agent), &start.dir));
        let history = if has_other {
            History::read(git, work)
        } else {
            History::default()
        };
        let mut turns = history
            .turns
            .iter()
            .rev()
            .filter(|t| t.start <= start.start && t.identity() == agent);
        let latest = turns.next();
        let previous = if latest.is_some_and(|t| t.start == start.start) {
            turns.next()
        } else {
            latest
        };
        let since = previous.map_or(start.start, |t| t.start);
        if has_other
            && cards.items.iter().any(|card| {
                card.machine.is_none()
                    && card.fresh()
                    && card.start > since
                    && !card.owns(Some(&agent), &start.dir)
            })
        {
            history.changes(git, work, &mut cards, Some((index, since)))?;
        }
        related::opening(&cards, index, since)
    } else {
        "改任何代码或文件前请先开任务卡：`aigit card new --goal …`（即使是很小的改动；未开卡时改文件也会自动生成任务卡）。只是问答不用写。".into()
    };
    println!("{}", json!({"ok":true,"protocol":1,"text":text}));
    assign::notify(git, work, &cards, &[])?;
    Ok(())
}
