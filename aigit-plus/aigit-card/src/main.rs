mod assign;
mod card;
mod facts;
mod history;
mod related;
use aigit_plugin_kit::{
    Error, Global, Result,
    aigit::{Point, RegistrationItem, RegistrationSpec, check_registration},
    err, fsutil,
    git::{self, Git},
    now,
};
use card::{Card, Cards, Plan};
use clap::{Parser, Subcommand};
use history::History;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, path::Path};

const KEYS: [(&str, &str); 3] = [
    ("aigit-agent.turnstart.card", "v1"),
    ("aigit-multi.fact.card", "v1:both"),
    ("aigit-multi.factRefresh.card", "60"),
];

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
    /// 停下派出去的卡，在做的 agent 会被结束。改动和会话都留着
    Stop {
        id: String,
    },
    /// 让停着的或没做成的卡在原来的会话里接着做
    Continue {
        id: String,
        /// 补充告诉它的话
        #[arg(long)]
        say: Option<String>,
    },
    Ls {
        #[arg(long)]
        all: bool,
        #[arg(long, conflicts_with = "all")]
        related: Option<String>,
    },
    Show {
        id: String,
        /// 带上做这张卡的会话最近的几句话和几次工具调用，不写条数是各 5 条
        #[arg(long, num_args = 0..=1, default_missing_value = "5")]
        recent: Option<usize>,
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
    },
    /// 派工插件报告 agent 已退出
    #[command(hide = true)]
    End {
        id: String,
        #[arg(long)]
        error: Option<String>,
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
    Uninstall,
    Status,
    #[command(hide = true)]
    AgentTurnStart,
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

fn run(global: &Global, action: Action) -> Result<()> {
    let start = global.start()?;
    let dirs = git::discover_dirs(&start, false)?;
    let git = Git {
        data_dir: dirs.data_dir(),
        common_dir: dirs.common_dir,
        config_error: Some("config"),
    };
    let root = git.data_dir.join("card");
    if matches!(action, Action::Install | Action::Uninstall) {
        return register(global, &git, matches!(action, Action::Install));
    }
    if matches!(action, Action::Status) {
        return status(global, &git, &Cards::load(&root)?);
    }
    if let Action::FollowUp { agent, key, text } = action {
        let answer = assign::follow_up(&git, &start, &root, &agent, &key, &text)?;
        global.say(&answer, &answer);
        return Ok(());
    }
    if matches!(action, Action::Tick) {
        let mut cards = Cards::load(&root)?;
        facts::load(&root, &mut cards)?;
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
            Action::AgentTurnStart
            | Action::New { .. }
            | Action::Edit { id: None, .. }
            | Action::Done { id: None, .. }
            | Action::Drop { id: None, .. },
        ) => return err("not_a_worktree", "请在工作目录中运行"),
        (None, _) => &start,
    };
    if matches!(action, Action::AgentTurnStart) {
        return opening(&git, &root, work);
    }
    let history = History::read(work);
    // 公共 git 目录只供查仓库，不能用继承的 AIGIT_AGENT 认领当前会话。
    let agent = dirs
        .worktree
        .as_deref()
        .and_then(|dir| history.agent(&dir.to_string_lossy()));
    let writing = matches!(
        action,
        Action::New { .. }
            | Action::Edit { .. }
            | Action::Done { .. }
            | Action::Drop { .. }
            | Action::Stop { .. }
            | Action::Continue { .. }
            | Action::Start { .. }
            | Action::End { .. }
    );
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
        vetted = assign::vet(work, &whole)?;
    }
    let lock = if writing {
        fs::create_dir_all(&root)?;
        Some(fsutil::lock_exclusive(&root.join("write.lock"))?)
    } else {
        None
    };
    let mut cards = Cards::load(&root)?;
    facts::load(&root, &mut cards)?;
    let mut answer = json!({"ok":true,"errors":cards.errors,"turns_available":history.available});
    let mut lines = Vec::new();
    let created = matches!(action, Action::New { .. });
    if writing {
        let ending = matches!(action, Action::End { .. });
        let stopping = matches!(action, Action::Stop { .. });
        let dropping = matches!(action, Action::Drop { .. });
        let index = write(&git, &root, &mut cards, action, agent, work)?;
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
            eprintln!("更新任务卡事实失败：{error}");
        }
        drop(lock);
        let dropped = dropping.then(|| cards.items[index].id.clone());
        let told = assign::notify(&git, work, &cards, dropped.as_slice())?;
        let card = &cards.items[index];
        lines.push(format!(
            "{} {} {}",
            card.id,
            card.state,
            card.plan.headline().unwrap_or_default()
        ));
        answer["card"] = history.detail(card);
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
        if card.plan.to.is_some() && card.open() && card.result.is_some() {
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
            Action::Show { id, recent } => {
                let card = &cards.items[cards.find(&id)?];
                answer["card"] = history.detail(card);
                if let Some(last) = recent {
                    answer["card"]["recent"] = assign::recent(work, &history, card, last)?;
                }
                lines.push(serde_json::to_string_pretty(&answer["card"])?);
            }
            Action::Ls {
                related: Some(id), ..
            } => describe_related(&cards, cards.find(&id)?, true, &mut answer, &mut lines),
            Action::Ls { all, .. } => {
                let mut list = Vec::new();
                for card in cards.items.iter().filter(|c| all || !c.ended()) {
                    lines.push(format!(
                        "{} {}{} {} {}{}{}",
                        card.id,
                        card.state,
                        if card.stopped() { " 停着" } else { "" },
                        card.agent
                            .as_deref()
                            .or(card.plan.to.as_deref())
                            .unwrap_or("会话未知"),
                        if card.auto { "自动 " } else { "" },
                        card.plan.headline().unwrap_or("原话未知"),
                        card.location()
                    ));
                    list.push(history.detail(card));
                }
                answer["cards"] = json!(list);
            }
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
            let card = Card::new(id, plan, agent, dir.into(), main, now());
            if let Some(old) = current {
                cards.items[old].finish("replaced", None, vec![]);
                cards.items[old].save(root)?;
            }
            cards.items.insert(0, card);
            0
        }
        action => {
            let id = match &action {
                Action::Edit { id, .. } | Action::Done { id, .. } | Action::Drop { id, .. } => {
                    id.as_ref()
                }
                Action::Stop { id }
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
            match &action {
                Action::Start { .. } | Action::End { .. } => {}
                Action::Stop { .. } | Action::Continue { .. } if card.plan.to.is_none() => {
                    return err("not_dispatched", "这张卡不是派出去的，没有程序可停");
                }
                Action::Continue { .. } if card.state == "failed" => {}
                Action::Continue { .. } if card.ended() => {
                    return err(
                        "closed",
                        "任务卡已经结束，要接着改就发一张带 --follows 的新卡",
                    );
                }
                Action::Continue { .. } if !card.stopped() => {
                    return err(
                        "not_stopped",
                        "任务卡没有停着，要改方向先用 aigit card stop",
                    );
                }
                Action::Continue { .. } => {}
                _ if card.ended() => return err("closed", "任务卡已经结束"),
                Action::Stop { .. } | Action::Drop { .. } => {}
                _ if card.away() => {
                    return err("remote", "任务卡正在别的机器上做，只能在那边修改");
                }
                Action::Done { .. } if card.queued() => {
                    return err("queued", "任务卡还没开工，不做了用 aigit card drop");
                }
                Action::Edit { plan, .. } if plan.assigns() && !card.queued() => {
                    return err("started", "已经开工，不能再改派给谁");
                }
                _ => {}
            }
            match action {
                Action::Edit { mut plan, .. } => {
                    references(cards, &mut plan)?;
                    let assigns = plan.assigns();
                    let mut merged = cards.items[index].plan.clone();
                    merged.update(plan);
                    if assigns {
                        assign::check(git, work, &mut merged)?;
                    }
                    cards.items[index].plan = merged
                }
                Action::Done { result, lesson, .. } => {
                    let card = &mut cards.items[index];
                    if card.plan.to.is_some() {
                        // 派出去的卡等改动落了地，由派工插件收场。
                        card.result = Some(result);
                        card.lessons = lesson;
                    } else {
                        card.finish("done", Some(result), lesson)
                    }
                }
                Action::Drop { result, .. } => {
                    let card = &mut cards.items[index];
                    card.finish("dropped", result, vec![]);
                    card.report_pending &= agent != card.by;
                }
                Action::Stop { .. } => {
                    let card = &mut cards.items[index];
                    if !card.stopped() {
                        card.order(true, None);
                        // 自己叫停的不用再告诉自己。
                        card.report_pending &= agent != card.by;
                    }
                }
                Action::Continue { say, .. } => cards.items[index].order(false, say),
                Action::Start { at, log, .. } => {
                    assign::start(git, &mut cards.items[index], &at, log)?
                }
                Action::End { error, .. } => assign::end(&mut cards.items[index], error),
                _ => unreachable!(),
            }
            index
        }
    };
    cards.items[index].save(root)?;
    Ok(index)
}

