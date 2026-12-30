//! 本机写卡和收到的请求共用同一套状态检查。远端的执行轮次由中继核对。
use crate::{
    Action, assign,
    card::{Card, Cards, Plan},
    handoff::{self, progress},
    relay::Operation,
    state::{Close, State},
};
use aigit_plugin_kit::{Result, aigit, center, err, fsutil, git::Git};
use std::path::Path;

#[derive(Clone, Copy)]
pub struct Caller<'a> {
    pub execution: Option<&'a str>,
    pub dir: &'a str,
    pub agent: Option<&'a str>,
    pub explicit: bool,
}

impl Action {
    pub fn operation(&self) -> Option<(Option<&str>, Operation)> {
        Some(match self {
            Self::Edit { id, plan, .. } => (
                id.as_deref(),
                Operation::Edit {
                    plan: Box::new(plan.clone()),
                },
            ),
            Self::Done {
                id,
                result,
                lesson,
                left,
            } => (
                id.as_deref(),
                Operation::Done {
                    result: result.clone(),
                    lesson: lesson.clone(),
                    left: left.clone(),
                },
            ),
            Self::Drop { id, result } => (
                id.as_deref(),
                Operation::Drop {
                    result: result.clone(),
                    replaced_by: None,
                },
            ),
            Self::Stop { id, blocked } => (
                id.as_deref(),
                Operation::Stop {
                    blocked: blocked.clone(),
                },
            ),
            Self::Continue { id, say, settings } if settings.requested() => (
                Some(id),
                Operation::ResumeConfigured {
                    say: say.clone(),
                    settings: settings.clone(),
                },
            ),
            Self::Continue { id, say, .. } => (Some(id), Operation::Resume { say: say.clone() }),
            Self::Move {
                id,
                on,
                destination,
            } => (
                Some(id),
                Operation::Move {
                    on: on.clone(),
                    destination: destination.requested().then(|| destination.clone()),
                },
            ),
            _ => return None,
        })
    }
}

pub fn apply(
    git: &Git,
    work: &Path,
    cards: &Cards,
    card: &mut Card,
    operation: Operation,
    caller: Option<Caller<'_>>,
) -> Result<Option<String>> {
    if card.closed() {
        return err(
            "closed",
            "任务卡已经结束，要接着改就发一张带 --follows 的新卡",
        );
    }
    let suppress_report = matches!(operation, Operation::Stop { .. } | Operation::Drop { .. });
    let mut note = None;
    match operation {
        Operation::Edit { plan } => note = edit(git, work, cards, card, *plan, caller)?,
        Operation::Done {
            result,
            lesson,
            left,
        } => {
            if !card.active() {
                return err("queued", "只有正在做的任务卡可以写完成结果");
            }
            if card.plan.to.is_some()
                && let Some(caller) = caller.filter(|c| !c.explicit || c.execution.is_some())
            {
                card.expect_executor(caller.execution, caller.dir, caller.agent)?;
                if card.agent.is_none() {
                    card.agent = caller.agent.map(str::to_owned);
                }
            }
            if card.result.as_ref() != Some(&result) || card.lessons != lesson || card.left != left
            {
                card.record_result(result, lesson, left);
                card.revision += 1;
            }
        }
        Operation::Drop {
            result,
            replaced_by: None,
        } => {
            progress::drop_unclaimed(card, result.clone());
            card.finish(Close::Dropped, result, vec![], vec![]);
        }
        Operation::Drop { replaced_by, .. } => {
            // 旧卡停在哪、走不通什么，对接手的人仍有用。
            let result = card.result.take();
            let lessons = std::mem::take(&mut card.lessons);
            let left = std::mem::take(&mut card.left);
            progress::drop_unclaimed(card, result.clone());
            card.finish(Close::Replaced, result, lessons, left);
            card.replaced_by = replaced_by;
        }
        Operation::Stop { blocked } => {
            if !progress::stop(card, blocked) {
                return Ok(None);
            }
        }
        Operation::Resume { ref say } | Operation::ResumeConfigured { ref say, .. } => {
            if !card.can_resume() {
                return err("not_stopped", "这张卡没有暂停或定时等待");
            }
            card.resume_only = card.plan.append.is_some();
            if let Operation::ResumeConfigured { settings, .. } = operation {
                if caller.is_none() {
                    note = settings.prepare(card)?;
                }
                settings.apply(&mut card.plan);
                card.resume_only = true;
            }
            card.resume(say.clone());
        }
        Operation::Move { .. } | Operation::Read { .. } => unreachable!(),
    }
    if suppress_report && let Some(caller) = caller {
        card.report_pending &= caller.agent != card.by.as_deref();
    }
    Ok(note)
}

