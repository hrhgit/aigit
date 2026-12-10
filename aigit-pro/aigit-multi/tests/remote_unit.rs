//! `remote` 层纯解析函数的单元测试（保持 `remote.rs` 精炼）。

use aigit_multi::remote::{
    PushItemStatus, RejectKind, RemoteError, classify_remote_stderr, parse_ls_remote,
    parse_push_porcelain,
};

#[test]
fn parses_ls_remote_main_and_machines_only() {
    let raw = "\
1111111111111111111111111111111111111111\trefs/heads/main
2222222222222222222222222222222222222222\trefs/aigit/machines/m1
3333333333333333333333333333333333333333\trefs/aigit/machines/m2
4444444444444444444444444444444444444444\trefs/aigit/v/ch1/abc
";
    let got = parse_ls_remote(raw, "refs/heads/main");
    assert_eq!(
        got.main.as_deref(),
        Some("1111111111111111111111111111111111111111")
    );
    assert_eq!(got.machines.len(), 2);
    assert_eq!(
        got.machines.get("m1").map(String::as_str),
        Some("2222222222222222222222222222222222222222")
    );
    assert_eq!(
        got.machines.get("m2").map(String::as_str),
        Some("3333333333333333333333333333333333333333")
    );
}

#[test]
fn parses_push_porcelain_including_leading_space_and_mixed_results() {
    let raw = "\
To /tmp/remote.git
 \t1111:refs/heads/main\t0000..1111
+\t2222:refs/aigit/machines/m1\t1111...2222 (forced update)
*\t3333:refs/aigit/v/c1/3333\t[new reference]
-\t:refs/aigit/v/c1/old\t[deleted]
=\t4444:refs/aigit/v/c2/4444\t[up to date]
!\t5555:refs/heads/other\t[rejected] (non-fast-forward)
!\t6666:refs/aigit/machines/m2\t[rejected] (stale info)
!\t7777:refs/aigit/machines/m3\t[remote rejected] (pre-receive hook declined)
Done
";
    let items = parse_push_porcelain(raw);
    assert_eq!(items.len(), 8);
    assert!(items[0].status.is_ok());
    assert_eq!(items[0].remote_ref, "refs/heads/main");
    assert!(items[1].status.is_ok());
    assert!(items[2].status.is_ok());
    assert!(items[3].status.is_ok());
    assert!(items[4].status.is_ok());
    assert_eq!(
        items[5].status,
        PushItemStatus::Rejected {
            kind: RejectKind::NonFastForward,
            summary: "[rejected] (non-fast-forward)".into(),
        }
    );
    assert_eq!(
        items[6].status,
        PushItemStatus::Rejected {
            kind: RejectKind::StaleLease,
            summary: "[rejected] (stale info)".into(),
        }
    );
    assert_eq!(
        items[7].status,
        PushItemStatus::Rejected {
            kind: RejectKind::RemoteRejected,
            summary: "[remote rejected] (pre-receive hook declined)".into(),
        }
    );
}

#[test]
fn classifies_auth_vs_offline() {
    assert!(matches!(
        classify_remote_stderr(
            "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
            "ls-remote"
        ),
        RemoteError::Auth(_)
    ));
    assert!(matches!(
        classify_remote_stderr(
            "fatal: '/no/such/repo' does not appear to be a git repository\nfatal: Could not read from remote repository.",
            "ls-remote"
        ),
        RemoteError::Offline(_)
    ));
    assert!(matches!(
        classify_remote_stderr(
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
            "push"
        ),
        RemoteError::Auth(_)
    ));
}
