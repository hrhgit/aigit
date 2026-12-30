use aigit_plugin_kit::now;
use aigit_plugin_kit::testing::TestRepo;
use serde_json::{Value, json};
use std::fs;

const BIN: &str = env!("CARGO_BIN_EXE_aigit-logs");

fn repo(name: &str) -> TestRepo {
    let mut repo = TestRepo::new("aigit-logs", name, BIN);
    repo.link_bin(BIN, "aigit-logs");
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
    let rows = answer["rows"].as_array().unwrap();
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
