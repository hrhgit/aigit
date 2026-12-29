use crate::checks::Check;
use crate::trees::{self, Paths, Scope};
use crate::upgrade::Upgrade;
use aigit_plugin_kit::git::{Git, trailers};
use aigit_plugin_kit::{Error, Result, err};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const DROPPED: &str = "refs/aigit/park/dropped/";

#[derive(Clone, Deserialize, Serialize)]
pub struct Park {
    pub id: String,
    pub commit: String,
    pub parent: String,
    pub parked: Vec<String>,
    pub checks: Vec<Check>,
    #[serde(default)]
    pub upgrade: Option<Upgrade>,
    pub since: i64,
}

impl Park {
    pub fn adapters(&self) -> BTreeSet<String> {
        self.upgrade
            .iter()
            .flat_map(|upgrade| upgrade.targets.keys().cloned())
            .collect()
    }
}

#[derive(Default, Deserialize, Serialize)]
pub struct History {
    pub main: String,
    pub parks: BTreeMap<String, Park>,
}

impl History {
    pub fn follow(&mut self, git: &Git, main: &str) -> Result<bool> {
        if self.main == main {
            return Ok(false);
        }
        if !self.main.is_empty() && !git.is_ancestor(&self.main, main)? {
            *self = Self::default();
        }
        self.scan(git, main)?;
        self.main = main.to_owned();
        Ok(true)
    }

    pub fn introduced(git: &Git, from: &str, to: &str) -> Result<Self> {
        let mut history = Self {
            main: from.to_owned(),
            ..Self::default()
        };
        history.scan(git, to)?;
        Ok(history)
    }

