//! Guards the number of Git processes used by frequent plugin entry points.
use aigit_test_kit::{TestRepo, build_bin, workspace_root};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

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
    let cli = Path::new(aigit_test_kit::cargo_bin!("aigit"));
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
    let host = build_bin(cli, "aigit-host-claude", "aigit-agent-claude");
    for (_, name) in &bins {
        repo.link_bin(build_bin(cli, name, name), name);
    }
    for (limit, name) in bins {
        let bin = repo
            .bin_dir
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let mut args = vec!["status", "--json"];
        if limit.plugin == "agent" {
            args.push("--summary");
        }
        check(&repo, &bin, &args, None, limit.status);
        if let Some(max) = limit.event {
            check(&repo, &bin, &["on-event"], Some(event.as_bytes()), max);
        }
    }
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

// The manifest's daemon flag means a standalone service, not every _tick handler.
// Keep the hidden callbacks and commands without a plugin point next to the list cases.
fn commands() -> Vec<(String, &'static str)> {
    let mut cases = Vec::new();
    for entry in fs::read_dir(workspace_root().join("release/plugins")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let spec: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        if spec["frozen"] == true {
            continue;
        }
        let id = spec["id"].as_str().unwrap();
        let points = spec["capabilities"]["points"].as_array().unwrap();
        let mut args = vec![];
        if points.iter().any(|p| p == "status")
            || matches!(id, "daemon" | "issue" | "parallel" | "platform" | "github")
        {
            args.push("status");
        }
        if spec["daemon"] == true
            || matches!(
                id,
                "agent" | "card" | "disk" | "issue" | "park" | "setup" | "test"
            )
        {
            args.push("_tick");
        }
        match id {
            "agent" => args.extend(["sessions", "turns"]),
            "message" => args.extend(["status sender:1", "inbox", "sessions", "turns"]),
            "multi" => args.push("machines"),
            "bigfile" => args.push("rules"),
            "board" | "issue" => args.push("list"),
            "card" => args.extend(["ls", "ls --all --summary", "watch ls"]),
            "files" | "logs" => args.push(""),
            "line" => args.extend(["", "try list"]),
            "test" => args.push("jobs"),
            _ => {}
        }
        if args.is_empty() {
            // Require an explicit decision for new plugins without a status point.
            assert!(
                matches!(id, "graph" | "review" | "server" | "site" | "versions"),
                "check status, _tick and list commands for {id}"
            );
        }
        cases.extend(args.into_iter().map(|args| (id.to_owned(), args)));
    }
    cases.sort();
    cases
}

