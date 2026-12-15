use super::*;
use serde_json::json;

fn call(op: Op, hosts: &[&str], expect: &[&str]) -> Call {
    Call {
        candidates: BTreeMap::new(),
        op,
        scope: Scope::Project,
        dirs: vec![PathBuf::from("/w/a"), PathBuf::from("/w/b")],
        hosts: hosts.iter().map(|s| s.to_string()).collect(),
        expect: expect.iter().map(|s| s.to_string()).collect(),
        cwd: PathBuf::from("/w/a"),
    }
}

fn dirs() -> Vec<String> {
    vec!["/w/a".into(), "/w/b".into()]
}

fn item(dir: &str, installed: bool, changed: bool) -> Value {
    json!({"dir": dir, "installed": installed, "changed": changed, "message": ""})
}

fn host(id: &str, items: Vec<Value>) -> Value {
    json!({"id": id, "ok": true, "message": "", "items": items})
}

#[test]
fn ids_follow_the_extension_host_protocol_including_former_builtins() {
    assert!(validate_id("demo").is_ok());
    assert!(validate_id("claude").is_ok());
    assert!(validate_id("codex").is_ok());
    assert!(validate_id("agy").is_ok());
    assert!(validate_id("dsh").is_ok());
    assert!(validate_id("a1-b").is_ok());
    assert!(validate_id(&format!("a{}", "b".repeat(47))).is_ok());
    for bad in ["", "Demo", "1a", "-a", "a_b", "a.b"] {
        assert!(validate_id(bad).is_err(), "{bad}");
    }
    assert!(validate_id(&format!("a{}", "b".repeat(48))).is_err());

    let error = check_requested(&Registry::default(), "dsh").unwrap_err();
    assert_eq!(error.code, "host_not_registered");
    assert!(error.message.contains("aigit-agent.host.dsh.path"));
}