    fn scan(&mut self, git: &Git, main: &str) -> Result<()> {
        let mut args = vec!["--extended-regexp", "--grep=^Aigit-(Park|Unpark): ", main];
        let exclude = format!("^{}", self.main);
        if !self.main.is_empty() {
            args.push(&exclude);
        }
        for step in log(git, &args, false)? {
            if let Some(id) = trailers(&step.message, "Aigit-Park").pop() {
                let parked = trailers(&step.message, "Aigit-Parked");
                let checks = trailers(&step.message, "Aigit-Park-Check")
                    .into_iter()
                    .map(|text| serde_json::from_str(&text))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                if !valid_id(&id)
                    || step.parents.len() != 1
                    || parked.is_empty()
                    || checks.is_empty()
                {
                    return err(
                        "park_trailers",
                        format!("停下提交 {} 缺少完整尾注", step.oid),
                    );
                }
                self.parks.insert(
                    id.clone(),
                    Park {
                        id,
                        commit: step.oid,
                        parent: step.parents[0].clone(),
                        parked,
                        checks,
                        upgrade: trailers(&step.message, "Aigit-Park-Upgrade")
                            .pop()
                            .map(|text| serde_json::from_str(&text))
                            .transpose()?,
                        since: step.time,
                    },
                );
            }
            if let Some(id) = trailers(&step.message, "Aigit-Unpark").pop() {
                self.parks.remove(&id);
            }
        }
        Ok(())
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 12 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub struct Step {
    pub oid: String,
    pub parents: Vec<String>,
    pub time: i64,
    pub message: String,
}

fn log(git: &Git, args: &[&str], first_parent: bool) -> Result<Vec<Step>> {
    let mut command = vec![
        "log",
        "--topo-order",
        "--reverse",
        "-z",
        "--format=%H%x00%P%x00%ct%x00%B",
    ];
    if first_parent {
        command.push("--first-parent");
    }
    command.extend_from_slice(args);
    let out = git.checked(&command)?;
    let mut steps = Vec::new();
    if out.stdout.is_empty() {
        return Ok(steps);
    }
    let mut fields = out
        .stdout
        .strip_suffix(b"\0")
        .unwrap_or(&out.stdout)
        .split(|&b| b == 0);
    while let Some(oid) = fields.next() {
        let mut next = || {
            fields
                .next()
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .ok_or_else(|| Error::new("git", "git log 的提交记录不完整"))
        };
        let parents = next()?.split_whitespace().map(str::to_owned).collect();
        let time = next()?
            .parse()
            .map_err(|_| Error::new("git", "git log 返回了无效时间"))?;
        steps.push(Step {
            oid: String::from_utf8_lossy(oid).into_owned(),
            parents,
            time,
            message: next()?,
        });
    }
    Ok(steps)
}

pub struct Landing {
    pub oid: String,
    pub parent: String,
    pub paths: Paths,
    pub change: Option<String>,
    pub remote: Option<String>,
    pub refusal: Option<&'static str>,
}

impl Landing {
    pub fn from_commit(git: &Git, oid: &str, scope: &mut Scope, machine: &str) -> Result<Self> {
        let parent = git.ok(&["rev-parse", "--verify", &format!("{oid}^1")])?;
        let paths = scope.relevant(trees::paths(git, &parent, oid)?)?;
        let message = git.ok(&["show", "-s", "--format=%B", oid])?;
        Ok(landing(oid.into(), parent, paths, &message, machine))
    }
}

fn landing(oid: String, parent: String, paths: Paths, message: &str, machine: &str) -> Landing {
    let remote = trailers(message, "Aigit-Machine")
        .into_iter()
        .find_map(|value| {
            value
                .split_whitespace()
                .next()
                .filter(|id| *id != machine)
                .map(str::to_owned)
        });
    let special = [
        "Aigit-Revert",
        "Aigit-Rollback",
        "Aigit-Park",
        "Aigit-Unpark",
    ]
    .iter()
    .any(|key| !trailers(message, key).is_empty());
    let refusal = special.then_some("special_landing");
    Landing {
        oid,
        parent,
        paths,
        change: trailers(message, "Aigit-Change").pop(),
        remote,
        refusal,
    }
}

/// Flatten the commits introduced by each first-parent step, followed by
/// any edits made while merging them.
fn expand(
    git: &Git,
    high: &str,
    low: &str,
    origin: &str,
    machine: &str,
    scope: &mut Scope,
    out: &mut Vec<Landing>,
) -> Result<()> {
    let exclude = format!("^{low}");
    for step in log(git, &[high, &exclude], true)? {
        let Some(parent) = step.parents.first() else {
            continue;
        };
        let mut paths = trees::paths(git, parent, &step.oid)?;
        let mut extra = None;
        if let [_, side] = step.parents.as_slice() {
            let before = out.len();
            expand(git, side, parent, origin, machine, scope, out)?;
            let auto = trees::remerge(git, parent, side)?;
            let mut resolution = trees::paths(git, &auto.tree, &step.oid)?;
            resolution.extend(auto.conflicts);
            let resolution = scope.relevant(resolution)?;
            if step.oid == origin {
                extra = out[before..].iter().find_map(|landing| {
                    landing
                        .refusal
                        .or(landing.remote.as_ref().map(|_| "remote_merge_origin"))
                });
            } else {
                paths = resolution.clone();
            }
            if !resolution.is_empty() {
                extra = Some("merge_resolution");
            }
        } else if step.parents.len() > 2 {
            extra = Some("merge_resolution");
        }
        let relevant = scope.relevant(paths)?;
        let mut item = landing(step.oid, parent.clone(), relevant, &step.message, machine);
        item.refusal = item.refusal.or(extra);
        out.push(item);
    }
    Ok(())
}

pub fn affected(git: &Git, origin: &str, main: &str, machine: &str) -> Result<Vec<Landing>> {
    let mut scope = Scope::new(git)?;
    let Some(parent) = git.commit(&format!("{origin}^1"))? else {
        return Ok(Vec::new());
    };
    let mut landings = Vec::new();
    expand(
        git,
        main,
        &parent,
        origin,
        machine,
        &mut scope,
        &mut landings,
    )?;
    let mut after = landings.into_iter().skip_while(|step| step.oid != origin);
    let Some(first) = after.next() else {
        return Ok(Vec::new());
    };
    let mut paths = first.paths.clone();
    let mut selected = vec![first];
    for step in after {
        if !paths.is_disjoint(&step.paths) {
            paths.extend(step.paths.iter().cloned());
            selected.push(step);
        }
    }
    Ok(selected)
}