fn edit(
    git: &Git,
    work: &Path,
    cards: &Cards,
    card: &mut Card,
    mut patch: Plan,
    caller: Option<Caller<'_>>,
) -> Result<Option<String>> {
    if card.moving.is_some() {
        return err("changed", "任务卡正在交接，请等执行机确认");
    }
    crate::references(cards, &mut patch)?;
    let assigns = patch.assigns();
    if card.plan.append.is_some() && assigns {
        return err(
            "usage",
            "追加卡沿用原会话，调整模型请在暂停后用 card continue",
        );
    }
    let after = !patch.after.is_empty();
    let content = patch.goal.is_some()
        || patch.plan.is_some()
        || patch.done_when.is_some()
        || !patch.bounds.is_empty()
        || !patch.files.is_empty()
        || !patch.alters.is_empty()
        || !patch.tests.is_empty();
    let mut merged = card.plan.clone();
    merged.update(patch);
    let mut note = None;
    if assigns {
        if !can_reassign(git, card)? {
            return err(
                "started",
                format!(
                    "任务卡 {} 已开工或已有改动，换机或换宿主请用 aigit card move {} --on <机器> --to <宿主> --model <模型> --effort <强度>，续做时改模型请用 aigit card continue {} --model <模型>",
                    card.id, card.id, card.id
                ),
            );
        }
        note = crate::target::vet(work, &mut merged)?;
        assign::check(git, work, &mut merged)?;
        if card.plan.to.is_none() {
            card.by = card.agent.clone();
            card.by_dir = Some(card.dir.clone());
            card.published = Some(aigit_plugin_kit::now());
        }
        if !card.dir.is_empty() || card.wait.is_some() {
            card.dir.clear();
            card.agent = None;
            card.log = None;
            card.resume(None);
        }
        if merged.on.is_some() {
            // 尚未开工，没有目录或草稿要交接。沿用派工的接单流程。
            card.generation += 1;
            card.assigned_by = None;
        }
    }
    if after && card.active() {
        if card.here() {
            let Some(caller) = caller.filter(|c| c.execution.is_some()) else {
                return err(
                    "started",
                    format!("请先用 aigit card stop {} 停下，再改前置任务", card.id),
                );
            };
            card.expect_executor(caller.execution, caller.dir, caller.agent)?;
        }
        card.state = State::Waiting;
        card.execution = None;
        card.launch = None;
        card.result = None;
        card.left.clear();
    }
    if content {
        card.auto = false;
        if card.plan != merged
            && caller
                .as_ref()
                .is_none_or(|c| c.agent != card.agent.as_deref() || c.agent.is_none())
        {
            card.edit_pending = true;
        }
    }
    if card.plan != merged {
        card.plan = merged;
        card.revision += 1;
    }
    Ok(note)
}

fn can_reassign(git: &Git, card: &Card) -> Result<bool> {
    if card.handoff.is_some() || !(card.waiting() || card.failed_to_launch()) {
        return Ok(false);
    }
    if card.dir.is_empty() {
        return Ok(true);
    }
    let waiting_manual = card.waiting() && card.plan.to.is_none();
    if !(waiting_manual || card.failed_to_launch())
        || handoff::running(git, card)?
        || !card.actual.is_empty()
        || !card.pending.is_empty()
        || !card.landed.is_empty()
        || !card.execution_results.is_empty()
    {
        return Ok(false);
    }
    // 启动失败也可能已经写了文件。核对实际目录，包括未记版本的改动。
    Ok(
        aigit::json(Path::new(&card.dir), &["status", "--record-only", "--json"])
            .is_some_and(|(ok, row)| ok && row["record"]["state"] == "clean"),
    )
}

// 只挂话。相同的键让后一版替换前一版，失败时保留待送标记，等本机下次通知。
pub fn notify(git: &Git, card: &Card) {
    if let Err(error) = deliver(git, card) {
        aigit_plugin_kit::warn!(code = error.code, "任务卡 {} 的修改待送：{error}", card.id);
    }
}

pub fn delivery_lock(root: &Path, id: &str) -> std::path::PathBuf {
    root.join(format!("edit-{id}.lock"))
}

fn deliver(git: &Git, observed: &Card) -> Result<()> {
    let root = git.data_dir.join("card");
    let Some(_delivery) = fsutil::try_lock_exclusive(&delivery_lock(&root, &observed.id))? else {
        return Ok(());
    };
    // 两次同时改卡时，只把当前内容交给会话。先前的一次不能后送覆盖。
    let path = root.join(format!("{}.json", observed.id));
    let card = crate::card::read(&path)?;
    if !card.active() || !card.edit_pending {
        return Ok(());
    }
    let Some((_, session)) = card.agent.as_deref().and_then(|id| id.split_once('/')) else {
        return Ok(());
    };
    let key = format!("card-edit-{}", card.id);
    let mut text = format!("任务卡 {} 已更新，请按新的要求继续。", card.id);
    for (label, value) in [
        ("目标", card.plan.goal.as_deref()),
        ("做法", card.plan.plan.as_deref()),
        ("边界", Some(&*card.plan.bounds.join("、"))),
        ("完成标准", card.plan.done_when.as_deref()),
    ] {
        if let Some(value) = value {
            text.push_str(&format!("\n{label}：{value}"));
        }
    }
    let mut args = vec![
        "agent", "tell", "--key", &key, "--to", session, "--todo", "--text", &text,
    ];
    let mut paths: Vec<_> = card.paths().collect();
    if card.revision == observed.revision && card.execution == observed.execution {
        paths.extend(observed.actual.iter().map(String::as_str));
    }
    paths.sort_unstable();
    paths.dedup();
    for path in paths {
        args.extend(["--path", path]);
    }
    center::command_json(Path::new(&card.dir), &args)?;
    let _lock = fsutil::lock_exclusive(&root.join("write.lock"))?;
    let mut current = crate::card::read(&path)?;
    if current.edit_pending
        && current.revision == card.revision
        && current.execution == card.execution
    {
        current.edit_pending = false;
        current.save(&root)?;
    }
    Ok(())
}
