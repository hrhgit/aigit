//! 派出去的卡：交给谁、在哪台机器、什么时候能开工。启动 agent 由登记了 `ready` 的插件做。

use crate::{
    card::{Card, Cards, Plan},
    facts,
    history::History,
    state::{Close, Pause, State},
};
use aigit_plugin_kit::{
    Result, aigit, center, err, fsutil,
    git::{self, Git},
    now,
};
use serde_json::{Value, json};
use std::{fs, path::Path};

const READY: &str = r"^aigit-card\.ready\.";

/// 核对派工的几项，把 `--on` 换成机器号。写的就是本机时清掉，按本机的卡处理。
pub fn check(git: &Git, work: &Path, plan: &mut Plan) -> Result<()> {
    if plan.to.is_none() {
        if plan.model.is_some() || plan.effort.is_some() || plan.on.is_some() {
            return err("usage", "--model、--effort、--on 要和 --to 一起用");
        }
        return Ok(());
    }
    if plan.model.is_none() || plan.effort.is_none() {
        return err("usage", "派出去的卡要写明 --model 和 --effort");
    }
    if let Some(name) = plan.on.take() {
        plan.on = machine(work, &name)?;
    }
    if plan.on.is_none() && listeners(git)?.is_empty() {
        return err(
            "no_dispatcher",
            "本机没有登记派工插件，先运行 aigit dispatch install",
        );
    }
    Ok(())
}

/// 发卡前问宿主认不认这个模型和强度，明知不行的不发。要跑宿主程序，得几秒，所以不在锁里做。
/// 宿主答不上，或者它也收没列出的模型，就照发，返回要告诉发卡人的话。
/// 派到别的机器的不核对，那台机器上的宿主可能不一样。
pub fn vet(work: &Path, plan: &Plan) -> Result<Option<String>> {
    let (Some(to), Some(model), Some(effort), None) =
        (&plan.to, &plan.model, &plan.effort, &plan.on)
    else {
        return Ok(None);
    };
    let (_, list) = aigit::json(work, &["agent", "models", to, "--json"]).unwrap_or_default();
    if list["ok"] != true {
        let why = list["message"].as_str().unwrap_or("aigit-agent 没有回答");
        if list["error"] == "host_unavailable" {
            return err("host", format!("不能派给 {to}：{why}"));
        }
        return Ok(Some(format!("没能核对模型和思考强度：{why}")));
    }
    let models = list["models"].as_array().cloned().unwrap_or_default();
    let Some(found) = models.iter().find(|m| m["model"] == **model) else {
        if list["complete"] != true {
            return Ok(Some(format!(
                "{to} 没有列出模型 {model}，写错的话开工时才会报错"
            )));
        }
        let names: Vec<_> = models.iter().filter_map(|m| m["model"].as_str()).collect();
        return err(
            "model",
            format!("{to} 没有模型 {model}，现有：{}", names.join("、")),
        );
    };
    let efforts: Vec<_> = found["efforts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !efforts.is_empty() && !efforts.contains(&effort.as_str()) {
        return err(
            "effort",
            format!(
                "{model} 没有思考强度 {effort}，可用：{}",
                efforts.join("、")
            ),
        );
    }
    Ok(None)
}

fn machine(work: &Path, name: &str) -> Result<Option<String>> {
    let me = center::request(work, &json!({"op":"main"}))?["machine"].clone();
    if me == name {
        return Ok(None);
    }
    let Some((true, status)) = aigit::json(work, &["multi", "status", "--json"]) else {
        return err("no_multi", "指定机器要先启用多机同步，见 aigit multi");
    };
    let all = status["machines"].as_array().cloned().unwrap_or_default();
    let hits = all
        .iter()
        .filter(|m| {
            m["name"] == name
                || name.len() >= 4 && m["machine"].as_str().is_some_and(|id| id.starts_with(name))
        })
        .collect::<Vec<_>>();
    let [hit] = hits[..] else {
        let names = all
            .iter()
            .filter_map(|m| m["name"].as_str())
            .collect::<Vec<_>>();
        return err(
            "machine",
            format!(
                "{} {name}，现有：{}",
                if hits.is_empty() {
                    "找不到机器"
                } else {
                    "不止一台机器叫"
                },
                names.join("、")
            ),
        );
    };
    if hit["machine"] == me {
        return Ok(None);
    }
    if !hit["facts"]
        .as_array()
        .is_some_and(|facts| facts.iter().any(|f| f == "card"))
    {
        return err("no_card", format!("机器 {name} 还没装任务卡，收不到这张卡"));
    }
    Ok(hit["machine"].as_str().map(str::to_owned))
}