fn references(cards: &Cards, plan: &mut Plan) -> Result<()> {
    for id in plan.after.iter_mut().chain(plan.follows.iter_mut()) {
        *id = cards.items[cards.find(id)?].id.clone();
    }
    Ok(())
}

fn register(global: &Global, git: &Git, on: bool) -> Result<()> {
    let result = git.set_registered_points("card", &[Point::Status], on)?;
    let mut changed = false;
    for (key, value) in KEYS {
        if on {
            if git.config_local(key)?.as_deref() != Some(value) {
                git.set_local_config(key, value)?;
                changed = true;
            }
        } else {
            changed |= git.unset_local_config(key)?;
        }
    }
    global.say(
        json!({"ok":true,"installed":on,"changed":changed||result["changed"]==true}),
        if on {
            "已登记任务卡"
        } else {
            "已撤掉任务卡登记"
        },
    );
    Ok(())
}

fn status(global: &Global, git: &Git, cards: &Cards) -> Result<()> {
    let reg = check_registration(
        git,
        &RegistrationSpec {
            plugin: "card",
            items: &[
                RegistrationItem::Point(Point::Status),
                RegistrationItem::ConfigEquals {
                    key: KEYS[0].0,
                    value: KEYS[0].1,
                },
                RegistrationItem::ConfigEquals {
                    key: KEYS[1].0,
                    value: KEYS[1].1,
                },
                RegistrationItem::ConfigEquals {
                    key: KEYS[2].0,
                    value: KEYS[2].1,
                },
            ],
            fix: "aigit card install",
        },
    )?;
    let open = cards.items.iter().filter(|c| c.open()).collect::<Vec<_>>();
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
    let queued = cards.items.iter().filter(|c| c.queued()).count();
    let mut text = format!("{}，开着 {} 张", reg.format_status(), open.len());
    if queued > 0 {
        text.push_str(&format!("，排着 {queued} 张"))
    }
    for id in &overdue {
        text.push_str(&format!("\n{id} 已超过预计用时两倍"))
    }
    let sent = cards
        .items
        .iter()
        .filter(|c| c.plan.to.is_some() && c.end.is_none_or(|end| end > at - 86400))
        .collect::<Vec<_>>();
    global.say(json!({"ok":true,"sent":sent,"installed":reg.complete,"registration":reg.to_json(),"open":open.len(),"queued":queued,"overdue":overdue,"errors":cards.errors,"alarms":[],"held":[]}),text);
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
    let mut cards = Cards::load(root)?;
    let agent = format!("{}/{}", start.agent, start.session);
    let text = if let Some(mut index) = cards.current(Some(&agent), &start.dir) {
        // 派出去的卡开工时还不知道会话，由它的第一次请求认上。
        if cards.items[index].agent.is_none() && cards.items[index].plan.to.is_some() {
            let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
            let id = cards.items[index].id.clone();
            cards = Cards::load(root)?;
            index = cards.find(&id)?;
            let card = &mut cards.items[index];
            if card.open() {
                card.agent = Some(agent.clone());
                card.save(root)?;
            }
        }
        let history = History::read(work);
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
        facts::load(root, &mut cards)?;
        if cards.items.iter().any(|card| {
            card.machine.is_none()
                && card.fresh()
                && card.start > since
                && !card.owns(Some(&agent), &start.dir)
        }) {
            history.changes(git, work, &mut cards, Some((index, since)))?;
        }
        related::opening(&cards, index, since)
    } else {
        "要改文件的话，动手前先写一张任务卡：`aigit card new --goal …`。只是问答不用写。".into()
    };
    println!("{}", json!({"ok":true,"protocol":1,"text":text}));
    assign::notify(git, work, &cards, &[])?;
    Ok(())
}
