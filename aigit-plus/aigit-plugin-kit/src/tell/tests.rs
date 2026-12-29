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
            to: TellRecipient::Responsible,
            text: "please fix",
            todo: true,
            paths,
            version: Some("v1"),
            main: Some("m1"),
        },
    }
}

fn change_say_req<'a>(paths: &'a [String]) -> TellReq<'a> {
    TellReq {
        target: TellTarget::Change("12345678"),
        key: "k",
        action: TellAction::Say {
            to: TellRecipient::Responsible,
            text: "hi",
            todo: true,
            paths,
            version: None,
            main: Some("m0"),
        },
    }
}

#[test]
fn batch_maps_receipts_and_rejects_missing_or_mismatched_keys() {
    let paths = ["src/a.rs".into()];
    let items = [
        ("demo", local_say_req(&paths).action),
        ("old", TellAction::Clear),
    ];
    let mut calls = 0;
    let results = send_batch_with(Path::new("."), "/work/a", &items, |_, args, input| {
        calls += 1;
        assert_eq!(
            args,
            &["-C", "/work/a", "agent", "tell", "--batch", "--json"]
        );
        let body: Value = serde_json::from_slice(input.unwrap()).unwrap();
        assert_eq!(body["protocol"], 1);
        assert_eq!(
            body["items"][0],
            json!([
                "--key",
                "demo",
                "--to-responsible",
                "--todo",
                "--path",
                "src/a.rs",
                "--text",
                "please fix",
                "--version",
                "v1",
                "--main",
                "m1"
            ])
        );
        assert_eq!(body["items"][1], json!(["--key", "old", "--clear"]));
        ok_json(
            json!({"ok":true,"protocol":1,"results":[{"ok":true,"key":"demo"},{"ok":false,"error":"state"}]}),
        )
    });
    assert_eq!(calls, 1);
    assert!(results[0].is_ok());
    assert_eq!(results[1].held_reason(), Some("tell_failed"));
    for reply in [
        json!({"ok":true}),
        json!({"ok":true,"protocol":1,"results":[{"ok":true,"key":"old"},{"ok":true,"key":"demo"}]}),
    ] {
        let results = send_batch_with(Path::new("."), "/work/a", &items, |_, _, _| {
            ok_json(reply.clone())
        });
        assert!(results.iter().all(|item| !item.is_ok()));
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
            "--to-responsible",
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
            to: TellRecipient::Responsible,
            text: "note",
            todo: false,
            paths: &[],
            version: None,
            main: None,
        },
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
fn send_tell_by_change_resolves_local_and_classifies_remote_gone_unknown() {
    let paths = vec!["a.rs".to_string()];
    let req = change_say_req(&paths);

    // Local dir resolves via `aigit show` and invokes `agent tell`.
    let mut calls = vec![];
    let r = send_tell_with(Path::new("."), &req, |_, args, _| {
        calls.push(args.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());
        if args[0] == "show" {
            ok_json(json!({
                "ok": true,
                "dir": {"machine": "m1", "path": "/work/here", "gone": false}
            }))
        } else {
            ok_json(json!({"ok": true, "confirmed": true}))
        }
    });
    assert_eq!(r.outcome, TellOutcome::Delivered { confirmed: true });
    assert!(r.outcome.confirmed());
    assert_eq!(calls[0], vec!["show", "12345678", "--json"]);
    assert_eq!(calls[1][..4], ["-C", "/work/here", "agent", "tell"]);

    // Remote dir -> DirRemote without a second call.
    let mut count = 0;
    let r = send_tell_with(Path::new("."), &req, |_, _, _| {
        count += 1;
        ok_json(json!({
            "ok": true,
            "dir": {"machine": "m-far", "path": "/far/w", "gone": null}
        }))
    });
    assert_eq!(count, 1);
    assert_eq!(r.outcome, TellOutcome::DirRemote);
    assert_eq!(r.outcome.held_reason(), Some("dir_remote"));

    // Gone dir -> DirGone.
    let r = send_tell_with(Path::new("."), &req, |_, _, _| {
        ok_json(json!({
            "ok": true,
            "dir": {"machine": "m1", "path": "/work/old", "gone": true}
        }))
    });
    assert_eq!(r.outcome, TellOutcome::DirGone);
    assert_eq!(r.outcome.held_reason(), Some("dir_gone"));

    // Failed show -> DirUnknown.
    let r = send_tell_with(Path::new("."), &req, |_, _, _| {
        err_json(json!({"ok": false, "error": "not_found"}))
    });
    assert_eq!(r.outcome, TellOutcome::DirUnknown);
    assert_eq!(r.outcome.held_reason(), Some("dir_unknown"));
}
