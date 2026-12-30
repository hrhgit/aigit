use aigit_plugin_kit::now;
use aigit_test_kit::TestRepo;
use serde_json::{Value, json};
use std::fs;

fn logs_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-logs")
}

fn repo(name: &str) -> TestRepo {
    let mut repo = TestRepo::new("aigit-logs", name, logs_bin());
    repo.aigit = repo.link_bin(&repo.aigit, "aigit");
    repo.link_bin(logs_bin(), "aigit-logs");
    repo.set_env("AIGIT_NO_RUNNER", "1");
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "initial"]);
    repo
}

fn logs(repo: &TestRepo, args: &[&str]) -> Value {
    let all: Vec<&str> = ["logs", "--json"].iter().chain(args).copied().collect();
    let out = repo.aigit_plain(&repo.repo, &all, &[], None);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    out.json
}

fn texts(answer: &Value) -> Vec<&str> {
    let rows = answer["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("缺少日志结果：{answer}"));
    rows.iter().map(|r| r["text"].as_str().unwrap()).collect()
}

/// `minutes` 分钟以前的一行。
fn row(program: &str, level: &str, code: &str, text: &str, minutes: i64) -> String {
    let time_ms = (now() - minutes * 60) * 1000;
    let row = json!({
        "time_ms": time_ms, "level": level, "program": program,
        "code": code, "text": text, "dir": "/w1", "agent": "claude/s1",
    });
    format!("{row}\n")
}

#[test]
fn rows_of_all_programs_come_in_order_and_can_be_narrowed() {
    let repo = repo("narrow");
    let init = repo.aigit_plain(&repo.repo, &["init", "--json"], &[], None);
    assert_eq!(init.code, 0, "{} {}", init.out, init.err);
    let data = repo.repo.join(".git/aigit");
    assert_eq!(texts(&logs(&repo, &[])).len(), 0);
    assert!(!data.join("log").exists(), "看日志不该建目录");

    fs::create_dir_all(data.join("log")).unwrap();
    let write = |name: &str, rows: &[String]| fs::write(data.join(name), rows.concat()).unwrap();
    write(
        "log/aigit-agent-claude.jsonl",
        &[
            row("aigit-agent-claude", "warn", "io", "写不了", 50),
            row("aigit-agent-claude", "info", "held", "没落地", 5),
        ],
    );
    write(
        "log/aigit-multi.jsonl",
        &[row("aigit-multi", "error", "timeout", "超时", 90)],
    );
    write(
        "queue.log.1",
        &[
            row("aigit", "info", "done", "处理了 1 个请求", 1),
            "旧的纯文字\n".into(),
        ],
    );
    write(
        "plugin.log.1",
        &[row("aigit-x", "warn", "subscriber_stderr", "别家说的", 10)],
    );
    write("queue.log", &[row("aigit", "info", "done", "新队列", 0)]);
    write("plugin.log", &[row("aigit-x", "info", "done", "新事件", 0)]);

    assert_eq!(texts(&logs(&repo, &[])), ["超时", "写不了", "别家说的"]);
    assert_eq!(
        texts(&logs(&repo, &["--level", "info"])),
        [
            "超时",
            "写不了",
            "别家说的",
            "没落地",
            "处理了 1 个请求",
            "新队列",
            "新事件"
        ]
    );
    assert_eq!(texts(&logs(&repo, &["--level", "error"])), ["超时"]);
    assert_eq!(
        texts(&logs(&repo, &["--since", "1h"])),
        ["写不了", "别家说的"]
    );
    assert_eq!(texts(&logs(&repo, &["agent"])), ["写不了"]);
    assert_eq!(
        texts(&logs(&repo, &["aigit-multi", "x"])),
        ["超时", "别家说的"]
    );
    assert_eq!(texts(&logs(&repo, &["--code", "io"])), ["写不了"]);
    assert_eq!(texts(&logs(&repo, &["--grep", "claude/s1"])).len(), 3);

    let last = logs(&repo, &["-n", "1"]);
    assert_eq!(
        (texts(&last), &last["earlier"]),
        (vec!["别家说的"], &json!(2))
    );
    let said = repo.aigit_plain(&repo.repo, &["logs", "multi"], &[], None);
    assert!(
        said.out.contains("错误 aigit-multi [timeout]"),
        "{}",
        said.out
    );
}

#[test]
fn a_repository_without_a_center_is_refused() {
    let repo = repo("no-center");
    let plain = repo.root.join("plain");
    repo.git(&repo.repo, &["init", "-q", plain.to_str().unwrap()]);
    let dir = plain.to_str().unwrap();
    let out = repo.aigit_plain(&repo.repo, &["-C", dir, "logs", "--json"], &[], None);
    assert_eq!((out.code, &out.json["error"]), (1, &json!("not_aigit")));
    assert!(!plain.join(".git/aigit").exists());
    assert!(!plain.join(".git/aigit-log").exists());
}

#[test]
fn without_multi_only_remote_requests_fail() {
    let repo = repo("no-multi");
    repo.init_aigit();
    let multi = repo.aigit_plain(&repo.repo, &["multi", "machines", "--json"], &[], None);
    assert_ne!(multi.code, 0, "{multi:?}");
    let out = repo.aigit_plain(&repo.repo, &["logs", "--on", "other", "--json"], &[], None);
    assert_eq!(out.json["error"], "no_multi", "{out:?}");
    assert!(texts(&logs(&repo, &[])).is_empty());
}

fn sync(repo: &TestRepo) {
    repo.aigit(&repo.repo, &["multi", "run", "--once"]);
}

fn two_machines() -> (TestRepo, TestRepo, TestRepo) {
    use aigit_test_kit::build_bin;
    let seed = repo("seed");
    let remote = seed.root.join("remote.git");
    let path = remote.to_str().unwrap();
    seed.git(&seed.repo, &["init", "--bare", "-q", "-b", "main", path]);
    seed.git(&seed.repo, &["push", "-q", path, "main"]);
    let machine = |name: &str| {
        let mut repo = TestRepo::from_seed("logs", name, logs_bin(), &remote);
        repo.aigit = repo.link_bin(&repo.aigit, "aigit");
        repo.set_env("AIGIT_NO_RUNNER", "1");
        repo.link_bin(logs_bin(), "aigit-logs");
        for program in ["aigit-multi", "aigit-versions"] {
            let path = build_bin(std::path::Path::new(logs_bin()), program, program);
            repo.link_bin(path, program);
        }
        repo.config("aigit.machineName", name);
        repo.init_aigit();
        repo.aigit(&repo.repo, &["multi", "install", "origin"]);
        repo.aigit(&repo.repo, &["multi", "stop"]);
        repo
    };
    let a = machine("alpha");
    let b = machine("beta");
    (seed, a, b)
}

fn request(repo: &TestRepo, args: &[&str]) -> Value {
    let args = [&["logs", "--json"][..], args].concat();
    repo.aigit_plain(&repo.repo, &args, &[], None).json
}

#[test]
fn both_machines_filter_before_sending_and_report_missing_capability_and_offline() {
    let (seed, a, b) = two_machines();
    a.aigit(&a.repo, &["logs", "--enable-remote"]);
    sync(&a);
    sync(&b);
    sync(&a);
    let old = request(&a, &["--on", "beta"]);
    assert_eq!(old["error"], "no_remote_logs", "{old}");
    b.aigit(&b.repo, &["logs", "--enable-remote"]);
    sync(&b);
    sync(&a);
    let id = b.aigit(&b.repo, &["multi", "machines"])["machines"][0]["machine"]
        .as_str()
        .unwrap()
        .to_owned();
    for (repo, label) in [(&a, "alpha"), (&b, "beta")] {
        let dir = repo.data_dir().join("log");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("aigit-agent.jsonl"),
            [
                row("aigit-agent", "warn", "io", "excluded-by-level", 3),
                row("aigit-agent", "error", "io", "excluded-by-age", 120),
                row("aigit-agent", "error", "io", "excluded-by-limit", 2),
                row("aigit-agent", "error", "io", label, 1),
            ]
            .concat(),
        )
        .unwrap();
    }
    let ask = |repo: &TestRepo, target: &str| {
        request(
            repo,
            &[
                "--on",
                target,
                "agent",
                "--level",
                "error",
                "--code",
                "io",
                "--since",
                "1h",
                "--grep",
                "claude/s1",
                "-n",
                "1",
            ],
        )
    };
    assert_eq!(texts(&logs(&a, &["agent", "-n", "1"])), ["alpha"]);
    assert_eq!(
        texts(&logs(&a, &["--on", "self", "agent", "-n", "1"])),
        ["alpha"]
    );
    assert_eq!(ask(&a, "beta")["error"], "log_pending");
    assert_eq!(ask(&b, "alpha")["error"], "log_pending");
    sync(&a);
    sync(&b);
    sync(&a);
    sync(&b);
    sync(&a);
    // 一轮先发布本机现有答案，再处理新收到的请求。
    // 乙还需要拉取甲在上一轮发布的答案。
    sync(&b);
    for repo in [&a, &b] {
        let sent = repo.git(&repo.repo, &["cat-file", "blob", "refs/aigit/facts/logs"]);
        assert!(!sent.contains("excluded-by"), "{sent}");
    }
    let answer = ask(&a, &id[..8]);
    assert_eq!(texts(&answer), ["beta"]);
    assert_eq!(answer["earlier"], 1);
    assert_eq!(answer["machine"], id);
    assert_eq!(texts(&ask(&b, "alpha")), ["alpha"]);
    assert_eq!(ask(&a, "beta")["error"], "log_pending");
    seed.git(
        &seed.root.join("remote.git"),
        &["update-ref", "-d", &format!("refs/aigit/machines/{id}")],
    );
    sync(&a);
    let offline = ask(&a, "beta");
    assert_eq!(offline["error"], "offline", "{offline}");
    assert!(offline["message"].as_str().unwrap().contains("beta"));
}
