//! Cut the tests an `exec` asks for down to what this directory's changes need.
//!
//! Agents tend to ask for everything. Unless `aigit-test.narrow` is off, a wide
//! request is run for the changed packages only and the answer says what was
//! left out. Everything in doubt runs as it was asked for.

mod cargo;

use crate::local::workspace::Changes;
use crate::packages::{Affected, Scope, Why, Workspace};
use crate::{Result, err, git::Repo, schedule};
use aigit_plugin_kit::{fsutil, git::Git, note};
use serde::Serialize;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

/// Naming more packages than this asks for "everything", not for each of them.
/// Nine out of ten landings change no more than this.
const MANY: usize = 5;

/// How many packages to name in a sentence.
const NAMES: usize = 10;

pub enum Plan {
    AsAsked,
    /// Run this instead.
    Instead(Vec<OsString>, Cut),
    Nothing(Cut),
}

/// What was left out, and why.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Cut {
    /// The changed packages of this directory, asked for or not.
    changed: Vec<String>,
    tested: Vec<String>,
    /// Asked for and possibly affected. Left to the trunk tests.
    left: Vec<Affected>,
    /// Asked for, with nothing to do with the changes.
    unrelated: Vec<String>,
}

/// Lets the agent plugin tell what a command really covered. Its words alone
/// would make a narrowed run look like a pass of everything.
#[derive(Serialize)]
struct Receipt<'a> {
    run_id: String,
    asked: Vec<String>,
    /// Nothing ran when this is null.
    ran: Option<&'a [String]>,
}

pub fn plan(dir: &Path, argv: &[OsString], full: Option<&str>) -> Result<Plan> {
    // The outermost command decided for the ones it starts.
    let on = !schedule::nested()
        && Git::discover(dir, false)
            .and_then(|git| git.config_bool("aigit-test.narrow", true))
            .unwrap_or(false);
    if !on {
        return Ok(Plan::AsAsked);
    }
    if let Some(reason) = full {
        if reason.trim().is_empty() {
            return err("usage", "--full 要写明为什么这次要照原样全跑");
        }
        note!("narrow_full", "照原样跑，理由：{reason}");
        return Ok(Plan::AsAsked);
    }
    let tests = match cargo::read(argv) {
        cargo::Asked::NoTests => return Ok(Plan::AsAsked),
        cargo::Asked::Tests(tests) if tests.named => return Ok(Plan::AsAsked),
        cargo::Asked::Tests(tests) => tests,
        cargo::Asked::Unreadable => {
            let program = argv.first().map(Path::new).and_then(Path::file_name);
            let program = program.unwrap_or_default().to_string_lossy();
            note!("narrow_unreadable", "看不出要测哪些包，照原样跑：{program}");
            return Ok(Plan::AsAsked);
        }
    };
    match narrow(dir, argv, &tests) {
        Ok(plan) => Ok(plan),
        Err(e) => {
            note!(e.code, "没法缩小测试范围，照原样跑：{e}");
            Ok(Plan::AsAsked)
        }
    }
}

