use super::*;

#[test]
fn agent_validation() {
    for good in [
        "claude/5f3a1234",
        "codex/thread-1",
        "agy/conv_2.0",
        "dsh/a/b",
        "9agent/x",
    ] {
        assert!(check_agent(good).is_ok(), "{good}");
    }
    for bad in [
        "",
        "claude",
        "/5f3a",
        "-claude/5f3a",
        ".claude/5f3a",
        "claude code/5f3a",
        "中文/5f3a",
        "claude/",
        "claude/  ",
        "claude/5f3a ",
        "claude/5f3a\nnext",
        "claude/5f3a\rnext",
    ] {
        let err = check_agent(bad).unwrap_err();
        assert_eq!(err.code, "bad_name", "{bad:?}");
    }
}

#[test]
fn machine_name_validation() {
    assert_eq!(
        check_machine_name("laptop").unwrap(),
        Some("laptop".to_string())
    );
    assert_eq!(
        check_machine_name("alice's laptop").unwrap(),
        Some("alice's laptop".to_string())
    );
    assert_eq!(check_machine_name("").unwrap(), None);
    assert_eq!(check_machine_name("   ").unwrap(), None);
    for bad in ["foo\nbar", "foo\n", "foo\rbar", "\nfoo"] {
        assert_eq!(check_machine_name(bad).unwrap_err().code, "bad_name");
    }
}

#[test]
fn machine_trailer_parsing() {
    assert_eq!(
        parse_machine("7f3c9a01 laptop").unwrap(),
        ("7f3c9a01".into(), "laptop".into())
    );
    assert_eq!(
        parse_machine("7f3c9a01 alice's big laptop").unwrap(),
        ("7f3c9a01".into(), "alice's big laptop".into())
    );
    for bad in ["", "onlyid", "id ", " name", "id\tfoo name"] {
        assert_eq!(parse_machine(bad).unwrap_err().code, "bad_name", "{bad:?}");
    }
}

#[test]
fn human_formatting() {
    assert_eq!(
        format_parts("alice", Some("laptop"), Some("claude/5f3a9876")),
        "alice@laptop/claude#5f3a"
    );
    assert_eq!(format_parts("alice", Some("laptop"), None), "alice@laptop");
    assert_eq!(
        format_parts("alice", None, Some("claude/5f3a9876")),
        "alice/claude#5f3a"
    );
    assert_eq!(format_parts("alice", None, None), "alice");
    assert_eq!(
        format_parts("alice", Some("laptop"), Some("codex/ab")),
        "alice@laptop/codex#ab"
    );
}

#[test]
fn trailers_round_trip() {
    let mut msg = "title\n\nAigit-Change: 0123456789abcdef\n".to_string();
    push_trailers(
        &mut msg,
        Some("7f3c9a01"),
        Some("my laptop"),
        Some("claude/5f3a9999"),
    );
    let author = Ident {
        name: "alice".into(),
        email: "alice@example.com".into(),
    };
    let who = from_commit_strict(&author, &msg).unwrap();
    assert_eq!(who.machine_id.as_deref(), Some("7f3c9a01"));
    assert_eq!(who.machine.as_deref(), Some("my laptop"));
    assert_eq!(who.agent.as_deref(), Some("claude/5f3a9999"));
    assert_eq!(who.display(), "alice@my laptop/claude#5f3a");
}

#[test]
fn from_request_rejects_half_filled_machine() {
    let only_name = json!({"name": "alice", "email": "a@b", "machine": "laptop"});
    assert_eq!(Who::from_request(&only_name).unwrap_err().code, "bad_name");
    let only_id = json!({"name": "alice", "email": "a@b", "machine_id": "7f3c9a01"});
    assert_eq!(Who::from_request(&only_id).unwrap_err().code, "bad_name");
    let blank_name = json!({"name": "alice", "machine": "   ", "machine_id": "7f3c9a01"});
    assert_eq!(Who::from_request(&blank_name).unwrap_err().code, "bad_name");
    let both = json!({"name": "alice", "machine": "laptop", "machine_id": "7f3c9a01"});
    let ok = Who::from_request(&both).unwrap().unwrap();
    assert_eq!(ok.machine.as_deref(), Some("laptop"));
    assert_eq!(ok.machine_id.as_deref(), Some("7f3c9a01"));
    let neither = json!({"name": "alice"});
    let ok = Who::from_request(&neither).unwrap().unwrap();
    assert_eq!(ok.machine, None);
    assert_eq!(ok.machine_id, None);
}
