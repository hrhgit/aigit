//! 直接运行消息插件，核对接收、本地保存及下一次转发三处看到的数据。
use aigit_plugin_kit::{
    platform::git_program,
    testing::{RunOut, TestRepo},
};
use serde_json::{Value, json};
use std::fs;

const PROGRAM: &str = env!("CARGO_BIN_EXE_aigit-message");
const MESSAGE_REF: &str = "refs/aigit/facts/message";

fn mail(sender: &str) -> Value {
    let id = format!("{sender}:1");
    json!({"format":1,"clock":1,"messages":{
        (id.clone()):{"id":id,"clock":1,"from_machine":sender,"to_machine":"b","body":"hi"}
    }})
}

fn receive(repo: &TestRepo, states: &[(&str, Value)]) -> RunOut {
    let mut sources = json!({});
    for (machine, state) in states {
        let blob = repo.exec(
            git_program(),
            &repo.repo,
            &["hash-object", "-w", "--stdin"],
            &[],
            Some(&serde_json::to_vec(state).unwrap()),
        );
        assert_eq!(blob.code, 0, "{blob:?}");
        sources[*machine] = json!(blob.out.trim());
    }
    let request = json!({"protocol":1,"op":"receive","machine":"b","sources":sources});
    repo.exec(
        PROGRAM,
        &repo.repo,
        &["multi-facts", "--json"],
        &[],
        Some(&serde_json::to_vec(&request).unwrap()),
    )
}

fn saved(repo: &TestRepo) -> Vec<u8> {
    let local = fs::read(repo.data_dir().join("message/state.json")).unwrap();
    let published = repo.git(&repo.repo, &["cat-file", "blob", MESSAGE_REF]);
    assert_eq!(local, published.as_bytes());
    local
}

#[test]
fn mixed_optional_reports_and_minimal_mail_survive_repeated_receive_and_republish() {
    let repo = TestRepo::new("aigit-message", "mixed", PROGRAM);
    let mut extended = mail("c");
    extended["messages"]["a:1"] = mail("a")["messages"]["a:1"].clone();
    extended["messages"]["a:1"]["trace"] = json!({"route":["a","c"]});
    extended["sessions"] = json!({"c":{"seen_at":8,"sessions":"unknown layout"}});
    extended["capabilities"] = json!({"c":{"seen_at":7,"agents":{"codex":{"extra":[1,2]}}}});
    extended["future"] = json!({"c":{"seen_at":9,"value":true}});
    let states = [("a", mail("a")), ("c", extended)];
    let first = receive(&repo, &states);
    assert_eq!(first.code, 0, "{first:?}");
    assert_eq!(first.json["result"]["merged_sources"], 2);
    let original = saved(&repo);
    let actual: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(actual["messages"].as_object().unwrap().len(), 2);
    for name in ["sessions", "capabilities", "future"] {
        assert_eq!(actual[name], states[1].1[name]);
    }
    assert_eq!(
        actual["messages"]["a:1"]["trace"],
        json!({"route":["a","c"]})
    );
    assert_eq!(actual["messages"]["c:1"]["body"], "hi");
    let again = receive(&repo, &states);
    assert_eq!(again.code, 0, "{again:?}");
    assert_eq!(saved(&repo), original);
}

#[test]
fn incompatible_base_rejects_batch_without_replacing_local_or_published_state() {
    let repo = TestRepo::new("aigit-message", "base", PROGRAM);
    let initial = receive(&repo, &[("a", mail("a"))]);
    assert_eq!(initial.code, 0, "{initial:?}");
    let original = saved(&repo);
    let mut incompatible = mail("d");
    incompatible["format"] = json!(99);
    let mut conflict = mail("a");
    conflict["messages"]["a:1"]["to_agent"] = json!("codex");
    let mut incomplete = mail("d");
    incomplete["messages"]["d:1"]
        .as_object_mut()
        .unwrap()
        .remove("body");
    for bad in [incompatible, conflict, incomplete] {
        let failed = receive(&repo, &[("c", mail("c")), ("d", bad)]);
        assert_ne!(failed.code, 0, "{failed:?}");
        assert_eq!(failed.json["error"], "format");
        assert_eq!(saved(&repo), original);
    }
}
