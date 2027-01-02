//! 直接运行消息插件，核对接收、本地保存及下一次转发三处看到的数据。
use aigit_plugin_kit::platform::git_program;
use aigit_test_kit::{RunOut, TestRepo};
use serde_json::{Value, json};
use std::fs;

fn message_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-message")
}
const MESSAGE_REF: &str = "refs/aigit/facts/message";

#[cfg(unix)]
#[path = "protocol/recovery.rs"]
mod recovery;

#[path = "protocol/reply.rs"]
mod reply;

#[cfg(unix)]
#[path = "protocol/recent.rs"]
mod recent;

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
        message_bin(),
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
#[cfg(unix)]
fn a_dispatched_session_gets_one_follow_up_even_after_repeated_sync() {
    let repo = TestRepo::new("aigit-message", "follow-up", message_bin());
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    repo.config("aigit-card.ready.dispatch", "v1");
    repo.write_exec(
        repo.bin_dir.join("aigit-card"),
        r#"#!/bin/sh
test "$1" = follow-up && test "$3" = demo/s1 && test "$5" = a:1 && test "$8" = --steer || exit 1
echo sent >> calls
echo '{"ok":true,"card":"a1b2c3d4"}'
"#,
    );
    let mut state = mail("a");
    state["messages"]["a:1"]["to_agent"] = json!("demo");
    state["messages"]["a:1"]["to_session"] = json!("s1");
    for _ in 0..2 {
        let result = receive(&repo, &[("a", state.clone())]);
        assert_eq!(result.code, 0, "{result:?}");
        let attempt = &result.json["result"]["deliveries"][0]["attempts"][0];
        assert_eq!(attempt["outcome"]["status"], "dispatched", "{attempt}");
        assert_eq!(attempt["outcome"]["card"], "a1b2c3d4");
    }
    assert_eq!(repo.read(&repo.repo, "calls"), "sent\n");
}

#[test]
#[cfg(unix)]
fn new_session_address_dispatches_once_and_never_replays_old_machine_mail() {
    let repo = TestRepo::new("aigit-message", "new-session", message_bin());
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    repo.config("aigit-card.ready.dispatch", "v1");
    repo.write_exec(
        repo.bin_dir.join("aigit-card"),
        r#"#!/bin/sh
test "$1" = follow-up && test "$3" = demo && test "$5" = a:1 || exit 1
echo "$7" >> calls
echo '{"ok":true,"card":"a1b2c3d4"}'
"#,
    );
    let mut state = mail("a");
    state["messages"]["a:1"]["to_agent"] = json!("demo");
    state["messages"]["a:1"]["to_session"] = json!("@new:v1");
    for _ in 0..2 {
        let result = receive(&repo, &[("a", state.clone()), ("old", mail("old"))]);
        assert_eq!(result.code, 0, "{result:?}");
        let deliveries = result.json["result"]["deliveries"].as_array().unwrap();
        assert_eq!(deliveries.len(), 1);
        let attempt = &deliveries[0]["attempts"][0];
        assert_eq!(attempt["outcome"]["status"], "dispatched", "{attempt}");
        assert_eq!(attempt["outcome"]["card"], "a1b2c3d4");
        assert!(attempt["session"].is_null());
    }
    assert_eq!(
        repo.read(&repo.repo, "calls"),
        "来自 a 的跨机器消息：\n[aigit-message:a:1]\nhi\n"
    );
}

