//! 按落地提交说明它在做哪张卡。
use aigit_test_kit::{TestRepo, copy_bin};
use serde_json::{Value, json};
use std::path::Path;

fn card_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-card")
}

fn run(repo: &TestRepo, dir: &Path, agent: &str, args: &[&str]) -> Value {
    let out = repo.aigit_raw(dir, args, &[("AIGIT_AGENT", agent)], None);
    assert_eq!(out.code, 0, "{out:?}");
    out.json
}

fn ask(repo: &TestRepo, dir: &Path, protocol: u32, commits: &[&str]) -> (i32, Value) {
    let input = json!({"protocol": protocol, "dir": dir, "commits": commits}).to_string();
    let out = repo.exec(
        card_bin(),
        dir,
        &["agent-origin", "--json"],
        &[],
        Some(input.as_bytes()),
    );
    (out.code, out.json)
}

#[test]
fn landed_commit_names_its_written_card() {
    let mut repo = TestRepo::new("aigit-card", "origin", card_bin());
    copy_bin(
        card_bin(),
        repo.bin_dir
            .join(format!("aigit-card{}", std::env::consts::EXE_SUFFIX)),
    );
    repo.set_env("AIGIT_NO_RUNNER", "1");
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    let (a, b) = (repo.connect("a"), repo.connect("b"));

    let args = [
        "card",
        "new",
        "--goal",
        "扫描加缓存\n先读文档",
        "--alters",
        "Input 不再带 state",
    ];
    let card = run(&repo, &a, "codex/a", &args)["card"]["id"].clone();
    let id = card.as_str().unwrap();
    let mut landed = Vec::new();
    for (dir, agent, file) in [
        (&a, "codex/a", "one.rs"),
        (&a, "codex/a", "two.rs"),
        (&b, "codex/b", "three.rs"),
    ] {
        repo.write(dir, file, "x");
        run(&repo, dir, agent, &["land", "-m", file]);
        landed.push(repo.main_commit());
    }

    let missing = "0".repeat(40);
    let commits = [&landed[0], &landed[1], &landed[2], &missing].map(|c| c.as_str());
    let (code, answer) = ask(&repo, &b, 1, &commits);
    assert_eq!(code, 0, "{answer}");
    let expected = json!({
        "name": format!("任务卡 {id}"),
        "text": format!("扫描加缓存（详情 aigit card show {id}）"),
        "points": ["会改变约定：Input 不再带 state"],
    });
    // 同一张卡的两次落地答案相同，没有卡的和不认识的提交不答。
    assert_eq!(
        answer,
        json!({"ok":true,"protocol":1,"commits":{&landed[0]:expected, &landed[1]:expected}})
    );
    assert_ne!(ask(&repo, &b, 2, &commits).0, 0);
}
