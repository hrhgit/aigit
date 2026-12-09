use super::*;

fn ok_json(v: Value) -> Result<TellExec, String> {
    Ok(TellExec {
        ok: true,
        stdout: v.to_string().into_bytes(),
        stderr: String::new(),
    })
}

fn err_json(v: Value) -> Result<TellExec, String> {
    Ok(TellExec {
        ok: false,
        stdout: v.to_string().into_bytes(),
        stderr: String::new(),
    })
}

fn local_say_req<'a>(paths: &'a [String]) -> TellReq<'a> {
    TellReq {
        target: TellTarget::LocalDir("/work/a"),
        key: "demo",
        action: TellAction::Say {
            text: "please fix",
            todo: true,
            paths,
            version: Some("v1"),
            main: Some("m1"),
        },
        allow_remote: false,
    }
}

fn change_say_req<'a>(paths: &'a [String], allow_remote: bool) -> TellReq<'a> {
    TellReq {
        target: TellTarget::Change("12345678"),
        key: "k",
        action: TellAction::Say {
            text: "hi",
            todo: true,
            paths,
            version: None,
            main: Some("m0"),
        },
        allow_remote,
    }
}

#[test]
fn send_tell_local_passes_paths_via_stdin_and_records_json_command() {
    let mut seen_args: Vec<Vec<String>> = vec![];
    let mut seen_stdin: Vec<Option<String>> = vec![];
    let paths = vec!["src/a.rs".to_string(), "src/b.rs".to_string()];
    let req = local_say_req(&paths);
    let report = send_tell_with(Path::new("."), &req, |_, args, stdin| {
        seen_args.push(args.iter().map(|s| (*s).to_string()).collect());
        seen_stdin.push(stdin.map(|b| String::from_utf8_lossy(b).into_owned()));
        ok_json(json!({"ok": true, "waiting": true}))
    });
    assert_eq!(report.outcome, TellOutcome::Delivered { confirmed: false });
    assert_eq!(report.outcome.held_reason(), None);
    assert!(
        report
            .command
            .as_deref()
            .is_some_and(|c| c.ends_with(" --json")),
        "TellReport::command 应如实包含 --json：{:?}",
        report.command
    );
    assert_eq!(
        seen_args[0],
        vec![
            "-C",
            "/work/a",
            "agent",
            "tell",
            "--key",
            "demo",
            "--todo",
            "--paths-from",
            "-",
            "--text",
            "please fix",
            "--version",
            "v1",
            "--main",
            "m1",
            "--json"
        ]
    );
    assert_eq!(seen_stdin[0].as_deref(), Some("src/a.rs\nsrc/b.rs\n"));
}

#[test]
fn send_tell_local_classifies_no_paths_no_agent_and_failures() {
    let paths = vec!["src/a.rs".to_string()];
    let req = local_say_req(&paths);

    // Non-todo with empty paths rejected upfront as NoPaths without spawning aigit.
    let mut called = false;
    let no_paths = TellReq {
        target: TellTarget::LocalDir("/work/a"),
        key: "demo",
        action: TellAction::Say {
            text: "note",
            todo: false,
            paths: &[],
            version: None,
            main: None,
        },
        allow_remote: false,
    };
    let r = send_tell_with(Path::new("."), &no_paths, |_, _, _| {
        called = true;
        ok_json(json!({"ok": true}))
    });
    assert!(!called);
    assert_eq!(r.outcome, TellOutcome::NoPaths);
    assert_eq!(r.outcome.held_reason(), Some("no_paths"));

    // Structured `plugin_not_found` for `agent` -> NoAgent.
    let r = send_tell_with(Path::new("."), &req, |_, _, _| {
        err_json(json!({
            "ok": false,
            "error": "plugin_not_found",
            "message": "missing plugin",
            "data": {"name": "agent", "program": "aigit-agent"}
        }))
    });
    assert_eq!(r.outcome, TellOutcome::NoAgent);
    assert_eq!(r.outcome.held_reason(), Some("no_agent"));

    // Plain Chinese stderr without structured plugin_not_found is Failed, NOT NoAgent.
    let r = send_tell_with(Path::new("."), &req, |_, _, _| {
        Ok(TellExec {
            ok: false,
            stdout: Vec::new(),
            stderr: "没有找到程序 aigit-agent".into(),
        })
    });
    assert!(matches!(r.outcome, TellOutcome::Failed { .. }));

    // plugin_not_found for a different plugin is NOT NoAgent.
    let r = send_tell_with(Path::new("."), &req, |_, _, _| {
        err_json(json!({
            "ok": false,
            "error": "plugin_not_found",
            "message": "missing other",
            "data": {"name": "other", "program": "aigit-other"}
        }))
    });
    assert!(matches!(r.outcome, TellOutcome::Failed { .. }));

    // Other error -> Failed -> held_reason "tell_failed".
    let r = send_tell_with(Path::new("."), &req, |_, _, _| {
        err_json(json!({"ok": false, "error": "busy", "message": "locked"}))
    });
    assert_eq!(
        r.outcome,
        TellOutcome::Failed {
            code: "busy".into(),
            message: "locked".into()
        }
    );
    assert_eq!(r.outcome.held_reason(), Some("tell_failed"));
}