fn narrow(dir: &Path, argv: &[OsString], tests: &cargo::Tests) -> Result<Plan> {
    let repo = Repo::discover(dir)?;
    if let Ok(card) = std::env::var("AIGIT_CARD_ID")
        && crate::repair::works_on(&repo, &card)?
    {
        note!("narrow_repair", "任务卡 {card} 在修主干的失败，照原样跑");
        return Ok(Plan::AsAsked);
    }
    let changes = Changes::load(&repo, dir)?;
    let Some(mut workspace) = Workspace::load(&changes.root)? else {
        return err("no_workspace", "工作目录根不是 Cargo 工作区");
    };
    // Cargo itself explains a package that does not exist.
    let Some(asked) = tests.packages(&workspace, dir) else {
        return Ok(Plan::AsAsked);
    };
    let asked: Vec<String> = asked.into_iter().collect();
    let all = asked.len() == workspace.names().count() && !tests.picks_targets();
    let wide = asked.len() > MANY || (all && asked.len() > 1);
    let scope = workspace.scope(&changes.paths)?;
    let Some(cut) = cut(asked, wide, scope) else {
        return Ok(Plan::AsAsked);
    };
    let instead = if cut.tested.is_empty() {
        None
    } else if tests.features {
        note!("narrow_unreadable", "指定了 --features，照原样跑");
        return Ok(Plan::AsAsked);
    } else {
        Some(tests.only(&workspace, &cut.tested))
    };
    let text = |argv: &[OsString]| -> Vec<String> {
        let words = argv.iter().map(|arg| arg.to_string_lossy().into_owned());
        words.collect()
    };
    let ran = instead.as_deref().map(text);
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    fsutil::write_private_atomic(
        &changes.git_dir.join("aigit-test-exec.json"),
        &serde_json::to_vec(&Receipt {
            run_id: format!("{}-{}", std::process::id(), at.as_nanos()),
            asked: text(argv),
            ran: ran.as_deref(),
        })?,
        false,
        false,
    )?;
    note!("narrowed", "{}", cut.before());
    Ok(match instead {
        Some(argv) => Plan::Instead(argv, cut),
        None => Plan::Nothing(cut),
    })
}

/// `None` when everything asked for is worth running.
fn cut(asked: Vec<String>, wide: bool, scope: Scope) -> Option<Cut> {
    // A change to how everything is built concerns no package in particular.
    if scope.changed.is_empty() && scope.affected.iter().any(|a| a.why == Why::Workspace) {
        return None;
    }
    let mut affected: BTreeMap<String, Affected> = scope
        .affected
        .into_iter()
        .map(|a| (a.package.clone(), a))
        .collect();
    let mut cut = Cut {
        changed: scope.changed,
        tested: Vec::new(),
        left: Vec::new(),
        unrelated: Vec::new(),
    };
    for package in asked {
        if cut.changed.contains(&package) {
            cut.tested.push(package);
        } else if let Some(why) = affected.remove(&package) {
            if wide {
                cut.left.push(why);
            } else {
                cut.tested.push(package);
            }
        } else {
            cut.unrelated.push(package);
        }
    }
    (!cut.left.is_empty() || !cut.unrelated.is_empty()).then_some(cut)
}

fn names<'a>(packages: impl ExactSizeIterator<Item = &'a str>) -> String {
    let count = packages.len();
    let shown: Vec<&str> = packages.take(NAMES).collect();
    let more = if count > NAMES { " 等" } else { "" };
    format!("{}{more}", shown.join("、"))
}

impl Cut {
    fn list(packages: &[String]) -> String {
        names(packages.iter().map(String::as_str))
    }

    /// Said before anything runs.
    pub fn before(&self) -> String {
        if self.tested.is_empty() {
            let mut text = "没有跑测试。".to_owned();
            if self.changed.is_empty() {
                text.push_str("这个目录没有改到任何包。");
            } else {
                text.push_str(&format!(
                    "要测的包里没有这次改到的，改到的是 {}。",
                    Self::list(&self.changed)
                ));
            }
            text.push_str(&self.rest());
            return text;
        }
        format!("范围写大了，这次只测 {}。", Self::list(&self.tested))
    }

    /// Said last, so that a pass is not taken for more than it is.
    pub fn after(&self, passed: bool) -> String {
        let result = if passed { "通过" } else { "没通过" };
        format!(
            "只测了 {}，{result}。{}",
            Self::list(&self.tested),
            self.rest()
        )
    }

    fn rest(&self) -> String {
        let mut text = String::new();
        if !self.left.is_empty() {
            text.push_str(&format!(
                "还可能受影响的 {} 个包这次没测：{}。",
                self.left.len(),
                names(self.left.iter().map(|a| a.package.as_str()))
            ));
        }
        if !self.tested.is_empty() && !self.unrelated.is_empty() {
            text.push_str(&format!("另外 {} 个包和改动没关系。", self.unrelated.len()));
        }
        text.push_str("确实要照原样跑，加 --full \"<理由>\"。");
        text
    }
}
