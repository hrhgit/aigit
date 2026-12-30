//! 规则保存在发起机。每次命中开独立派工卡，原卡的收场、重试和报信照常工作。
mod condition;
use crate::{
    assign,
    card::{Card, Cards, Plan},
    create, facts,
    history::History,
};
use aigit_plugin_kit::{Error, Global, Result, center, err, fsutil, git::Git, now};
use clap::Subcommand;
use condition::{Condition, Options};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Command {
    /// 保存派工模板。后台按条件开新卡
    New(Box<Template>),
    /// 查看条件、模板、上次开卡和累计次数
    Ls,
    /// 暂停监听
    Stop { id: String },
    /// 恢复监听
    Continue { id: String },
    /// 删除规则，保留已开出的卡
    Drop { id: String },
    /// 立即核对一次本仓库的规则
    Check,
}

#[derive(clap::Args)]
pub struct Template {
    #[command(flatten)]
    plan: Plan,
    #[command(flatten)]
    when: Options,
    /// 只启动一次，触发后保留记录
    #[arg(long)]
    once: bool,
    /// 每次交给已有派工会话
    #[arg(long, conflicts_with_all = ["to", "on", "model", "effort", "speed", "follows"])]
    append: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Origin {
    rule: String,
    number: u64,
    key: String,
    reason: String,
    at: i64,
}

#[derive(Serialize, Deserialize)]
struct Rule {
    id: String,
    condition: Condition,
    once: bool,
    paused: bool,
    plan: Plan,
    append: Option<String>,
    work: PathBuf,
    by: Option<String>,
    count: u64,
    last_card: Option<String>,
    last_at: Option<i64>,
    seen: BTreeSet<String>,
}
impl Rule {
    fn active(&self) -> bool {
        !self.paused && !(self.once && self.count > 0)
    }
    fn summary(&self) -> Value {
        let mut value = json!(self);
        value.as_object_mut().unwrap().remove("seen");
        value["active"] = json!(self.active());
        value
    }
    fn record(&mut self, card: &Card, origin: &Origin) {
        self.count = origin.number;
        self.last_card = Some(card.id.clone());
        self.last_at = Some(origin.at);
        match &mut self.condition {
            Condition::Clock {
                at,
                every: Some(interval),
            } => {
                // 错过多个周期只补一张，下一次仍按原定时间计算。
                let step = i128::from(*interval);
                let elapsed = i128::from(origin.at) - i128::from(*at);
                let next = i128::from(*at) + (elapsed.div_euclid(step) + 1) * step;
                if let Ok(next) = i64::try_from(next) {
                    *at = next
                } else {
                    self.paused = true
                }
            }
            _ => {
                self.seen.insert(origin.key.clone());
            }
        }
    }
}
fn path(root: &Path) -> PathBuf {
    root.join("watch/rules.json")
}
fn load(root: &Path) -> Result<Vec<Rule>> {
    match fs::read(path(root)) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.into()),
    }
}
fn save(root: &Path, rules: &[Rule]) -> Result<()> {
    fs::create_dir_all(root.join("watch"))?;
    fsutil::write_atomic(&path(root), &serde_json::to_vec(rules)?, true, true)?;
    Ok(())
}
fn list(global: &Global, rules: &[Rule]) {
    let mut lines = Vec::new();
    for rule in rules {
        let state = if rule.paused {
            "暂停"
        } else if rule.active() {
            "监听中"
        } else {
            "已结束"
        };
        lines.push(format!(
            "{} {state} {} · {} · 已开 {} 张，最近 {}",
            rule.id,
            rule.plan.headline().unwrap_or_default(),
            rule.condition.label(),
            rule.count,
            rule.last_card.as_deref().unwrap_or("无")
        ));
    }
    if lines.is_empty() {
        lines.push("还没有自动派工规则".to_owned())
    }
    global.say(
        json!({"ok":true,"rules":rules.iter().map(Rule::summary).collect::<Vec<_>>()}),
        lines.join("\n"),
    );
}