#[test]
fn send_tell_by_change_routes_remote_through_upstream_at() {
    let paths = vec!["a.rs".to_string()];
    let req = change_say_req(&paths, true);

    let mut calls = vec![];
    let r = send_tell_with(Path::new("."), &req, |_, args, stdin| {
        calls.push((
            args.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
            stdin.map(|b| String::from_utf8_lossy(b).into_owned()),
        ));
        if args[0] == "show" {
            ok_json(json!({
                "ok": true,
                "dir": {"machine": "m-far", "path": "/far/w", "gone": null}
            }))
        } else {
            ok_json(json!({
                "ok": true,
                "ran": false,
                "mail": 42,
                "mail_box": "box-aaa",
                "machine": "m-far",
                "dir": "/far/w"
            }))
        }
    });
    assert_eq!(
        r.outcome,
        TellOutcome::Queued {
            mail_id: 42,
            mail_box: Some("box-aaa".into()),
            machine: "m-far".into(),
            dir: "/far/w".into(),
        }
    );
    assert_eq!(r.outcome.mail_id(), Some(42));
    assert_eq!(r.outcome.mail_ref(), Some((42, Some("box-aaa"))));
    assert_eq!(calls[1].0, vec!["upstream", "at", "--input-json", "--json"]);
    let sent: Value = serde_json::from_str(calls[1].1.as_deref().unwrap()).unwrap();
    assert_eq!(sent["change"], "12345678");
    assert_eq!(
        sent["args"],
        json!([
            "agent",
            "tell",
            "--key",
            "k",
            "--todo",
            "--paths-from",
            "-",
            "--text",
            "hi",
            "--main",
            "m0",
            "--json"
        ])
    );
    assert_eq!(sent["stdin"], "a.rs\n");
    assert_eq!(sent["machine"], "m-far");
    assert_eq!(sent["dir"], "/far/w");
    assert!(sent.get("meta").is_none());

    // 放信回答仅含新字段 `id`（不含旧字段 `mail`）时同样归类为 Queued。
    let r_id_only = send_tell_with(
        Path::new("."),
        &TellReq {
            target: TellTarget::RemoteChange("12345678"),
            ..req
        },
        |_, _, _| {
            ok_json(json!({
                "ok": true,
                "ran": false,
                "id": 99,
                "mail_box": "box-bbb",
                "machine": "m-far",
                "dir": "/far/w"
            }))
        },
    );
    assert_eq!(r_id_only.outcome.mail_id(), Some(99));
}

#[test]
fn send_tell_remote_handles_disabled_missing_upstream_and_local_run() {
    let paths = vec!["a.rs".to_string()];
    let no_remote_req = change_say_req(&paths, false);
    let mut count = 0;
    let r = send_tell_with(Path::new("."), &no_remote_req, |_, _, _| {
        count += 1;
        ok_json(json!({
            "ok": true,
            "dir": {"machine": "m-far", "path": "/far/w", "gone": null}
        }))
    });
    assert_eq!(count, 1);
    assert_eq!(r.outcome, TellOutcome::DirRemote);

    // Upstream plugin missing -> DirRemote (not NoAgent).
    let req = change_say_req(&paths, true);
    let r = send_tell_with(Path::new("."), &req, |_, args, _| {
        if args[0] == "show" {
            ok_json(json!({
                "ok": true,
                "dir": {"machine": "m-far", "path": "/far/w", "gone": null}
            }))
        } else {
            err_json(json!({
                "ok": false,
                "error": "plugin_not_found",
                "message": "不认识的命令：upstream（没有找到程序 aigit-upstream）",
                "data": {"name": "upstream", "program": "aigit-upstream"}
            }))
        }
    });
    assert_eq!(r.outcome, TellOutcome::DirRemote);

    // RemoteChange ran locally via upstream at and failed with missing agent -> NoAgent
    // (reads data.ran / data.error / data.name without top-level transitional fields).
    let r = send_tell_with(
        Path::new("."),
        &TellReq {
            target: TellTarget::RemoteChange("12345678"),
            ..req
        },
        |_, _, _| {
            err_json(json!({
                "ok": false,
                "error": "plugin_not_found",
                "message": "不认识的命令：agent（没有找到程序 aigit-agent）",
                "data": {"ran": true, "error": "plugin_not_found", "name": "agent", "code": 1}
            }))
        },
    );
    assert_eq!(r.outcome, TellOutcome::NoAgent);

    // Confirm sends meta.confirm_only: true and parses `confirmed: true` when `upstream at` ran locally.
    let confirm = TellReq {
        target: TellTarget::RemoteChange("12345678"),
        key: "k",
        action: TellAction::Confirm {
            version: None,
            main: Some("m2"),
        },
        allow_remote: true,
    };
    let mut confirm_payload: Option<Value> = None;
    let r = send_tell_with(Path::new("."), &confirm, |_, _, stdin| {
        confirm_payload = stdin.and_then(|b| serde_json::from_slice(b).ok());
        ok_json(json!({
            "ok": true,
            "ran": true,
            "output": "{\"ok\":true,\"confirmed\":true}\n"
        }))
    });
    assert_eq!(
        confirm_payload.unwrap()["meta"]["confirm_only"],
        json!(true)
    );
    assert_eq!(r.outcome, TellOutcome::Delivered { confirmed: true });
    assert!(r.outcome.confirmed());
}