#[test]
fn old_or_foreign_output_is_unsupported() {
    for out in [&b""[..], b"usage: aigit-agent", b"[]", b"{\"ok\":true}"] {
        let e = parse_answer(out, b"error: unrecognized subcommand", 2).unwrap_err();
        assert_eq!(e.code, "host_setup_unsupported", "{out:?}");
    }
    let e = parse_answer(br#"{"version":2,"ok":true,"hosts":[]}"#, b"", 0).unwrap_err();
    assert_eq!(e.code, "host_setup_unsupported");
}

#[test]
fn exit_code_must_match_ok() {
    let c = call(Op::Install, &[], &[]);
    let ok = json!({"version": 1, "ok": true, "hosts": []});
    assert_eq!(
        check_answer(&ok, 1, &dirs(), &c).unwrap_err().code,
        "host_setup_protocol"
    );
    let failed = json!({"version": 1, "ok": false, "message": "no repo", "hosts": []});
    let e = check_answer(&failed, 1, &dirs(), &c).unwrap_err();
    assert_eq!(e.code, "host_setup_failed");
    assert!(e.message.contains("no repo"));
    let silent = json!({"version": 1, "ok": false,
        "hosts": [host("demo", vec![item("/w/a", true, false), item("/w/b", true, false)])]});
    assert_eq!(
        check_answer(&silent, 1, &dirs(), &c).unwrap_err().code,
        "host_setup_protocol"
    );
}

#[test]
fn per_host_problems_fail_only_that_host() {
    let c = call(Op::Install, &[], &["demo", "gone", "short", "half"]);
    let val = json!({"version": 1, "ok": true, "hosts": [
        host("demo", vec![item("/w/a", true, true), item("/w/b", true, false)]),
        host("short", vec![item("/w/a", true, true)]),
        host("half", vec![item("/w/a", true, true), item("/w/b", false, false)]),
    ]});
    let batch = check_answer(&val, 0, &dirs(), &c).unwrap();
    let by = |id: &str| batch.hosts.iter().find(|h| h.id == id).unwrap();
    assert!(by("demo").ok && by("demo").any_changed());
    assert!(!by("gone").ok, "missing expected host is a failure");
    assert!(!by("short").ok && by("short").items.is_empty());
    assert!(!by("half").ok && by("half").message.contains("/w/b"));
    assert!(!batch.ok());
}

#[test]
fn duplicate_or_unrequested_hosts_are_protocol_errors() {
    let both = vec![item("/w/a", true, false), item("/w/b", true, false)];
    let dup = json!({"version": 1, "ok": true,
        "hosts": [host("demo", both.clone()), host("demo", both.clone())]});
    let c = call(Op::Check, &[], &[]);
    assert_eq!(
        check_answer(&dup, 0, &dirs(), &c).unwrap_err().code,
        "host_setup_protocol"
    );
    let extra = json!({"version": 1, "ok": true,
        "hosts": [host("demo", both.clone()), host("other", both)]});
    let only = call(Op::Check, &["demo"], &["demo"]);
    assert_eq!(
        check_answer(&extra, 0, &dirs(), &only).unwrap_err().code,
        "host_setup_protocol"
    );
}

#[test]
fn remove_must_leave_nothing_installed() {
    let c = call(Op::Remove, &["demo"], &["demo"]);
    let val = json!({"version": 1, "ok": true,
        "hosts": [host("demo", vec![item("/w/a", false, true), item("/w/b", true, false)])]});
    let batch = check_answer(&val, 0, &dirs(), &c).unwrap();
    assert!(!batch.ok());
    let plan = call(Op::RemovePlan, &["demo"], &["demo"]);
    assert!(check_answer(&val, 0, &dirs(), &plan).unwrap().ok());
}

#[test]
fn scopes_and_affects_are_validated_and_drive_supports_project() {
    let mut g = call(Op::Check, &[], &["g", "dual", "old"]);
    g.scope = Scope::Global;
    let ok = vec![item("/w/a", true, false), item("/w/b", true, false)];
    let val = json!({"version": 1, "ok": true, "hosts": [
        {"id":"g","ok":true,"message":"","items":ok,"scopes":["global"],"affects":["/cfg"]},
        {"id":"dual","ok":true,"message":"","items":ok,"scopes":["global","project"]},
        {"id":"old","ok":true,"message":"","items":ok},
    ]});
    let batch = check_answer(&val, 0, &dirs(), &g).unwrap();
    let by = |id: &str| batch.hosts.iter().find(|h| h.id == id).unwrap();
    assert!(!by("g").supports_project(Scope::Global));
    assert!(by("dual").supports_project(Scope::Global));
    assert!(!by("old").supports_project(Scope::Global));
    assert!(!HostResult::failed("g", "rejected").supports_project(Scope::Project));
    let bad_scope = json!({"version":1,"ok":true,"hosts":[
        {"id":"g","ok":true,"message":"","items":ok,"scopes":["global"]},
        {"id":"bad","ok":true,"message":"","items":ok,"scopes":["project"],"affects":[""]},
    ]});
    let p = call(Op::Check, &[], &["g", "bad"]);
    let bad_batch = check_answer(&bad_scope, 0, &dirs(), &p).unwrap();
    assert!(bad_batch.hosts.iter().all(|h| !h.ok));
}

#[test]
fn failed_before_write_tracks_structured_written_flag() {
    let c = call(
        Op::Install,
        &["pre", "post", "old"],
        &["pre", "post", "old"],
    );
    let val = json!({"version": 1, "ok": false, "hosts": [
        {"id":"pre","ok":false,"written":false,"message":"blocked","items":[]},
        {"id":"post","ok":false,"written":true,"message":"failed after write","items":[]},
        {"id":"old","ok":false,"message":"legacy base without written","items":[]},
    ]});
    let batch = check_answer(&val, 1, &dirs(), &c).unwrap();
    let by = |id: &str| batch.hosts.iter().find(|h| h.id == id).unwrap();
    assert!(by("pre").failed_before_write());
    assert!(!by("post").failed_before_write());
    assert!(!by("old").failed_before_write());
}