fn listeners(git: &Git) -> Result<Vec<String>> {
    Ok(git
        .config_regexp(READY)?
        .into_iter()
        .filter(|(_, version)| version == "v1")
        .filter_map(|(key, _)| key.rsplit('.').next().map(str::to_owned))
        .collect())
}

/// 该有 agent 在本机做的卡：要等的都做完了的，和已经开工还没收场的。后一种在跑不在跑这里不知道，
/// 由派工插件核对，中断了就接着做。
fn ready(cards: &Cards) -> Vec<&str> {
    cards
        .items
        .iter()
        .filter(|c| c.here())
        .filter(|c| c.active() || cards.ready(c))
        .map(|c| c.id.as_str())
        .collect()
}

/// 给宿主的消息开新卡，给已派出会话的消息沿用原目录和会话。
/// 在写锁内按收件人和消息号去重，回包丢失后重试也只会开一张卡。
pub fn follow_up(
    git: &Git,
    work: &Path,
    root: &Path,
    agent: &str,
    key: &str,
    text: &str,
) -> Result<Value> {
    fs::create_dir_all(root)?;
    let lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut cards = Cards::load(root)?;
    let resume = agent.contains('/');
    let id = if let Some(card) = cards.items.iter().find(|c| {
        let recipient = if resume { &c.agent } else { &c.plan.to };
        c.message.as_deref() == Some(key) && recipient.as_deref() == Some(agent)
    }) {
        card.id.clone()
    } else {
        let id = cards.id()?;
        let plan = Plan {
            goal: Some(text.into()),
            to: Some(agent.into()),
            ..Plan::default()
        };
        let mut card = if resume {
            let Some(previous) = cards
                .items
                .iter()
                .find(|c| c.agent.as_deref() == Some(agent) && c.here() && c.done())
            else {
                return Ok(json!({"ok":true,"card":null}));
            };
            let plan = Plan {
                to: previous.plan.to.clone(),
                model: previous.plan.model.clone(),
                effort: previous.plan.effort.clone(),
                bounds: previous.plan.bounds.clone(),
                ..plan
            };
            let mut follow = Card::queue(id.clone(), plan, None, previous.main.clone());
            follow.agent = previous.agent.clone();
            follow.dir = previous.dir.clone();
            follow
        } else {
            let main = git.ok(&["rev-parse", git::MAIN_REF])?;
            Card::queue(id.clone(), plan, None, main)
        };
        card.message = Some(key.into());
        card.save(root)?;
        cards.items.push(card);
        id
    };
    drop(lock);
    notify_ready(git, work, &cards, &[])?;
    Ok(json!({"ok":true,"card":id}))
}

/// 把该做的和该停的告诉登记的插件。每次给出全部，已经在做、已经停下的由对方跳过。
/// `dropped` 是刚放弃的，还在做的话也要停。
pub fn notify(git: &Git, work: &Path, cards: &Cards, dropped: &[String]) -> Result<Vec<Value>> {
    for card in cards
        .items
        .iter()
        .filter(|c| c.report_pending && c.machine.is_none())
    {
        if let Err(error) = report(git, work, cards, card) {
            eprintln!("任务卡 {} 的结果待重试：{error}", card.id);
        }
    }
    notify_ready(git, work, cards, dropped)
}

fn notify_ready(git: &Git, work: &Path, cards: &Cards, dropped: &[String]) -> Result<Vec<Value>> {
    let ids = ready(cards);
    let stopped = cards
        .items
        .iter()
        .filter(|c| c.here() && c.state == State::Paused(Pause::Stopped));
    let stop: Vec<_> = stopped.map(|c| &c.id).chain(dropped).collect();
    if ids.is_empty() && stop.is_empty() {
        return Ok(vec![]);
    }
    let input = json!({"protocol":1,"cards":ids,"stop":stop}).to_string();
    let mut told = vec![];
    for name in listeners(git)? {
        let out = aigit::run(
            work,
            &[&name, "cards-ready", "--json"],
            Some(input.as_bytes()),
        );
        let answer = out
            .as_ref()
            .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
            .unwrap_or_default();
        let ok = out.is_some_and(|o| o.status.success()) && answer["ok"] == true;
        if !ok {
            eprintln!("派工插件 {name} 没有接下任务卡：{}", answer["message"]);
        }
        told.push(json!({"name":name,"ok":ok,"message":answer["message"]}));
    }
    Ok(told)
}