#[test]
fn parse_mail_state_and_confirm_only_result() {
    assert_eq!(
        parse_mail_state(&json!({"ok": true, "state": "done"})),
        Some(MailState::Done)
    );
    assert_eq!(
        parse_mail_state(&json!({"ok": true, "state": "dir_gone", "dismissed": 123})),
        Some(MailState::DirGone)
    );
    assert_eq!(
        parse_mail_state(&json!({"ok": true, "state": "failed", "dismissed": 123})),
        Some(MailState::Failed)
    );
    assert_eq!(
        parse_mail_state(&json!({"ok": true, "state": "new"})),
        Some(MailState::New)
    );
    assert_eq!(
        parse_mail_state(&json!({"ok": true, "state": "taken"})),
        Some(MailState::Taken)
    );
    assert_eq!(
        parse_mail_state(&json!({"ok": true, "state": "aborted"})),
        Some(MailState::Aborted)
    );
    assert_eq!(
        parse_mail_state(&json!({"ok": false, "error": "not_found"})),
        None
    );

    // Confirm-only mail (marked by `meta.confirm_only: true`, not CLI arg guessing) requires `confirmed: true`.
    assert_eq!(
        parse_mail_state(&json!({
            "ok": true,
            "state": "done",
            "meta": {"confirm_only": true},
            "result": "{\"ok\":true,\"confirmed\":false}\n"
        })),
        None
    );
    assert_eq!(
        parse_mail_state(&json!({
            "ok": true,
            "state": "done",
            "meta": {"confirm_only": true},
            "result": "{\"ok\":true,\"confirmed\":true}\n"
        })),
        Some(MailState::Done)
    );
    assert_eq!(
        parse_mail_state(&json!({
            "ok": true,
            "state": "done",
            "meta": null,
            "result": "{\"ok\":true,\"confirmed\":false}\n"
        })),
        Some(MailState::Done)
    );
}

#[test]
fn parse_mail_state_checks_mailbox_identity() {
    // Mismatched mail_box / change / dir rejects rebuilt-mailbox ID collision.
    let expect = MailExpect {
        mail_box: Some("box-old"),
        change: Some("chg-1"),
        dir: Some("/wt/a"),
    };
    assert_eq!(
        parse_mail_state_checked(
            &json!({
                "ok": true,
                "mail_box": "box-new",
                "change": "chg-1",
                "dir": "/wt/a",
                "state": "dir_gone"
            }),
            expect
        ),
        None
    );
    assert_eq!(
        parse_mail_state_checked(
            &json!({
                "ok": true,
                "mail_box": "box-old",
                "change": "chg-other",
                "dir": "/wt/a",
                "state": "dir_gone"
            }),
            expect
        ),
        None
    );
    assert_eq!(
        parse_mail_state_checked(
            &json!({
                "ok": true,
                "mail_box": "box-old",
                "change": "chg-1",
                "dir": "/wt/a",
                "state": "dir_gone"
            }),
            expect
        ),
        Some(MailState::DirGone)
    );
}

#[test]
fn mail_state_labels_and_active_names_cover_all_states() {
    assert_eq!(MailState::ACTIVE_NAMES, ["new", "taken"]);
    for s in MailState::ALL {
        assert!(!s.label().is_empty());
        assert_eq!(MailState::label_of(s.as_str()), s.label());
    }
    assert_eq!(MailState::label_of("mystery"), "mystery");
}
