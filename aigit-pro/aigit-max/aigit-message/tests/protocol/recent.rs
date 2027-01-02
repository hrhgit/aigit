use super::{TestRepo, Value, json, message_bin, saved};

#[test]
fn activity_requests_one_batch_per_host_and_keeps_previous_entries_on_partial_failure() {
    let mut repo = TestRepo::new("aigit-message", "recent-batch", message_bin());
    let script = repo.root.join("fake-aigit");
    repo.write_exec(&script, r#"#!/bin/sh
case "$*" in
  "agent sessions --json") echo '{"ok":true,"sessions":[{"session":"alpha/s1","dir":"a"},{"session":"alpha/s2","dir":"b"},{"session":"beta/s3","dir":"c","phase":"idle","idle_at":20000},{"session":"alpha/gone","dir":"d","phase":"ended"}]}' ;;
  "agent turns --since "*" --json") echo '{"ok":true,"turns":[]}' ;;
  "agent recent --input --json")
    request=$(cat)
    case "$request" in
     *'"host":"alpha"'*) printf %s "$request" >> alpha.requests; cat alpha.json ;;
     *'"host":"beta"'*) printf %s "$request" >> beta.requests; echo '{"ok":true,"agent":"beta","results":[{"session":"s3","ok":true,"recent":[]}]}' ;;
     *) exit 2 ;;
    esac ;;
  *) exit 2 ;;
esac
"#);
    repo.set_env("AIGIT_EXE", script.to_string_lossy().into_owned());
    let refresh = |rows: Value| {
        repo.write(
            &repo.repo,
            "alpha.json",
            &json!({"ok":true,"agent":"alpha","results":rows}).to_string(),
        );
        let request = json!({"protocol":1,"op":"refresh","machine":"m"});
        let reply = repo.exec(
            message_bin(),
            &repo.repo,
            &["multi-facts", "--json"],
            &[],
            Some(&serde_json::to_vec(&request).unwrap()),
        );
        assert_eq!(reply.code, 0, "{reply:?}");
        let state: Value = serde_json::from_slice(&saved(&repo)).unwrap();
        state["activity"]["m"]["entries"].clone()
    };
    let first = refresh(json!([
        {"ok":true,"session":"s1","recent":[1]},
        {"ok":true,"session":"s2","recent":[2]}
    ]));
    assert_eq!(first.as_object().unwrap().len(), 3);
    assert_eq!(first["beta/s3"]["recent"], json!([]));
    let second = refresh(json!([
        {"ok":false,"session":"s1","error":"missing"},
        {"ok":true,"session":"s2","recent":[3]}
    ]));
    assert_eq!(second["alpha/s1"], first["alpha/s1"]);
    assert_eq!(second["alpha/s2"]["recent"], json!([3]));
    let alpha = json!({"host":"alpha","sessions":["s1","s2"]}).to_string();
    assert_eq!(repo.read(&repo.repo, "alpha.requests"), alpha.repeat(2));
    assert_eq!(
        repo.read(&repo.repo, "beta.requests"),
        json!({"host":"beta","sessions":["s3"]}).to_string()
    );
}