fn build_rule(
    git: &Git,
    root: &Path,
    work: Option<&Path>,
    rules: &[Rule],
    args: Template,
) -> Result<Rule> {
    let Template {
        mut plan,
        when,
        once,
        append,
    } = args;
    let work = work.ok_or_else(|| Error::new("not_a_worktree", "请在工作目录里设置自动派工"))?;
    if plan.headline().is_none_or(str::is_empty) || (plan.to.is_none() && append.is_none()) {
        return err(
            "usage",
            "需要 --goal 和派工配置 --to、--model、--effort，或指定 --append",
        );
    }
    let mut cards = Cards::load(root)?;
    facts::load(root, &mut cards)?;
    crate::references(&cards, &mut plan)?;
    let append = if let Some(id) = append {
        let mut probe = plan.clone();
        crate::append::prepare(&cards, &id, &mut probe)?;
        assign::check(git, work, &mut probe)?;
        Some(cards.items[cards.find(&id)?].id.clone())
    } else {
        assign::check(git, work, &mut plan)?;
        None
    };
    let condition = when.resolve(&cards)?;
    let mut seen = BTreeSet::new();
    if matches!(&condition, Condition::Completed { card } if card == "*") {
        seen.extend(
            cards
                .items
                .iter()
                .filter(|c| c.done() && c.plan.watch.is_none())
                .map(|c| c.id.clone()),
        );
    }
    let by = aigit_plugin_kit::aigit::identity::current_agent(work, None);
    let id = loop {
        let id = cards.id()?;
        if !rules.iter().any(|r| r.id == id) {
            break id;
        }
    };
    let rule = Rule {
        id,
        once: once || condition.single(),
        condition,
        paused: false,
        plan,
        append,
        work: work.into(),
        by,
        count: 0,
        last_card: None,
        last_at: None,
        seen,
    };

    Ok(rule)
}

pub fn run(
    global: &Global,
    git: &Git,
    root: &Path,
    work: Option<&Path>,
    mut command: Command,
) -> Result<()> {
    if matches!(command, Command::Ls) {
        list(global, &load(root)?);
        return Ok(());
    }
    if matches!(command, Command::Check) {
        let mut cards = Cards::checked(root, &git.common_dir)?;
        facts::load(root, &mut cards)?;
        let result = check(git, root, &mut cards);
        cards.prepare_prerequisites(git, &git.common_dir, None)?;
        let told = assign::notify(git, &git.common_dir, &cards, &[])?;
        let created = result?;
        global.say(
            json!({"ok":true,"created":created,"told":told}),
            format!("已开 {} 张卡 {}", created.len(), created.join("、")),
        );
        return Ok(());
    }
    if let Command::New(template) = &mut command {
        let work =
            work.ok_or_else(|| Error::new("not_a_worktree", "请在工作目录里设置自动派工"))?;
        crate::aliases::expand(git, &mut template.plan)?;
        crate::target::vet(work, &mut template.plan)?;
    }
    fs::create_dir_all(root)?;
    let lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut rules = load(root)?;
    let removing = matches!(command, Command::Drop { .. });
    let (row, line) = match command {
        Command::New(template) => {
            let rule = build_rule(git, root, work, &rules, *template)?;
            let line = format!(
                "{} 已登记 · {} · {}",
                rule.id,
                rule.condition.label(),
                if rule.once { "一次" } else { "持续监听" }
            );
            let row = rule.summary();
            rules.push(rule);
            (row, line)
        }
        Command::Stop { ref id } | Command::Continue { ref id } | Command::Drop { ref id } => {
            let index = rules
                .iter()
                .position(|r| r.id == *id)
                .ok_or_else(|| Error::new("not_found", "找不到这条规则"))?;
            if matches!(command, Command::Drop { .. }) {
                (rules.remove(index).summary(), format!("已删除规则 {id}"))
            } else {
                let rule = &mut rules[index];
                if rule.once && rule.count > 0 {
                    return err("closed", "这条一次性规则已执行");
                }
                rule.paused = matches!(command, Command::Stop { .. });
                (
                    rule.summary(),
                    format!(
                        "{} {id}",
                        if rule.paused {
                            "已暂停"
                        } else {
                            "已恢复"
                        }
                    ),
                )
            }
        }
        _ => unreachable!(),
    };
    save(root, &rules)?;
    drop(lock);
    let mut answer = json!({"ok":true,"rule":row});
    let mut text = line;
    if row["active"] == true && !removing && !crate::wait::daemon_running(git) {
        let hint = "要自动检查，请在本仓库运行 aigit daemon install";
        answer["hint"] = json!(hint);
        text.push_str(&format!("\n{hint}"));
    }
    global.say(answer, text);
    Ok(())
}