#[test]
fn mixed_optional_reports_and_minimal_mail_survive_repeated_receive_and_republish() {
    let repo = TestRepo::new("aigit-message", "mixed", message_bin());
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
fn unchanged_sources_reuse_the_merge_and_repair_a_missing_or_wrong_publication() {
    let repo = TestRepo::new("aigit-message", "reuse", message_bin());
    let states = [("a", mail("a")), ("c", mail("c"))];
    assert_eq!(receive(&repo, &states).code, 0);
    let original = saved(&repo);
    let path = repo.data_dir().join("message/state.json");
    let unchanged = std::time::UNIX_EPOCH + std::time::Duration::from_secs(12345);
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(unchanged)
        .unwrap();
    let modified = || fs::metadata(&path).unwrap().modified().unwrap();
    let stamp = modified();

    // A machine leaving or returning cannot cause an old message to disappear.
    for sources in [&states[..], &states[..1], &[], &states[..]] {
        let reply = receive(&repo, sources);
        assert_eq!(reply.code, 0, "{reply:?}");
        assert_eq!(reply.json["result"]["merged_sources"], sources.len());
        assert_eq!(saved(&repo), original);
        assert_eq!(modified(), stamp);
    }
    repo.git(&repo.repo, &["update-ref", "-d", MESSAGE_REF]);
    assert_eq!(receive(&repo, &states).code, 0);
    assert_eq!(saved(&repo), original);
    let other = repo.exec(
        git_program(),
        &repo.repo,
        &["hash-object", "-w", "--stdin"],
        &[],
        Some(b"other"),
    );
    repo.git(&repo.repo, &["update-ref", MESSAGE_REF, other.out.trim()]);
    assert_eq!(receive(&repo, &states).code, 0);
    assert_eq!(saved(&repo), original);
    assert_eq!(modified(), stamp);

    // A restored state file invalidates the receipt even with the same sources.
    fs::write(&path, mail("a").to_string()).unwrap();
    assert_eq!(receive(&repo, &states).code, 0);
    assert_eq!(saved(&repo), original);
    fs::remove_file(&path).unwrap();
    assert_eq!(receive(&repo, &states).code, 0);
    assert_eq!(saved(&repo), original);
}

#[test]
fn incompatible_base_rejects_batch_without_replacing_local_or_published_state() {
    let repo = TestRepo::new("aigit-message", "base", message_bin());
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

fn turn(start: u64, session: &str) -> Value {
    json!({"agent":"codex","session":session,"start":start,"end":null,"state":"running"})
}

fn turn_view(repo: &TestRepo) -> Vec<Value> {
    let output = repo.exec(message_bin(), &repo.repo, &["turns", "--json"], &[], None);
    assert_eq!(output.code, 0, "{output:?}");
    assert_eq!(output.json["ok"], true);
    output.json["machines"].as_array().unwrap().clone()
}

#[test]
fn turn_view_reads_merged_machines_and_distinguishes_missing_from_empty() {
    let repo = TestRepo::new("aigit-message", "remote-turns", message_bin());
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    let local_view = turn_view(&repo);
    assert_eq!(local_view.len(), 1);
    assert_eq!(local_view[0]["local"], true);
    assert!(local_view[0]["turns"].is_null() && local_view[0]["turns_at"].is_null());
    assert!(!repo.data_dir().join("message/state.json").exists());

    let actual = turn(17, "remote-session");
    let remote = json!({
        "format":1, "clock":0, "messages":{},
        "turns":{"other":{"seen_at":18,"turns":[actual]},"empty":{"seen_at":19,"turns":[]}},
        "sessions":{"other":{"seen_at":16,"sessions":[{
            "agent":"codex","session":"remote-session","dir":"/other","title":"Review","idle_since":null
        }]},"legacy":{"seen_at":21,"sessions":[]}}
    });
    let received = receive(&repo, &[("other", remote)]);
    assert_eq!(received.code, 0, "{received:?}");
    let original = saved(&repo);
    let machines = turn_view(&repo);
    let machine = |id| machines.iter().find(|row| row["machine"] == id).unwrap();
    assert_eq!(machine("other")["local"], false);
    assert_eq!(machine("other")["turns_at"], 18);
    assert_eq!(machine("other")["turns"], json!([actual]));
    assert_eq!(machine("other")["sessions_at"], 16);
    assert_eq!(machine("other")["sessions"][0]["title"], "Review");
    assert_eq!(machine("empty")["turns"], json!([]));
    assert_eq!(machine("empty")["turns_at"], 19);
    assert!(machine("legacy")["turns"].is_null() && machine("legacy")["turns_at"].is_null());
    assert_eq!(saved(&repo), original);
    let text = repo.exec(message_bin(), &repo.repo, &["turns"], &[], None);
    assert_eq!(text.code, 0, "{text:?}");
    assert_eq!(text.out.lines().count(), machines.len());
}

#[cfg(unix)]
#[test]
fn turn_refresh_caps_and_projects_records_and_preserves_report_on_failure() {
    use aigit_plugin_kit::now;

    let mut repo = TestRepo::new("aigit-message", "refresh-turns", message_bin());
    let script = repo.root.join("fake-aigit");
    let start = now() as u64 - 600;
    let mut records: Vec<_> = (0..501).rev().map(|i| turn(start + i, "s")).collect();
    for row in &mut records {
        *row = json!({"session":"codex/s","outcome":"running","start":row["start"],"end":null});
    }
    records[0]["text"] = json!("private original prompt");
    records[0]["reply"] = json!("private assistant response");
    records[0]["dir"] = json!("/private/path");
    records[0]["last_seen"] = json!(start + 501);
    let first_reply = json!({"ok":true,"turns":records});
    repo.write(&repo.repo, "turn-reply.json", &first_reply.to_string());
    repo.write_exec(
        &script,
        r#"#!/bin/sh
touch "started-$2"
for i in $(seq 1 150); do
  if [ -f started-sessions ] && [ -f started-turns ]; then
    break
  fi
  sleep 0.02
done
test -f started-sessions && test -f started-turns || exit 3
case "$*" in
  "agent sessions --json") echo '{"ok":true,"sessions":[]}' ;;
  "agent turns --since "*" --json")
    echo "$4" > query-since
    cat turn-reply.json
    test ! -f broken
    ;;
  *) exit 2 ;;
esac
"#,
    );
    repo.set_env("AIGIT_EXE", script.to_string_lossy().into_owned());
    let refresh = || {
        let request = json!({"protocol":1,"op":"refresh","machine":"b"});
        let response = repo.exec(
            message_bin(),
            &repo.repo,
            &["multi-facts", "--json"],
            &[],
            Some(&serde_json::to_vec(&request).unwrap()),
        );
        assert_eq!(response.code, 0, "{response:?}");
        serde_json::from_slice::<Value>(&saved(&repo)).unwrap()
    };

    let before = now() - 7 * 86400;
    repo.write(&repo.repo, "broken", "");
    assert!(refresh().get("turns").is_none());
    fs::remove_file(repo.repo.join("broken")).unwrap();
    let mut state = refresh();
    let since: i64 = fs::read_to_string(repo.repo.join("query-since"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!((before..=now() - 7 * 86400).contains(&since));
    let state_path = repo.data_dir().join("message/state.json");
    // An earlier timestamp makes any accidental update observable in the same second.
    state["turns"]["b"]["seen_at"] = json!(17);
    fs::write(&state_path, state.to_string()).unwrap();
    let report = &state["turns"]["b"];
    let reported = report["turns"].as_array().unwrap();
    assert_eq!(reported.len(), 500);
    assert_eq!(reported[0], turn(start + 1, "s"));
    assert_eq!(reported[499]["text"], "private original prompt");
    assert_eq!(reported[499]["reply"], "private assistant response");
    assert_eq!(reported[499]["dir"], "/private/path");
    assert_eq!(reported[499]["last_seen"], start + 501);
    assert_eq!(&refresh()["turns"]["b"], report);

    let mut changed_text = first_reply;
    changed_text["turns"][0]["text"] = json!("updated wording");
    repo.write(&repo.repo, "turn-reply.json", &changed_text.to_string());
    let updated = refresh();
    let report = &updated["turns"]["b"];
    assert_eq!(report["turns"][499]["text"], "updated wording");
    assert!(report["seen_at"].as_i64().unwrap() > 17);

    repo.write(&repo.repo, "broken", "");
    repo.write(&repo.repo, "turn-reply.json", r#"{"ok":true,"turns":[]}"#);
    assert_eq!(&refresh()["turns"]["b"], report);

    fs::remove_file(repo.repo.join("broken")).unwrap();
    repo.write(&repo.repo, "turn-reply.json", r#"{"ok":true}"#);
    assert_eq!(&refresh()["turns"]["b"], report);
    repo.write(&repo.repo, "turn-reply.json", r#"{"ok":true,"turns":[]}"#);
    let cleared = refresh();
    assert_eq!(cleared["turns"]["b"]["turns"], json!([]));
    assert!(cleared["turns"]["b"]["seen_at"].as_i64() > report["seen_at"].as_i64());
}
