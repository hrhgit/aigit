//! Evidence for one foreground check. Never convert an exclusion into check credit.
mod cargo;
mod golang;
mod inherited;
use crate::{Result, err, git::Repo};
use aigit_plugin_kit::{center::Client, git, hash::sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, time::SystemTime};

#[derive(Deserialize)]
struct Input {
    v: u32,
    command: String,
    sample: Option<Sample>,
    output: Option<String>,
    #[serde(default)]
    passed: bool,
}
#[derive(Serialize, Deserialize, PartialEq)]
struct Sample {
    dir: String,
    main: String,
    change: Option<String>,
    head: String,
    base: String,
    version: String,
    tree: String,
    definition: String,
    command: String,
    since: SystemTime,
}
impl Sample {
    fn read(
        root: &Path,
        client: &Client,
        repo: &Repo,
        cmd: &str,
        since: SystemTime,
    ) -> Option<Self> {
        let s = client.status().ok()?;
        if s["record"]["state"] != "clean"
            || s["unfinished_write"] != false
            || !s["merging"].is_null()
        {
            return None;
        }
        let (base, version, change) = if s["status"]["change"]["state"] == "open" {
            let v = &s["status"]["version"];
            (
                v["base"].as_str()?,
                v["commit"].as_str()?,
                Some(s["status"]["change"]["id"].as_str()?.to_owned()),
            )
        } else {
            let base = s["base"].as_str()?;
            (base, base, None)
        };
        Some(Self {
            dir: s["dir_id"].as_str()?.into(),
            main: s["main"].as_str()?.into(),
            change,
            head: s["head"].as_str()?.into(),
            base: base.into(),
            version: version.into(),
            tree: repo
                .ok(&["rev-parse", &format!("{version}^{{tree}}")])
                .ok()?,
            definition: aigit_diagnostics_kit::definition(root).ok()?,
            command: sha256_hex(cmd.as_bytes()),
            since,
        })
    }

    // Include earlier landings by this directory, even after opening a new change.
    fn paths(&self, repo: &Repo, client: &Client) -> Option<Vec<String>> {
        let response = client
            .request(&json!({"op":"changes","dir_id":self.dir,"with":["landings"]}))
            .ok()?;
        let mut commits = BTreeSet::new();
        for change in response["changes"].as_array()? {
            for landing in change["landings"].as_array()? {
                commits.insert(landing["main_commit"].as_str()?);
            }
        }
        let mut changed = repo.changed_paths(&self.base, &self.version).ok()?;
        if !commits.is_empty() {
            let input = commits.into_iter().collect::<Vec<_>>().join("\n") + "\n";
            let out = repo
                .run_input(
                    &[
                        "log",
                        "--stdin",
                        "--no-walk",
                        "--diff-merges=first-parent",
                        "--format=",
                        "--name-only",
                        "--no-ext-diff",
                        "--no-renames",
                        "--no-relative",
                        "-z",
                    ],
                    Some(input.as_bytes()),
                )
                .ok()?;
            if out.code != 0 {
                return None;
            }
            changed.extend(
                String::from_utf8(out.stdout)
                    .ok()?
                    .split_terminator('\0')
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        }
        changed.sort();
        changed.dedup();
        Some(changed)
    }
}

pub fn run(start: &Path, repo: &Repo, input: Value) -> Result<Value> {
    let Input {
        v,
        command,
        sample,
        output,
        passed,
    } = serde_json::from_value(input)?;
    if v != 1 {
        return err("protocol", "cause 只支持版本 1");
    }
    let unknown = json!({"ok":true,"v":1,"cause":"unknown"});
    let Some(root) = git::discover_dirs(start, false)?.worktree else {
        return Ok(unknown);
    };
    if root.canonicalize()? != start.canonicalize()? || !simple(&command) {
        return Ok(unknown);
    }
    let client = Client::new(&root);
    let read = |since| Sample::read(&root, &client, repo, &command, since);
    let Some(before) = sample else {
        if output.is_some() {
            return Ok(unknown);
        }
        return Ok(json!({"v":1,"ok":true,"sample":read(SystemTime::now())}));
    };
    let Some(output) = output else {
        return Ok(unknown);
    };
    let current = || read(before.since).as_ref() == Some(&before);
    if !current() {
        return Ok(unknown);
    }
    let mut result = json!({"ok":true,"v":1,"cause":"unknown","tree":before.tree});
    if passed {
        return Ok(result);
    }
    let Some(paths) = before.paths(repo, &client) else {
        return Ok(unknown);
    };
    if command.starts_with("go ") {
        if golang::disjoint(&root, &command, &output, &paths) == Some(true) {
            result["cause"] = json!("disjoint");
        }
    } else {
        let cargo = aigit_diagnostics_kit::cargo_output(output.as_bytes());
        let packages = &cargo.failed_packages;
        if !packages.is_empty()
            && cargo::disjoint(repo, &root, &before.base, packages, &paths) == Some(true)
        {
            result["cause"] = json!("disjoint");
        } else if let Some(commits) =
            inherited::review(repo, &root, &before, &command, cargo.diagnostics, &output)
        {
            result["cause"] = json!("inherited");
            result["commits"] = json!(commits);
        }
        if result["cause"] != "unknown" {
            result["interface"] =
                cargo::interface(repo, &root, &before, &output).unwrap_or_default();
        }
    }
    Ok(if current() { result } else { unknown })
}

fn simple(cmd: &str) -> bool {
    let mut args = cmd.split_ascii_whitespace();
    matches!(
        (args.next(), args.next()),
        (
            Some("cargo"),
            Some("build" | "check" | "test" | "clippy" | "nextest")
        ) | (Some("go"), Some("test" | "build"))
    ) && !cmd.contains([
        ';', '|', '&', '<', '>', '\n', '\x60', '\r', '$', '\'', '"', '\\', '(', ')',
    ]) && !args.any(|s| {
        matches!(
            s.split('=').next(),
            Some(
                "--config"
                    | "--manifest-path"
                    | "--lockfile-path"
                    | "-overlay"
                    | "-tags"
                    | "-modfile"
                    | "-mod"
            )
        ) || s.starts_with("-C")
            || s.starts_with("-Z")
    })
}