/// 收到别的机器的卡以后：指定给本机的接过来，派出去的对上那边的进展。
pub fn exchange(git: &Git, work: &Path, root: &Path, me: &str) -> Result<()> {
    let lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut cards = Cards::load(root)?;
    facts::load(root, &mut cards)?;
    let dropped = obey(root, &mut cards, me)?;
    adopt(git, root, &mut cards, me)?;
    follow(root, &mut cards)?;
    cards.settle(root)?;
    drop(lock);
    notify(git, work, &cards, &dropped)?;
    Ok(())
}

/// 发卡的机器叫停、叫继续或放弃了，接手的这张照办。返回放弃的。
fn obey(root: &Path, cards: &mut Cards, me: &str) -> Result<Vec<String>> {
    let mut dropped = vec![];
    for i in 0..cards.items.len() {
        let card = &cards.items[i];
        if card.machine.is_some() {
            continue;
        }
        let Some(there) = cards.items.iter().find(|c| {
            c.machine.is_some()
                && c.plan.on.as_deref() == Some(me)
                && card.plan.follows.as_ref() == Some(&c.id)
        }) else {
            continue;
        };
        if card.closed() {
            continue;
        }
        let drop = there.state == State::Closed(Close::Dropped);
        let newer = there.ordered_at() > card.ordered_at();
        let (order, result, state) = (there.order.clone(), there.result.clone(), there.state);
        let card = &mut cards.items[i];
        if drop {
            card.finish(Close::Dropped, result, vec![]);
            dropped.push(card.id.clone());
        } else if let Some(order) = order.filter(|_| newer) {
            card.order = Some(order);
            card.state = match state {
                State::Paused(_) => state,
                _ => State::Waiting,
            };
            card.result = if card.paused() { result } else { None };
            card.mark_report();
        } else {
            continue;
        }
        card.save(root)?;
    }
    Ok(dropped)
}

/// 每张卡只由一台机器写，所以接手的一方开一张接着它的新卡。
fn adopt(git: &Git, root: &Path, cards: &mut Cards, me: &str) -> Result<()> {
    let mut plans = vec![];
    for card in &cards.items {
        let taken = |c: &Card| c.machine.is_none() && c.plan.follows.as_ref() == Some(&card.id);
        if card.machine.is_some()
            && card.waiting()
            && card.plan.on.as_deref() == Some(me)
            && !cards.items.iter().any(taken)
        {
            let mut plan = card.plan.clone();
            plan.on = None;
            plan.follows = Some(card.id.clone());
            plans.push((plan, card.by.clone(), card.order.clone()));
        }
    }
    for (plan, by, order) in plans {
        let main = git.ok(&["rev-parse", git::MAIN_REF])?;
        let mut card = Card::queue(cards.id()?, plan, by, main);
        card.order = order;
        card.save(root)?;
        cards.items.push(card);
    }
    Ok(())
}

fn follow(root: &Path, cards: &mut Cards) -> Result<()> {
    for i in 0..cards.items.len() {
        let card = &cards.items[i];
        if card.machine.is_some() || card.plan.on.is_none() || card.closed() {
            continue;
        }
        let Some(there) = cards.items.iter().find(|c| {
            c.machine.is_some()
                && c.machine == card.plan.on
                && c.plan.follows.as_ref() == Some(&card.id)
        }) else {
            continue;
        };
        // 那边还没看到这边最后说的，它的状态是旧的。那边自己叫停或叫继续的，这边跟上。
        let newer = there.ordered_at() > card.ordered_at();
        if !there.closed()
            && (there.ordered_at() < card.ordered_at()
                || !newer && there.state == card.state && there.result == card.result)
        {
            continue;
        }
        let order = there.order.clone();
        let (state, start, end) = (there.state, there.start, there.end);
        let (result, lessons) = (there.result.clone(), there.lessons.clone());
        let card = &mut cards.items[i];
        card.order = order;
        card.state = state;
        card.start = start;
        card.end = end;
        card.result = result;
        card.lessons = lessons;
        card.mark_report();
        // 这边叫停的，那边照办了不用再说一遍。
        card.report_pending &= newer || card.closed();
        card.save(root)?;
    }
    Ok(())
}

/// 送话期间不持写锁。发卡人若也是派出去的，程序已经退出时走同一条后续消息路径。
fn report(git: &Git, work: &Path, cards: &Cards, card: &Card) -> Result<()> {
    let root = git.data_dir.join("card");
    send_result(work, cards, card)?;
    let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut cards = Cards::load(&root)?;
    let index = cards.find(&card.id)?;
    let current = &mut cards.items[index];
    if current.report_pending
        && current.state == card.state
        && current.ordered_at() == card.ordered_at()
        && current.result == card.result
    {
        current.report_pending = false;
        current.save(&root)?;
    }
    Ok(())
}

