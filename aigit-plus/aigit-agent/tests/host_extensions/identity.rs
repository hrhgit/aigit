//! 四家随包适配器各自报出会话号，几家套着启动时认在这个目录里干活的那家。

use super::{register, repository};
use crate::common::adapters;
use aigit_plugin_kit::testing::TestRepo;
use serde_json::{Value, json};
use std::path::Path;

const OUTER: &str = "019c0000-0000-7000-8000-000000000001";
const INNER: &str = "019c0000-0000-7000-8000-000000000002";

/// 各家给命令设的会话变量，靠前的优先。
const NAMES: [(&str, &[&str]); 4] = [
    (
        "agy",
        &[
            "ANTIGRAVITY_ROOT_CONVERSATION_ID",
            "ANTIGRAVITY_CONVERSATION_ID",
        ],
    ),
    ("claude", &["CLAUDE_CODE_SESSION_ID"]),
    ("codex", &["CODEX_THREAD_ID"]),
    ("dsh", &["DSH_SESSION_ID"]),
];

fn lab() -> TestRepo {
    let repo = repository();
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    repo.link_bin(super::AGENT, "aigit-agent");
    for (id, program) in adapters() {
        register(&repo, id, program);
    }
    repo
}

fn whoami(repo: &TestRepo, dir: &Path, env: &[(&str, &str)]) -> Value {
    let out = repo.aigit_raw(dir, &["agent", "whoami", "--json"], env, None);
    assert_eq!(out.code, 0, "{out:?}");
    out.json
}

fn start_turn(repo: &TestRepo, host: &str, session: &str, dir: &Path) {
    let turns = repo.data_dir().join("agent/turns");
    std::fs::create_dir_all(&turns).unwrap();
    let row = json!({
        "kind":"start", "at":1, "agent":host, "session":session,
        "dir":dir, "text":null, "text_cut":false,
    });
    std::fs::write(
        turns.join(format!("{host}-{session}.jsonl")),
        format!("{row}\n"),
    )
    .unwrap();
}

#[test]
fn every_bundled_host_identifies_the_session_that_runs_the_command() {
    let repo = lab();
    for (host, names) in NAMES {
        for name in names {
            let found = whoami(&repo, &repo.repo, &[(name, INNER)]);
            assert_eq!(found["agent"], format!("{host}/{INNER}"), "{name}: {found}");
            assert_eq!(found["source"], "host", "{name}: {found}");
        }
    }
    // agy 的子会话做的事，hook 都记在主会话名下。
    let sub = whoami(
        &repo,
        &repo.repo,
        &[
            ("ANTIGRAVITY_ROOT_CONVERSATION_ID", OUTER),
            ("ANTIGRAVITY_CONVERSATION_ID", INNER),
        ],
    );
    assert_eq!(sub["agent"], format!("agy/{OUTER}"));
}

#[test]
fn a_host_inside_another_is_told_apart_by_the_turn_running_in_the_directory() {
    let repo = lab();
    let dir = repo.connect("inner");
    let env = [
        ("CLAUDE_CODE_SESSION_ID", OUTER),
        ("CODEX_THREAD_ID", INNER),
    ];
    start_turn(&repo, "claude", OUTER, &repo.repo);
    let unknown = whoami(&repo, &dir, &env);
    assert!(unknown["agent"].is_null(), "{unknown}");
    assert_eq!(unknown["source"], "machine");

    start_turn(&repo, "codex", INNER, &dir);
    assert_eq!(whoami(&repo, &dir, &env)["agent"], format!("codex/{INNER}"));
    assert_eq!(
        whoami(&repo, &repo.repo, &env)["agent"],
        format!("claude/{OUTER}")
    );
    // 两家都在同一个目录里干活，分不清就不认。
    start_turn(&repo, "claude", OUTER, &dir);
    assert!(whoami(&repo, &dir, &env)["agent"].is_null());
}
