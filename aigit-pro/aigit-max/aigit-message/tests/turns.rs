//! 网页取各机请求时可以省掉本机原文，仍需本机上报的会话信息。
use aigit_test_kit::TestRepo;
use serde_json::json;

fn message_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-message")
}

#[test]
fn conditional_turns_track_replacements_and_the_requested_fields() {
    let repo = TestRepo::new("aigit-message", "conditional-turns", message_bin());
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    let ask = |args: &[&str]| {
        let mut cmd = vec!["turns", "--json"];
        cmd.extend_from_slice(args);
        let output = repo.exec(message_bin(), &repo.repo, &cmd, &[], None);
        assert_eq!(output.code, 0, "{output:?}");
        output.json
    };
    let first = ask(&[]);
    let local = first["machines"][0]["machine"].as_str().unwrap();
    let data = repo.data_dir().join("message");
    std::fs::create_dir_all(&data).unwrap();
    let write = |time| {
        let turn =
            json!({"agent":"codex","session":"s1","start":time,"end":null,"state":"running"});
        let stored = json!({"format":1, "clock":0, "messages":{},
            "sessions":{(local):{"seen_at":12,"sessions":[]}},
            "turns":{(local):{"seen_at":14,"turns":[turn]},"remote":{"seen_at":14,"turns":[turn]}}
        });
        aigit_plugin_kit::fsutil::write_atomic(
            &data.join("state.json"),
            stored.to_string().as_bytes(),
            false,
            false,
        )
        .unwrap();
    };
    write(11);
    let full = ask(&[]);
    let revision = full["revision"].as_str().unwrap();
    assert!(
        full["machines"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["turns"][0]["start"] == 11)
    );
    let small = ask(&["--skip-local-turns", "--if-revision", revision]);
    let rows = small["machines"].as_array().unwrap();
    let here = rows.iter().find(|m| m["local"] == true).unwrap();
    assert_eq!(here["sessions"], json!([]));
    assert_eq!(here["turns_at"], 14);
    assert!(here["turns"].is_null());
    let revision = small["revision"].as_str().unwrap();
    let same = ask(&["--skip-local-turns", "--if-revision", revision]);
    assert_eq!(same["unchanged"], true);
    assert!(same.get("machines").is_none());
    write(12);
    let changed = ask(&["--skip-local-turns", "--if-revision", revision]);
    let rows = changed["machines"].as_array().unwrap();
    assert_eq!(
        rows.iter().find(|m| m["local"] == false).unwrap()["turns"][0]["start"],
        12
    );
}