fn failures(git: &Git) -> Result<Vec<Value>> {
    let mut reply = center::command_json(&git.common_dir, &["test", "status", "--json"])?;
    match reply["failures"].take() {
        Value::Array(rows) => Ok(rows),
        _ => err("protocol", "测试状态缺少 failures"),
    }
}

pub fn check(git: &Git, root: &Path, cards: &mut Cards) -> Result<Vec<String>> {
    let snapshot = load(root)?;
    if !snapshot.iter().any(Rule::active) {
        return Ok(vec![]);
    }
    // 测试插件在卡写锁外只查一次。核对写入时重新读取规则与卡。
    let tests: BTreeSet<_> = snapshot
        .iter()
        .filter(|r| r.active() && matches!(r.condition, Condition::TestFailed { .. }))
        .map(|r| &r.id)
        .collect();
    let result = if tests.is_empty() {
        Ok(vec![])
    } else {
        failures(git)
    };
    let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut rules = load(root)?;
    *cards = Cards::load(root)?;
    facts::load(root, cards)?;
    let at = now();
    let mut dirty = false;
    let mut created = vec![];
    let mut errors = vec![];
    // 一批开出的卡可能在保存规则进度前中断。按编号顺序补齐全部记录。
    let mut by_rule: HashMap<_, _> = rules
        .iter_mut()
        .map(|rule| (rule.id.clone(), rule))
        .collect();
    let mut missing = Vec::new();
    for card in &cards.items {
        if card.machine.is_none()
            && let Some(origin) = &card.plan.watch
            && by_rule
                .get(&origin.rule)
                .is_some_and(|rule| origin.number > rule.count)
        {
            missing.push((card, origin));
        }
    }
    missing.sort_unstable_by_key(|(_, origin)| origin.number);
    for (card, origin) in missing {
        if let Some(rule) = by_rule.get_mut(&origin.rule) {
            rule.record(card, origin);
            dirty = true;
        }
    }
    for rule in &mut rules {
        if !rule.active() {
            continue;
        }
        if matches!(rule.condition, Condition::TestFailed { .. })
            && (!tests.contains(&rule.id)
                || result.is_err()
                || !snapshot.iter().any(|before| {
                    before.id == rule.id && before.count == rule.count && before.seen == rule.seen
                }))
        {
            continue;
        }
        let before = rule.seen.len();
        let events = rule.condition.events(
            cards,
            result.as_deref().unwrap_or_default(),
            at,
            &mut rule.seen,
        );
        dirty |= before != rule.seen.len();
        for event in events {
            let origin = Origin {
                rule: rule.id.clone(),
                number: rule.count + 1,
                key: event.key,
                reason: event.reason,
                at,
            };
            let mut plan = rule.plan.clone();
            plan.watch = Some(origin.clone());
            let new = create::New {
                plan,
                by: rule.by.clone(),
                replaces: None,
                append: rule.append.clone(),
            };
            match create::write(git, root, cards, new, None, &rule.work) {
                Ok((index, _)) => {
                    let card = &cards.items[index];
                    rule.record(card, &origin);
                    created.push(card.id.clone());
                    dirty = true;
                    if rule.once {
                        break;
                    }
                }
                Err(e) => {
                    errors.push(format!("规则 {}：{e}", rule.id));
                    break;
                }
            }
        }
    }
    if dirty {
        let history = History::read(git, &git.common_dir);
        cards.settle(root, Some(&history))?;
        history.collect(git, &git.common_dir, cards)?;
        facts::publish(git, cards, &history)?;
        save(root, &rules)?;
    }
    result?;
    if !errors.is_empty() {
        return err("watch", errors.join("\n"));
    }
    Ok(created)
}
