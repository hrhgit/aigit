use super::{adapter, agent_bin, recorded, repository, script};
use aigit_test_kit::TestRepo;
use serde_json::json;
use std::fs;

pub(super) fn initialized() -> TestRepo {
    let repo = repository();
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    repo.link_bin(agent_bin(), "aigit-agent");
    repo
}

#[test]
fn launch_dry_run_and_foreground_preserve_the_selected_host_and_arguments() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let other = adapter(&repo, "other");
    let native = repo.link_bin(&demo, "native host");
    let dir = repo.repo.join("nested dir");
    fs::create_dir(&dir).unwrap();

    let session = "e6a1402b-b6b5-4013-80d8-000000000001";
    let prompt = "--请解释引号 \"与空格\" & > should-not-exist";
    let request = json!({
        "version":1, "id":"demo", "session":session,
        "model":"picked-model", "effort":"high", "prompt":prompt
    });
    let argv = [
        "native",
        "--session",
        session,
        "--model",
        "picked-model",
        "--effort",
        "high",
        "--",
        prompt,
    ];
    let plan = json!({"program":native,"args":argv});
    let metadata = json!({"version":1,"id":"demo","session_launch":true});
    let response = json!({"version":1,"id":"demo","ok":true,"plan":plan});
    for index in [0, 2] {
        script(&demo, index, "", &metadata);
        script(&demo, index + 1, "", &response);
    }
    let args = [
        "-C",
        dir.to_str().unwrap(),
        "agent",
        "start",
        "demo",
        "--resume",
        session,
        "--model",
        "picked-model",
        "--effort",
        "high",
        "--prompt",
        prompt,
    ];
    let dry_args = [args.as_slice(), &["--dry-run", "--json"]].concat();
    let dry = repo.aigit_plain(&repo.root, &dry_args, &[], None);
    assert_eq!(dry.code, 0, "{dry:?}");
    assert_eq!(dry.json["ok"], true);
    assert_eq!(dry.json["agent"], "demo");
    assert_eq!(dry.json["plan"], plan);
    assert!(fs::read(demo.with_extension("0.in")).unwrap().is_empty());
    assert_eq!(recorded(&demo, 1), request);
    assert!(
        !dir.join("native.argv").exists(),
        "dry run launched native host"
    );

    let terminal_input = b"next turn input\n";
    let out = repo.aigit_plain(
        &repo.root,
        &args,
        &[
            ("AIGIT_AGENT", "claude/parent"),
            ("OUTER_SESSION_ID", session),
        ],
        Some(terminal_input),
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(recorded(&demo, 3), request);
    assert_eq!(
        fs::read_to_string(dir.join("native.argv")).unwrap(),
        argv[1..].join("\0")
    );
    assert_eq!(fs::read(dir.join("native.stdin")).unwrap(), terminal_input);
    assert!(!dir.join("should-not-exist").exists());
    assert!(!other.with_extension("0.in").exists());
}

#[test]
fn unattended_launch_needs_a_prompt_and_a_declaring_adapter() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let native = repo.link_bin(&demo, "native host");
    let plain = json!({"version":1,"id":"demo","session_launch":true});
    let mut able = plain.clone();
    able["unattended_launch"] = json!(true);
    script(&demo, 0, "", &plain);
    script(&demo, 1, "", &able);
    script(
        &demo,
        2,
        "",
        &json!({"version":1,"id":"demo","ok":true,"plan":{"program":native,"args":["native"]}}),
    );
    let start = |args: &[&str]| {
        let args = [
            &["agent", "start", "demo", "--dry-run", "--unattended"][..],
            args,
        ]
        .concat();
        repo.aigit_raw(&repo.repo, &args, &[], None)
    };
    assert_eq!(start(&[]).json["error"], "usage");
    assert!(!demo.with_extension("0.in").exists());
    assert_eq!(
        start(&["--prompt", "work"]).json["error"],
        "unattended_unsupported"
    );
    assert_eq!(start(&["--prompt", "work"]).code, 0);
    assert_eq!(recorded(&demo, 2)["unattended"], true);
}

