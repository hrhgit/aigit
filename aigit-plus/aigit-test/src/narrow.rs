//! Cut the tests an `exec` asks for down to what this directory's changes need.
//!
//! Agents tend to ask for everything. Unless `aigit-test.narrow` is off, a wide
//! request is run for the changed packages only and the answer says what was
//! left out. Everything in doubt runs as it was asked for.

mod cargo;
mod go;

use crate::local::workspace::Changes;
use crate::packages::{Affected, Language, Scope, Why, Workspace};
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
    #[serde(skip)]
    go: Vec<String>,
}

enum Tests {
    Cargo(cargo::Tests),
    Go(usize),
}

enum Asked {
    NoTests,
    Unreadable,
    Tests(Tests),
}

fn read(argv: &[OsString]) -> Asked {
    let program = argv.first().map(Path::new).and_then(Path::file_stem);
    if program.is_some_and(|name| name == "go") {
        return go::read(argv);
    }
    match cargo::read(argv) {
        cargo::Asked::NoTests => Asked::NoTests,
        cargo::Asked::Unreadable => Asked::Unreadable,
        cargo::Asked::Tests(tests) if tests.named => Asked::NoTests,
        cargo::Asked::Tests(tests) => Asked::Tests(Tests::Cargo(tests)),
    }
}

impl Tests {
    fn language(&self) -> Language {
        match self {
            Self::Cargo(_) => Language::Cargo,
            Self::Go(_) => Language::Go,
        }
    }

    fn packages(&self, workspace: &Workspace, dir: &Path) -> Option<Vec<String>> {
        match self {
            Self::Cargo(tests) => Some(tests.packages(workspace, dir)?.into_iter().collect()),
            Self::Go(_) if dir.canonicalize().ok()? == workspace.root().canonicalize().ok()? => {
                Some(workspace.names(Language::Go).map(str::to_owned).collect())
            }
            Self::Go(_) => None,
        }
    }

    fn only(&self, workspace: &Workspace, argv: &[OsString], packages: &[String]) -> Vec<OsString> {
        match self {
            Self::Cargo(tests) => tests.only(workspace, packages),
            Self::Go(index) => {
                let mut args = argv.to_vec();
                args.splice(*index..=*index, packages.iter().map(OsString::from));
                args
            }
        }
    }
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
    let tests = match read(argv) {
        Asked::NoTests => return Ok(Plan::AsAsked),
        Asked::Tests(tests) => tests,
        Asked::Unreadable => {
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

fn narrow(dir: &Path, argv: &[OsString], tests: &Tests) -> Result<Plan> {
    let repo = Repo::discover(dir)?;
    if let Ok(card) = std::env::var("AIGIT_CARD_ID")
        && crate::repair::works_on(&repo, &card)?
    {
        note!("narrow_repair", "任务卡 {card} 在修主干的失败，照原样跑");
        return Ok(Plan::AsAsked);
    }
    let changes = Changes::load(&repo, dir)?;
    let language = tests.language();
    // A Go test can build a Rust program. With no Go source change, the
    // import graph alone cannot rule that out.
    if language == Language::Go && !changes.paths.iter().any(|path| path.ends_with(".go")) {
        return Ok(Plan::AsAsked);
    }
    let Some(mut workspace) = Workspace::load(&changes.root, &changes.paths, language)? else {
        return err("no_workspace", "工作目录根没有可识别的包");
    };
    // Let the test program explain a package that does not exist.
    let Some(asked) = tests.packages(&workspace, dir) else {
        return Ok(Plan::AsAsked);
    };
    if asked.is_empty() {
        return Ok(Plan::AsAsked);
    }
    let all = asked.len() == workspace.names(language).count()
        && !matches!(tests, Tests::Cargo(cargo) if cargo.picks_targets());
    let wide = language == Language::Go || asked.len() > MANY || (all && asked.len() > 1);
    let scope = workspace.scope(&changes.paths)?;
    let Some(cut) = cut(asked, wide, scope) else {
        return Ok(Plan::AsAsked);
    };
    let instead = if cut.tested.is_empty() {
        None
    } else if matches!(tests, Tests::Cargo(cargo) if cargo.features) {
        note!("narrow_unreadable", "指定了 --features，照原样跑");
        return Ok(Plan::AsAsked);
    } else {
        Some(tests.only(&workspace, argv, &cut.tested))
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
    if scope.affected.iter().any(|a| {
        a.why == Why::Workspace && (scope.changed.is_empty() || scope.go.contains(&a.package))
    }) {
        return None;
    }
    let mut affected: BTreeMap<String, Affected> = scope
        .affected
        .into_iter()
        .map(|a| (a.package.clone(), a))
        .collect();
    let mut cut = Cut {
        go: scope
            .changed
            .iter()
            .filter(|name| scope.go.contains(*name))
            .cloned()
            .collect(),
        changed: scope.changed,
        tested: Vec::new(),
        left: Vec::new(),
        unrelated: Vec::new(),
    };
    for package in asked {
        if cut.changed.contains(&package) {
            cut.tested.push(package);
        } else if let Some(why) = affected.remove(&package) {
            if wide && !scope.runners.contains(&package) {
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
        if !self.go.is_empty() && !self.go.iter().any(|name| self.tested.contains(name)) {
            text.push_str(&format!(
                "改到的 Go 包可用 go test {} 测。",
                self.go.join(" ")
            ));
        }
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
