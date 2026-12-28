use super::*;
use aigit_plugin_kit::diagnostics::{
    build::System,
    review::{Origin, Retry},
};

fn sample_request() -> Request {
    let system: System = serde_json::from_value(json!({
        "os": "linux",
        "arch": "x86_64",
        "target_source": "unknown",
    }))
    .unwrap();
    Request {
        base: "1111111111111111".into(),
        version: "2222222222222222".into(),
        definition: "def".into(),
        block: None,
        command_hash: "hash".into(),
        system,
        diagnostics: Vec::new(),
        tests: Vec::new(),
    }
}

fn decide(
    reply: &Reply,
    dir: &Path,
    current_change: Option<&str>,
    origin_change: Option<&str>,
) -> Decision {
    super::decide(&sample_request(), reply, dir, current_change, |_| {
        Ok(origin_change.map(str::to_owned))
    })
    .unwrap()
}

fn sample_origin(dir: Option<&str>, all_errors: bool) -> Origin {
    Origin {
        commit: "3333333333333333".into(),
        dir: dir.map(str::to_owned),
        source: "local".into(),
        all_errors,
    }
}

fn sample_retry(state: &str) -> Retry {
    Retry {
        version: "2222222222222222".into(),
        main: "4444444444444444".into(),
        state: state.into(),
        exit_code: Some(if state == "pass" { 0 } else { 101 }),
        log: None,
    }
}

#[test]
fn decide_covers_all_release_and_block_rules() {
    let self_dir = Path::new("/tmp/wt-self");
    // Empty origin -> keep blocked.
    assert_eq!(
        decide(&Reply::default(), self_dir, Some("c1"), None),
        Decision::KeepBlocked
    );
    // Partial match (`all_errors == false`) -> keep blocked even with passing retry.
    assert_eq!(
        decide(
            &Reply {
                origin: Some(sample_origin(Some("/tmp/wt-other"), false)),
                retry: Some(sample_retry("pass")),
                ..Reply::default()
            },
            self_dir,
            Some("c1"),
            Some("c2"),
        ),
        Decision::KeepBlocked
    );
    // Self origin by change id (even with empty origin.dir) -> keep blocked.
    assert_eq!(
        decide(
            &Reply {
                origin: Some(sample_origin(None, true)),
                retry: None,
                ..Reply::default()
            },
            self_dir,
            Some("c1"),
            Some("c1"),
        ),
        Decision::KeepBlocked
    );
    // Self origin by dir (even with different change id) -> keep blocked.
    assert_eq!(
        decide(
            &Reply {
                origin: Some(sample_origin(Some("/tmp/wt-self"), true)),
                retry: Some(sample_retry("pass")),
                ..Reply::default()
            },
            self_dir,
            Some("c1"),
            Some("c2"),
        ),
        Decision::KeepBlocked
    );
    // Empty origin.dir + different/unknown change counts as someone else's -> release.
    assert_eq!(
        decide(
            &Reply {
                origin: Some(sample_origin(None, true)),
                retry: None,
                ..Reply::default()
            },
            self_dir,
            Some("c1"),
            Some("c2"),
        ),
        Decision::ReleaseUnverified
    );
    assert_eq!(
        decide(
            &Reply {
                origin: Some(sample_origin(None, true)),
                retry: None,
                ..Reply::default()
            },
            self_dir,
            Some("c1"),
            None,
        ),
        Decision::ReleaseUnverified
    );
    // Retry passed -> release verified.
    assert_eq!(
        decide(
            &Reply {
                origin: Some(sample_origin(Some("/tmp/wt-other"), true)),
                retry: Some(sample_retry("pass")),
                ..Reply::default()
            },
            self_dir,
            Some("c1"),
            Some("c2"),
        ),
        Decision::ReleaseVerified
    );
    // Any non-pass retry -> keep blocked.
    for state in [
        "fail",
        "timeout",
        "conflict",
        "different_environment",
        "aborted",
    ] {
        assert_eq!(
            decide(
                &Reply {
                    origin: Some(sample_origin(Some("/tmp/wt-other"), true)),
                    retry: Some(sample_retry(state)),
                    ..Reply::default()
                },
                self_dir,
                Some("c1"),
                Some("c2"),
            ),
            Decision::KeepBlocked,
            "state={state}"
        );
    }
}

#[test]
fn render_gives_single_statement_per_decision() {
    let req = sample_request();
    let unverified = render(
        "cargo check #1",
        &req,
        &Reply {
            origin: Some(sample_origin(Some("/tmp/wt-other"), true)),
            retry: None,
            ..Reply::default()
        },
        Decision::ReleaseUnverified,
    );
    assert!(unverified.ends_with("这个错不是你的，不用处理。改动照常落地，主干修好后会补测。"));
    assert!(!unverified.contains("主动检查仍待确认"));
    assert!(!unverified.contains("等待主干修复后补测"));

    let verified = render(
        "cargo check #1",
        &req,
        &Reply {
            origin: Some(sample_origin(Some("/tmp/wt-other"), true)),
            retry: Some(sample_retry("pass")),
            ..Reply::default()
        },
        Decision::ReleaseVerified,
    );
    assert!(verified.ends_with("已在主干 44444444 上补测通过，改动照常落地。"));
    assert!(!verified.contains("主动检查仍待确认"));

    let blocked = render(
        "cargo check #1",
        &req,
        &Reply {
            origin: Some(sample_origin(Some("/tmp/wt-other"), true)),
            retry: Some(sample_retry("fail")),
            ..Reply::default()
        },
        Decision::KeepBlocked,
    );
    assert!(blocked.contains("在主干 44444444 上隔离补测失败。"));
    assert!(blocked.ends_with("主动检查仍待确认。"));
}