#[test]
fn models_come_from_the_adapter_and_one_failure_does_not_hide_the_rest() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let legacy = adapter(&repo, "legacy");
    let list = json!({"complete":true,"models":[{"model":"m1","efforts":["low","high"]}]});
    let metadata = json!({"version":1,"id":"demo","model_list":true});
    let refused = json!({"version":1,"id":"demo","ok":false,"error":"signed_out","message":"x"});
    for (n, reply) in [
        json!({"version":1,"id":"demo","ok":true,"list":list}),
        refused,
        json!({"version":1,"id":"demo","ok":true,"list":list}),
    ]
    .iter()
    .enumerate()
    {
        script(&demo, n * 2, "", &metadata);
        script(&demo, n * 2 + 1, "", reply);
    }
    script(&legacy, 0, "", &json!({"version":1,"id":"legacy"}));

    let models = |args: &[&str]| {
        let args = [&["agent", "models"][..], args].concat();
        repo.aigit_raw(&repo.repo, &args, &[], None)
    };
    let one = models(&["demo"]);
    assert_eq!(one.code, 0, "{one:?}");
    assert_eq!(
        one.json,
        json!({"ok":true,"agent":"demo","complete":true,"models":list["models"]})
    );
    assert_eq!(models(&["demo"]).json["error"], "signed_out");
    assert_eq!(models(&["nobody"]).json["error"], "host_unavailable");

    let all = models(&[]);
    assert_eq!(all.code, 0, "{all:?}");
    let find = |id: &str| {
        let hosts = all.json["hosts"].as_array().unwrap();
        hosts.iter().find(|h| h["agent"] == id).unwrap().clone()
    };
    assert_eq!(find("demo")["models"], list["models"]);
    assert_eq!(find("legacy")["error"], "models_unsupported");
}

#[test]
fn paused_sync_skips_automatic_model_collection_but_allows_manual_publication() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    repo.config("aigit.onEvent", "agent");
    repo.config("aigit-multi.remote", "origin");
    repo.config("aigit-multi.paused", "true");
    let reference = "refs/aigit/facts/agent";
    let metadata = json!({"version":1,"id":"demo","model_list":true});
    for (index, model) in ["manual", "resumed"].iter().enumerate() {
        let list = json!({"complete":true,"models":[{"model":model,"efforts":[]}]});
        let reply = json!({"version":1,"id":"demo","ok":true,"list":list});
        script(&demo, index * 2, "", &metadata);
        script(&demo, index * 2 + 1, "", &reply);
    }
    let tick = |envs: &[(&str, &str)]| {
        let out = repo.aigit_plain(&repo.repo, &["agent", "_tick"], envs, None);
        assert_eq!(out.code, 0, "{out:?}");
    };
    let published_model = || {
        let blob = repo.git(&repo.repo, &["cat-file", "blob", reference]);
        let report: serde_json::Value = serde_json::from_str(&blob).unwrap();
        let hosts = report["hosts"].as_array().unwrap();
        let demo = hosts.iter().find(|host| host["agent"] == "demo").unwrap();
        demo["models"][0]["model"].clone()
    };

    tick(&[]);
    assert!(!demo.with_extension("0.in").exists());
    assert_ne!(
        repo.git_try(&repo.repo, &["rev-parse", "--verify", reference])
            .code,
        0
    );
    repo.aigit(&repo.repo, &["agent", "models", "--publish"]);
    assert_eq!(published_model(), "manual");

    repo.config("aigit-multi.paused", "false");
    tick(&[
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "aigit-multi.paused"),
        ("GIT_CONFIG_VALUE_0", "yes"),
    ]);
    assert!(!demo.with_extension("2.in").exists());
    assert_eq!(published_model(), "manual");
    tick(&[]);
    assert_eq!(published_model(), "resumed");
}

#[test]
fn recent_asks_the_adapter_for_one_session() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let metadata = json!({"version":1,"id":"demo","session_recent":true});
    let said = json!([{"at":5,"who":"agent","text":"on it"}]);
    script(&demo, 0, "", &metadata);
    script(
        &demo,
        1,
        "",
        &json!({"version":1,"id":"demo","ok":true,"said":said}),
    );
    script(&demo, 2, "", &json!({"version":1,"id":"demo"}));
    let recent = |args: &[&str]| {
        let args = [&["agent", "recent"][..], args].concat();
        repo.aigit_raw(&repo.repo, &args, &[], None).json
    };
    assert_eq!(recent(&["demo"])["error"], "usage");
    assert_eq!(
        recent(&["demo", "s1", "--last", "3"]),
        json!({"ok":true,"agent":"demo","session":"s1","recent":said})
    );
    assert_eq!(
        recorded(&demo, 1),
        json!({"version":1,"id":"demo","session":"s1","last":3})
    );
    assert_eq!(recent(&["demo", "s1"])["error"], "recent_unsupported");
}

