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

#[test]
fn send_tell_local_uses_paths_from_stdin_and_classifies_errors() {
    let mut seen_args: Vec<Vec<String>> = vec![];
    let mut seen_stdin: Vec<Option<String>> = vec![];
    let paths = vec!["src/a.rs".to_string(), "src/b.rs".to_string()];
    let req = TellReq {
        target: TellTarget::LocalDir("/work/a"),
        key: "demo",
        action: TellAction::Say {
            text: "please fix",
            todo: true,
            paths: &paths,
            version: Some("v1"),
            main: Some("m1"),
        },
        allow_remote: false,
    };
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

    // plugin_not_found -> NoAgent.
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
    assert!(
        matches!(r.outcome, TellOutcome::Failed { .. }),
        "不得只凭中文报错文字判定 NoAgent：{:?}",
        r.outcome
    );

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
fn send_tell_by_change_routes_local_and_remote_and_handles_upstream_at_contract() {
    let paths = vec!["a.rs".to_string()];
    let req = TellReq {
        target: TellTarget::Change("12345678"),
        key: "k",
        action: TellAction::Say {
            text: "hi",
            todo: true,
            paths: &paths,
            version: None,
            main: Some("m0"),
        },
        allow_remote: true,
    };

    // 1. Remote change + upstream at succeeds with mail id.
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
    assert_eq!(
        calls[1].0,
        vec![
            "upstream",
            "at",
            "12345678",
            "--stdin",
            "--json",
            "--",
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
        ]
    );
    assert_eq!(calls[1].1.as_deref(), Some("a.rs\n"));

    // 2. Remote change when allow_remote == false -> DirRemote without calling upstream.
    let mut no_remote_req = req;
    no_remote_req.allow_remote = false;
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

    // 3. Remote change when upstream plugin is not installed -> DirRemote (not NoAgent).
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

    // 4. RemoteChange actually ran locally via upstream at and failed with missing agent -> NoAgent.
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
                "ran": true,
                "data": {"ran": true, "code": 1}
            }))
        },
    );
    assert_eq!(r.outcome, TellOutcome::NoAgent);

    // 5. Confirm parses `confirmed: true` both locally and when `upstream at` ran locally.
    let confirm = TellReq {
        target: TellTarget::RemoteChange("12345678"),
        key: "k",
        action: TellAction::Confirm {
            version: None,
            main: Some("m2"),
        },
        allow_remote: true,
    };
    let r = send_tell_with(Path::new("."), &confirm, |_, _, _| {
        ok_json(json!({
            "ok": true,
            "ran": true,
            "output": "{\"ok\":true,\"confirmed\":true}\n"
        }))
    });
    assert_eq!(r.outcome, TellOutcome::Delivered { confirmed: true });
    assert!(r.outcome.confirmed());

    // 6. Mail state parsing matches `aigit upstream mail show <id> --json`.
    assert_eq!(
        parse_mail_state(&json!({"ok": true, "state": "done"})),
        MailState::Done
    );
    assert_eq!(
        parse_mail_state(&json!({"ok": true, "state": "dir_gone", "dismissed": 123})),
        MailState::DirGone
    );
    assert_eq!(
        parse_mail_state(&json!({"ok": true, "state": "failed", "dismissed": 123})),
        MailState::NotDone
    );
    assert_eq!(
        parse_mail_state(&json!({"ok": false, "error": "not_found"})),
        MailState::NotDone
    );

    // 7. S18: confirm-only `agent tell --main` requires `confirmed: true` in `result` JSON.
    let confirm_args = json!(["agent", "tell", "--key", "aigit-test", "--main", "m1"]);
    assert_eq!(
        parse_mail_state(&json!({
            "ok": true,
            "state": "done",
            "args": confirm_args,
            "result": "{\"ok\":true,\"confirmed\":false}\n"
        })),
        MailState::NotDone,
        "S18: confirmed:false must be treated as NotDone so caller resends full --todo"
    );
    assert_eq!(
        parse_mail_state(&json!({
            "ok": true,
            "state": "done",
            "args": confirm_args,
            "result": "{\"ok\":true,\"confirmed\":true}\n"
        })),
        MailState::Done
    );
    // Say (`--text`) with `confirmed: false` is normal and still Done.
    assert_eq!(
        parse_mail_state(&json!({
            "ok": true,
            "state": "done",
            "args": ["agent", "tell", "--key", "aigit-test", "--todo", "--text", "fix", "--main", "m1"],
            "result": "{\"ok\":true,\"confirmed\":false}\n"
        })),
        MailState::Done
    );

    // 8. S19: mismatched mail_box / change / dir rejects rebuilt-mailbox ID collision.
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
        MailState::NotDone,
        "S19: rebuilt mail.db with new mail_box must never misclassify as DirGone"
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
        MailState::NotDone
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
        MailState::DirGone
    );
}