fn send_result(work: &Path, cards: &Cards, card: &Card) -> Result<()> {
    let again = format!("。要接着做用 `aigit card continue {}`", card.id);
    let follows = format!("。要接着改就发一张带 `--follows {}` 的新卡", card.id);
    let (outcome, next) = match card.state {
        State::Closed(Close::Done) => ("做完了", follows),
        State::Closed(Close::Dropped) => ("被放弃了", follows),
        State::Closed(Close::Replaced) => ("被替换了", follows),
        State::Paused(Pause::Failed) => ("没做成", again),
        State::Paused(Pause::Blocked) => ("做不下去了", again),
        State::Paused(Pause::Stopped) => ("被停下了", again),
        _ => return Ok(()),
    };
    let (Some((_, session)), Some(dir)) = (
        card.by.as_deref().and_then(|by| by.split_once('/')),
        card.by_dir.as_deref(),
    ) else {
        return Ok(());
    };
    let status = center::command_json(work, &["agent", "status", "--json"])?;
    let gone = status["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|d| d["dir"] == *dir && d["session"] == *session && !d["session_ended"].is_null());
    if gone
        && !cards
            .items
            .iter()
            .any(|c| c.plan.to.is_some() && c.agent == card.by)
    {
        return Ok(());
    }
    if !Path::new(dir).is_dir() {
        return Ok(());
    }
    let result: String = card
        .result
        .as_deref()
        .unwrap_or("没写结果")
        .chars()
        .take(1000)
        .collect();
    let text = format!(
        "你派出去的任务卡 {id}（{goal}）{outcome}：{result}\n先核对再用：`aigit card show {id}` 看改动和落地提交，加 `--recent` 看它最后怎么做的{next}。",
        id = card.id,
        goal = card.plan.headline().unwrap_or_default(),
    );
    let key = format!("card-{}", card.id);
    let args = [
        "agent", "tell", "--key", &key, "--to", session, "--todo", "--text", &text,
    ];
    center::command_json(Path::new(dir), &args)?;
    Ok(())
}

/// 做这张卡的会话最近的记录，由 aigit-agent 从宿主存的会话里读。
pub fn recent(work: &Path, history: &History, card: &Card, last: usize) -> Result<Value> {
    if card.machine.is_some() || card.away() {
        return err("remote", "会话在别的机器上，这里读不到它的记录");
    }
    let worker = history.worker(card);
    let Some((host, session)) = worker.as_deref().and_then(|a| a.split_once('/')) else {
        return err("no_session", "还不知道是哪个会话在做这张卡");
    };
    let last = last.to_string();
    let args = ["agent", "recent", host, session, "--last", &last, "--json"];
    let (_, answer) = aigit::json(work, &args).unwrap_or_default();
    if answer["ok"] != true {
        let why = answer["message"].as_str().unwrap_or("aigit-agent 没有回答");
        return err("recent", format!("读不到会话记录：{why}"));
    }
    Ok(answer["recent"].clone())
}

/// 派工插件认领一张排着的卡。只有一个能成，别的得到 `not_queued`。
pub fn start(git: &Git, card: &mut Card, dir: &str, log: Option<String>) -> Result<()> {
    let dir = fs::canonicalize(dir)?;
    let dir = aigit_plugin_kit::platform::normalize_windows_verbatim(&dir.to_string_lossy());
    if card.dir.is_empty() || card.message.is_some() && card.log.is_none() {
        card.dir = dir;
        card.main = git.ok(&["rev-parse", git::MAIN_REF])?;
        card.start = now();
    } else if card.dir != dir {
        return err("dir", "继续时要使用原工作目录");
    }
    card.state = State::Active;
    card.log = log;
    Ok(())
}

/// 派工插件收场。agent 自己写的结果留着，没做成的原因接在后面。
pub fn end(card: &mut Card, error: Option<String>, dropped: Option<String>) {
    if !card.here() || card.closed() || card.paused() {
        return;
    }
    let failed = error.is_some();
    let abandoned = dropped.is_some();
    let parts = [card.result.take(), error.or(dropped)];
    let result = parts.into_iter().flatten().collect::<Vec<_>>().join("\n");
    let result = (!result.is_empty()).then_some(result);
    if failed {
        card.pause(Pause::Failed, result);
    } else {
        let lessons = std::mem::take(&mut card.lessons);
        let reason = if abandoned {
            Close::Dropped
        } else {
            Close::Done
        };
        card.finish(reason, result, lessons);
    }
}