#[test]
fn recent_marker_checks_absence_only_with_a_window_aware_adapter() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let metadata = json!({"version":1,"id":"demo","session_recent":true});
    let covered =
        json!({"version":1,"id":"demo","session_recent":true,"session_recent_window":true});
    let absent = json!({"version":1,"id":"demo","ok":true,"marker_match":"missing"});
    script(&demo, 0, "", &metadata);
    script(&demo, 1, "", &absent);
    script(&demo, 2, "", &covered);
    script(&demo, 3, "", &absent);
    let recent = || {
        repo.aigit_raw(
            &repo.repo,
            &[
                "agent",
                "recent",
                "demo",
                "s1",
                "--find",
                "[aigit-message:a:1]",
                "--after",
                "123",
                "--route",
                "steer",
                "--turn",
                "t2",
                "--json",
            ],
            &[],
            None,
        )
        .json
    };
    assert_eq!(recent()["marker_match"], "unknown");
    assert!(recorded(&demo, 1).get("window").is_none());
    assert_eq!(recent()["marker_match"], "missing");
    assert_eq!(
        recorded(&demo, 3),
        json!({
            "version":1,"id":"demo","session":"s1","last":1,"marker":"[aigit-message:a:1]",
            "window":{"after":123,"route":"steer","turn":"t2"}
        })
    );
}

#[test]
fn launch_stops_when_capability_is_absent_or_the_adapter_refuses() {
    let repo = initialized();
    let legacy = adapter(&repo, "legacy");
    let demo = adapter(&repo, "demo");
    let native = repo.link_bin(&demo, "native host");
    script(&legacy, 0, "", &json!({"version":1,"id":"legacy"}));
    let metadata = json!({"version":1,"id":"demo","session_launch":true});
    let refused = json!({
        "version":1, "id":"demo", "ok":false, "error":"unsupported_effort",
        "message":"adapter rejected requested effort",
        "plan":{"program":native,"args":["native"]}
    });
    for index in [0, 2] {
        script(&demo, index, "", &metadata);
        script(&demo, index + 1, "", &refused);
    }

    let start = |id: &str, args: &[&str]| {
        let args = [&["agent", "start", id, "--dry-run"][..], args].concat();
        let out = repo.aigit_raw(&repo.repo, &args, &[], None);
        assert_eq!(out.code, 1, "{out:?}");
        assert_eq!(out.json["ok"], false);
        out.json
    };
    assert_eq!(start("legacy", &[])["error"], "launch_unsupported");
    assert!(!legacy.with_extension("1.in").exists());

    assert_eq!(
        start("demo", &["--effort", "unknown"])["error"],
        "unsupported_effort"
    );
    assert_eq!(
        recorded(&demo, 1),
        json!({
            "version":1, "id":"demo", "session":null, "model":null,
            "effort":"unknown", "prompt":null
        })
    );
    let out = repo.aigit_plain(
        &repo.repo,
        &["agent", "start", "demo", "--effort", "unknown"],
        &[],
        None,
    );
    assert_eq!(out.code, 1, "{out:?}");
    assert_eq!(recorded(&demo, 3), recorded(&demo, 1));
    assert!(!repo.repo.join("native.argv").exists());
}

#[test]
fn speed_requires_unattended_and_an_explicit_host_capability() {
    let repo = initialized();
    let demo = adapter(&repo, "demo");
    let mut metadata =
        json!({"version":1,"id":"demo","session_launch":true,"unattended_launch":true});
    script(&demo, 0, "", &metadata);
    metadata["launch_speed"] = json!(true);
    script(&demo, 1, "", &metadata);
    script(
        &demo,
        2,
        "",
        &json!({"version":1,"id":"demo","ok":true,"plan":{"program":demo,"args":[]}}),
    );
    let start = |args: &[&str]| {
        let args = [
            &["agent", "start", "demo", "--dry-run", "--prompt", "work"][..],
            args,
        ]
        .concat();
        repo.aigit_raw(&repo.repo, &args, &[], None)
    };
    assert_eq!(start(&["--speed", "fast"]).json["error"], "usage");
    assert_eq!(
        start(&["--unattended", "--speed", "other"]).json["error"],
        "usage"
    );
    assert_eq!(
        start(&["--unattended", "--speed", "fast"]).json["error"],
        "speed_unsupported"
    );
    assert_eq!(start(&["--unattended", "--speed", "standard"]).code, 0);
    assert_eq!(recorded(&demo, 2)["speed"], "standard");
}

#[cfg(unix)]
#[path = "codex_turn.rs"]
mod codex_turn;
