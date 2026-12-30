use super::{adapter, agent_bin, recorded, repository, script};
use serde_json::json;

#[test]
fn steer_supports_registered_hosts_and_requires_the_acknowledged_turn() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    let metadata = json!({"version":1,"id":"demo","session_steer":true,"session_interrupt":true});
    let receipt =
        json!({"version":1,"id":"demo","outcome":"delivered","interrupted":"t1","turn":"t2"});
    for index in [0, 2, 4] {
        script(&demo, index, "", &metadata);
        script(&demo, index + 1, "", &receipt);
    }
    let cli = repo.exec(
        agent_bin(),
        &repo.repo,
        &["steer", "demo", "s", "--text", "--help", "--json"],
        &[],
        None,
    );
    assert_eq!(cli.code, 0, "{cli:?}");
    assert_eq!(
        cli.json,
        json!({"ok":true,"steered":true,"interrupted":"t1","turn":"t2"})
    );
    let sent = recorded(&demo, 1);
    assert_eq!(sent["session"], "s");
    assert_eq!(sent["text"], "--help");
    assert!(sent.get("turn").is_none());

    let send = |turn: &str| {
        let input = json!({"version":1,"id":"demo","session":"s","turn":turn,"text":"调整"});
        repo.exec(
            agent_bin(),
            &repo.repo,
            &["host", "steer"],
            &[],
            Some(input.to_string().as_bytes()),
        )
    };
    let matched = send("t1");
    assert_eq!(matched.json, cli.json);
    assert_eq!(recorded(&demo, 3)["turn"], "t1");
    let mismatch = send("t2");
    assert_eq!(mismatch.code, 1);
    assert_eq!(mismatch.json["error"], "uncertain");
    assert_eq!(recorded(&demo, 5)["turn"], "t2");
}

#[test]
fn steer_requires_the_host_to_support_stopping_first() {
    let repo = repository();
    let demo = adapter(&repo, "demo");
    script(
        &demo,
        0,
        "",
        &json!({"version":1,"id":"demo","session_steer":true}),
    );
    let out = repo.exec(
        agent_bin(),
        &repo.repo,
        &["steer", "demo", "s", "--text", "立即处理", "--json"],
        &[],
        None,
    );
    assert_eq!(out.json["error"], "steer_unsupported", "{out:?}");
}
