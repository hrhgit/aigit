//! `remote` 层纯解析与四类错误分类函数的单元测试（覆盖审查报告 6.2 列出的全部输出）。

use aigit_multi::remote::{
    PushItemStatus, RejectKind, RemoteError, classify_remote_stderr, map_push_rejection,
    parse_ls_remote, parse_push_porcelain, parse_version_ls_remote,
};

#[test]
fn parses_ls_remote_main_machines_and_versions() {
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

    let vers = parse_version_ls_remote(raw);
    assert_eq!(vers, vec!["refs/aigit/v/ch1/abc".to_string()]);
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
    for item in &items[..5] {
        assert!(item.status.is_ok(), "{item:?}");
    }
    assert_eq!(items[0].remote_ref, "refs/heads/main");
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
fn classifies_all_report_6_2_stderr_cases_accurately() {
    // Auth：没权限、认证失败、主机密钥不对、仓库不存在、只读 key、GitLab 禁推、HTTP 401/403。
    for sample in [
        "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.",
        "Host key verification failed.\nfatal: Could not read from remote repository.",
        "ERROR: The key you are authenticating with has been marked as read only.\nfatal: Could not read from remote repository.",
        "ERROR: Repository not found.\nfatal: Could not read from remote repository.",
        "remote: Repository not found.\nfatal: repository 'https://github.com/org/priv.git/' not found",
        "remote: GitLab: You are not allowed to push code to this project.\nfatal: Could not read from remote repository.",
        "fatal: Authentication failed for 'https://github.com/org/repo.git/'",
        "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
        "fatal: unable to access 'https://github.com/org/repo.git/': The requested URL returned error: 403",
        "error: RPC failed; HTTP 401 curl 22 The requested URL returned error: 401",
        "error: RPC failed; HTTP 403 curl 22",
    ] {
        let got = classify_remote_stderr(sample, "push");
        assert!(
            matches!(got, RemoteError::Auth(_)),
            "expected Auth for {sample:?}, got {got:?}"
        );
    }

    // MissingRef（fetch 专用）。
    for sample in [
        "fatal: couldn't find remote ref refs/aigit/v/c1/abc",
        "fatal: remote ref does not exist",
    ] {
        let got = classify_remote_stderr(sample, "fetch");
        assert!(
            matches!(got, RemoteError::MissingRef(_)),
            "expected MissingRef for {sample:?}, got {got:?}"
        );
    }

    // Offline：真正的网络不可达或连接中断。
    for sample in [
        "fatal: unable to access 'https://github.com/org/repo.git/': Could not resolve host: github.com",
        "ssh: connect to host example.com port 22: Connection refused",
        "fatal: unable to access 'https://example.com/r.git/': Failed to connect to example.com port 443: Connection timed out",
        "fatal: early EOF",
        "fatal: the remote end hung up unexpectedly",
        "fatal: '/no/such/path': No such file or directory",
    ] {
        let got = classify_remote_stderr(sample, "ls-remote");
        assert!(
            matches!(got, RemoteError::Offline(_)),
            "expected Offline for {sample:?}, got {got:?}"
        );
    }

    // 认不出来的归 RemoteError 并原样带上 git 的话，绝不归到 Offline。
    for sample in [
        "fatal: Could not read from remote repository.",
        "fatal: unexpected protocol error 999 from server",
    ] {
        let got = classify_remote_stderr(sample, "ls-remote");
        assert!(
            matches!(got, RemoteError::RemoteError(ref m) if m.contains(sample)),
            "expected RemoteError preserving message for {sample:?}, got {got:?}"
        );
    }
}

#[test]
fn maps_push_rejections_distinguishing_readonly_auth_refs_refused_and_main_hook() {
    // 裸仓 objects 只读（unpacker error + unable to create temporary object directory）-> Auth。
    let ro_obj = map_push_rejection(
        "refs/aigit/v/c1/abc",
        RejectKind::RemoteRejected,
        "[remote rejected] (unpacker error)",
        "error: unable to create temporary object directory\nerror: remote unpack failed: unable to start object transaction",
    );
    assert!(matches!(ro_obj, RemoteError::Auth(_)), "{ro_obj:?}");

    // 裸仓 refs 只读（failed to update refs + Permission denied）-> Auth。
    let ro_refs = map_push_rejection(
        "refs/aigit/machines/m1",
        RejectKind::RemoteRejected,
        "[remote rejected] (failed to update refs)",
        "remote: error: cannot lock ref 'refs/aigit/machines/m1': Unable to create '...lock': Permission denied",
    );
    assert!(matches!(ro_refs, RemoteError::Auth(_)), "{ro_refs:?}");

    // 远端钩子拒收 refs/aigit/* -> RefsRefused。
    let hook_aigit = map_push_rejection(
        "refs/aigit/v/c1/abc",
        RejectKind::RemoteRejected,
        "[remote rejected] (pre-receive hook declined)",
        "remote: custom refs refused",
    );
    assert!(
        matches!(hook_aigit, RemoteError::RefsRefused(_)),
        "{hook_aigit:?}"
    );

    // 远端分支保护钩子拒收 refs/heads/main -> RemoteError（不是 RefsRefused）。
    let hook_main = map_push_rejection(
        "refs/heads/main",
        RejectKind::RemoteRejected,
        "[remote rejected] (pre-receive hook declined)",
        "remote: protected branch",
    );
    assert!(
        matches!(hook_main, RemoteError::RemoteError(_)),
        "{hook_main:?}"
    );

    // 未知 unpacker error（非权限）-> RemoteError（不是 RefsRefused）。
    let unpack = map_push_rejection(
        "refs/aigit/v/c1/abc",
        RejectKind::RemoteRejected,
        "[remote rejected] (unpacker error)",
        "error: remote unpack failed: missing object",
    );
    assert!(matches!(unpack, RemoteError::RemoteError(_)), "{unpack:?}");
}
