//! Guards the number of Git processes used by frequent plugin entry points.
use aigit_plugin_kit::testing::{TestRepo, is_bin_fresh};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Budget {
    plugin: &'static str,
    status: usize,
    event: Option<usize>,
}

const LIMITS: &[Budget] = &[
    Budget {
        plugin: "agent",
        status: 3,
        event: Some(4),
    },
    Budget {
        plugin: "bigfile",
        status: 3,
        event: Some(3),
    },
    Budget {
        plugin: "card",
        status: 3,
        event: None,
    },
    Budget {
        plugin: "crosscheck",
        status: 10,
        event: Some(8),
    },
    Budget {
        plugin: "disk",
        status: 6,
        event: Some(3),
    },
    Budget {
        plugin: "dispatch",
        status: 5,
        event: None,
    },
    Budget {
        plugin: "mergedriver",
        status: 5,
        event: None,
    },
    Budget {
        plugin: "multi",
        status: 7,
        event: Some(3),
    },
    Budget {
        plugin: "setup",
        status: 7,
        event: Some(5),
    },
    Budget {
        plugin: "test",
        status: 5,
        event: Some(4),
    },
    Budget {
        plugin: "web",
        status: 5,
        event: None,
    },
];
const HOOK_EDIT_LIMIT: usize = 1;
const HOOK_BASH_LIMIT: usize = 8;

#[test]
fn plugin_git_process_budgets() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let cli = Path::new(env!("CARGO_BIN_EXE_aigit"));
    let repo = TestRepo::new("git-budget", "plugins", cli);
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "seed"]);
    repo.init_aigit();
    repo.config("aigit-multi.paused", "true");
    repo.config("aigit-disk.auto", "false");
    repo.git(
        &repo.repo,
        &["config", "--add", "aigit.onEvent", "crosscheck"],
    );
    let main = repo.main_commit();
    let event = format!(
        "{}\n",
        json!({
            "kind": "landed", "seq": 1, "data": {"main": main}
        })
    );
    let bins: Vec<_> = LIMITS
        .iter()
        .map(|limit| (limit, format!("aigit-{}", limit.plugin)))
        .collect();
    let mut packages: Vec<_> = bins
        .iter()
        .map(|(_, name)| (name.as_str(), name.as_str()))
        .collect();
    packages.push(("aigit-host-claude", "aigit-agent-claude"));
    let bin_path = |name: &str| {
        cli.parent()
            .unwrap()
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    };
    build_stale_plugins(cli, &packages, &bin_path);
    for (_, name) in &bins {
        repo.link_bin(bin_path(name), name);
    }
    for (limit, name) in bins {
        let bin = bin_path(&name);
        let mut args = vec!["status", "--json"];
        if limit.plugin == "agent" {
            args.push("--summary");
        }
        check(&repo, &bin, &args, None, limit.status);
        if let Some(max) = limit.event {
            check(&repo, &bin, &["on-event"], Some(event.as_bytes()), max);
        }
    }
    let host = bin_path("aigit-agent-claude");
    for (name, input, max) in [
        (
            "Edit",
            json!({"file_path": repo.repo.join("demo.txt")}),
            HOOK_EDIT_LIMIT,
        ),
        ("Bash", json!({"command": "cargo test"}), HOOK_BASH_LIMIT),
    ] {
        let input = json!({"session_id": "budget", "cwd": repo.repo,
            "hook_event_name": "PreToolUse", "tool_name": name, "tool_input": input});
        check(
            &repo,
            &host,
            &["hook", "PreToolUse"],
            Some(input.to_string().as_bytes()),
            max,
        );
    }
}

fn build_stale_plugins(cli: &Path, packages: &[(&str, &str)], bin_path: &impl Fn(&str) -> PathBuf) {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let programs: Vec<_> = packages
        .iter()
        .copied()
        .filter(|(package, name)| !is_bin_fresh(&bin_path(name), &workspace, package))
        .collect();
    if programs.is_empty() {
        return;
    }
    let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo.current_dir(workspace).args(["build", "--locked"]);
    if cli
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "release")
    {
        cargo.arg("--release");
    }
    for (package, _) in programs {
        cargo.args(["-p", package]);
    }
    assert!(
        cargo.status().unwrap().success(),
        "build plugin budget fixtures"
    );
}

fn check(repo: &TestRepo, bin: &Path, args: &[&str], input: Option<&[u8]>, max: usize) {
    let trace = repo.root.join("git-trace.jsonl");
    fs::write(&trace, "").unwrap();
    let run = repo.exec(
        bin,
        &repo.repo,
        args,
        &[
            ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
            ("AIGIT_EXE", repo.aigit.to_str().unwrap()),
            ("AIGIT_NO_RUNNER", "1"),
            ("AIGIT_IN_PLUGIN_STATUS", "1"),
            (
                "AIGIT_INSTALL_ROOT",
                repo.root.join("no-install").to_str().unwrap(),
            ),
        ],
        input,
    );
    assert_eq!(run.code, 0, "{} {args:?}: {run:?}", bin.display());
    let mut count = 0;
    let mut commands = std::collections::BTreeMap::new();
    for line in fs::read_to_string(&trace).unwrap().lines() {
        let event: Value = serde_json::from_str(line).unwrap();
        if event["event"] == "start" {
            count += 1;
            *commands.entry(event["argv"].to_string()).or_insert(0) += 1;
        }
    }
    assert!(
        count <= max,
        "{} {args:?}: {count} Git processes (limit {max}); commands and repetitions: {commands:#?}",
        bin.display()
    );
}

#[test]
#[should_panic(expected = "2 Git processes (limit 1)")]
fn one_extra_git_process_fails_the_budget() {
    let repo = TestRepo::scratch("git-budget", "one-extra");
    fs::create_dir(&repo.repo).unwrap();
    let git = aigit_plugin_kit::platform::git_program();
    check(&repo, git, &["version"], None, 1);
    check(
        &repo,
        git,
        &[
            "-c",
            "alias.aigit-budget-extra=!git version",
            "aigit-budget-extra",
        ],
        None,
        1,
    );
}