// The CLI sets AIGIT_EXE again when forwarding to a plugin. Wrap both entry
// points so grandchildren (e.g. card -> agent) are measured as well. A native
// forwarding executable also works for Go's exec.Command on Windows.
fn install_counter(repo: &TestRepo, cases: &[(String, &str)]) {
    let source = repo.root.join("counter.rs");
    fs::write(&source, r#"
use std::{env, fs::OpenOptions, io::Write, path::PathBuf, process::{Command, exit}};
fn main() {
    let path = env::current_exe().unwrap();
    let name = path.file_name().unwrap();
    if let Some(file) = env::var_os("BUDGET_TRACE") {
        let mut trace = OpenOptions::new().append(true).open(file).unwrap();
        trace.write_all(format!("{}\n", name.to_string_lossy()).as_bytes()).unwrap();
    }
    let real = PathBuf::from(env::var_os("BUDGET_BIN").unwrap()).join(name);
    let cli = path.with_file_name(format!("aigit{}", env::consts::EXE_SUFFIX));
    let status = Command::new(real).args(env::args_os().skip(1)).env("AIGIT_EXE", cli).status().unwrap();
    exit(status.code().unwrap_or(1));
}
"#).unwrap();
    let exe = repo
        .root
        .join(format!("counter{}", std::env::consts::EXE_SUFFIX));
    assert!(
        Command::new("rustc")
            .arg(source)
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap()
            .success()
    );
    repo.link_bin(&exe, "aigit");
    for group in cases.chunk_by(|a, b| a.0 == b.0) {
        let name = format!("aigit-{}", group[0].0);
        build_bin(&repo.aigit, &name, &name);
        repo.link_bin(&exe, &name);
    }
}

fn add_landing(repo: &TestRepo, dir: &Path, i: usize) {
    let owner = format!("codex/owner{i}");
    let call = |agent: &str, args: &[&str]| {
        let run = repo.aigit_raw(dir, args, &[("AIGIT_AGENT", agent)], None);
        assert_eq!(run.code, 0, "{args:?}: {run:?}");
        run.json
    };
    call(&owner, &["card", "new", "--goal", &format!("task {i}")]);
    repo.write(dir, &format!("owner-{i}"), "first");
    let version = call(&owner, &["publish"]);
    repo.write(dir, &format!("peer-{i}"), "second");
    let landed = call("codex/peer", &["land", "-m", "both"]);
    assert_eq!(landed["entry"]["state"], "landed");
    assert_ne!(
        version["published"].as_str().unwrap(),
        landed["entry"]["version"].as_str().unwrap()
    );
}

#[derive(Debug, Copy, Clone)]
struct Starts {
    aigit: usize,
    git: usize,
}

fn count(repo: &TestRepo, id: &str, args: &str, size: usize) -> Starts {
    let git = repo.root.join("git.jsonl");
    let trace = repo.root.join("aigit.log");
    fs::write(&git, "").unwrap();
    fs::write(&trace, "").unwrap();
    let mut argv: Vec<_> = args.split_whitespace().collect();
    let mut cwd = repo.repo.clone();
    let mut env = vec![
        ("GIT_TRACE2_EVENT", git.to_str().unwrap()),
        ("BUDGET_TRACE", trace.to_str().unwrap()),
    ];
    if args == "_tick" {
        cwd.push(".git");
    } else {
        argv.push("--json");
        if args == "status" {
            env.push(("AIGIT_IN_PLUGIN_STATUS", "1"));
        }
    }
    let run = repo.exec(
        repo.bin_dir
            .join(format!("aigit-{id}{}", std::env::consts::EXE_SUFFIX)),
        &cwd,
        &argv,
        &env,
        None,
    );
    assert_eq!(run.code, 0, "{id} {args}: {run:?}");
    if id == "card" && args == "ls" {
        let cards = run.json["cards"].as_array().unwrap();
        assert_eq!(cards.len(), size);
        assert!(
            cards
                .iter()
                .all(|c| c["actual_total"] == 1 && c["landed"] == json!([]))
        );
    }
    let calls = fs::read_to_string(trace).unwrap();
    assert_eq!(
        calls.lines().next(),
        Some(format!("aigit-{id}{}", std::env::consts::EXE_SUFFIX).as_str())
    );
    let git = fs::read_to_string(git)
        .unwrap()
        .lines()
        .filter(|s| serde_json::from_str::<Value>(s).unwrap()["event"] == "start")
        .count();
    Starts {
        aigit: calls.lines().count() - 1,
        git,
    }
}

#[test]
fn data_growth_does_not_start_more_processes() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let cli = Path::new(aigit_test_kit::cargo_bin!("aigit"));
    let mut repo = TestRepo::new("git-budget", "growth", cli);
    let cases = commands();
    install_counter(&repo, &cases);
    repo.set_env("BUDGET_BIN", cli.parent().unwrap().to_str().unwrap());
    repo.set_env("AIGIT_NO_RUNNER", "1");
    repo.set_env(
        "AIGIT_INSTALL_ROOT",
        repo.root.join("absent").to_str().unwrap(),
    );
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "seed"]);
    repo.init_aigit();
    repo.config("aigit-multi.paused", "true");
    repo.config("aigit-disk.auto", "false");
    repo.config("remote.origin.url", "https://github.com/example/budget.git");
    repo.config("aigit-github.binding", &json!({"repo":"example/budget","remote":"origin","branch":"main","checks":[],"app_id":null}).to_string());
    repo.aigit(&repo.repo, &["parallel", "init"]);
    let dir = repo.connect("work");
    let measure = |size| {
        let store = repo.repo.join(".git/aigit/message");
        fs::create_dir_all(&store).unwrap();
        let mut state = json!({"format":1, "clock":size, "messages":{}});
        for clock in 1..=size {
            let id = format!("sender:{clock}");
            state["messages"][&id] = json!({"id":id,"clock":clock,"from_machine":"sender",
                "to_machine":"other","to_agent":"codex","to_session":"me","body":"test"});
        }
        fs::write(store.join("state.json"), state.to_string()).unwrap();
        repo.aigit(&repo.repo, &["card", "ls"]);
        cases
            .iter()
            .map(|(id, args)| count(&repo, id, args, size))
            .collect::<Vec<_>>()
    };
    add_landing(&repo, &dir, 1);
    let small = measure(1);
    for i in 2..=20 {
        add_landing(&repo, &dir, i);
    }
    let large = measure(20);
    let mut failures = vec![];
    for ((id, args), (one, many)) in cases.iter().zip(small.into_iter().zip(large)) {
        eprintln!("{id} {args}: {one:?} -> {many:?}");
        // docs/issues/2026-12-31-line-history-diff-tree-per-commit.md
        let extra_git = if id == "line" && args.is_empty() {
            18
        } else {
            0
        };
        if many.aigit > one.aigit || many.git > one.git + extra_git {
            failures.push(format!("{id} {args}: {one:?} -> {many:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

// Linear landings do not exercise the extra history reads for a merged branch.
#[test]
fn crosscheck_status_with_merged_branches() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let cli = Path::new(aigit_test_kit::cargo_bin!("aigit"));
    let mut repo = TestRepo::new("git-budget", "merged-branches", cli);
    install_counter(&repo, &[("crosscheck".into(), "status")]);
    repo.set_env("BUDGET_BIN", cli.parent().unwrap().to_str().unwrap());
    repo.set_env("AIGIT_NO_RUNNER", "1");
    let git = |args: &[&str]| repo.git(&repo.repo, args);
    git(&["commit", "--allow-empty", "-qm", "seed"]);
    repo.init_aigit();
    let tree = git(&["rev-parse", "HEAD^{tree}"]);
    let mut main = repo.main_commit();
    let mut measure = |steps: std::ops::RangeInclusive<usize>| {
        let size = *steps.end();
        for i in steps {
            let side = git(&[
                "commit-tree",
                &tree,
                "-p",
                "HEAD",
                "-m",
                &format!("side {i}"),
            ]);
            main = git(&[
                "commit-tree",
                &tree,
                "-p",
                &main,
                "-p",
                &side,
                "-m",
                "merge",
            ]);
        }
        git(&["update-ref", "refs/aigit/main", &main]);
        count(&repo, "crosscheck", "status", size)
    };
    let one = measure(1..=1);
    let many = measure(2..=20);
    eprintln!("crosscheck status (merges): {one:?} -> {many:?}");
    // docs/issues/2026-12-31-crosscheck-log-per-merge.md: one extra log per merge.
    assert!(many.aigit <= one.aigit && many.git <= one.git + 19);
}
