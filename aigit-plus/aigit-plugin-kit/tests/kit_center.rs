#[cfg(unix)]
use aigit_plugin_kit::center::{Client, LATEST_BATCH_SIZE};
use aigit_plugin_kit::center::{Stream, StreamBreak, checked, is_ok_response, latest};
use aigit_plugin_kit::git::{
    cat_file_batch_at, command, config_list_with_origin_at, diff_names, diff_names_at,
    diff_raw_hunks_at, discover_dirs, is_reftable, lookup_packed_ref, output, resolve_ref_fast,
};
use aigit_plugin_kit::platform;
use serde_json::json;
#[cfg(unix)]
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn temp_root(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aigit-kit-center-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_repo(dir: &Path, extra_init: &[&str]) {
    fs::create_dir_all(dir).unwrap();
    let mut cmd = command(dir);
    cmd.arg("init").arg("-q").args(extra_init);
    assert_eq!(output(&mut cmd, None).unwrap().code, 0);
    for args in [
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
    ] {
        assert_eq!(output(command(dir).args(args), None).unwrap().code, 0);
    }
}

#[test]
fn is_ok_response_and_checked_follow_single_rule() {
    assert!(is_ok_response(&json!({"ok": true, "main": "m"})));
    assert!(!is_ok_response(&json!({"ok": false, "error": "usage"})));
    assert!(!is_ok_response(&json!({"ok": "true"})));
    assert!(!is_ok_response(
        &json!({"error": "usage", "message": "bad"})
    ));
    assert!(!is_ok_response(&serde_json::Value::Null));
    // Missing `ok: true` is no longer accepted (all `--version --json` now emit `ok: true`).
    assert!(!is_ok_response(
        &json!({"name": "aigit", "version": "0.1.0"})
    ));

    let ok = checked(json!({"ok": true, "main": "m"}), "x", b"").unwrap();
    assert_eq!(ok["main"], "m");
    assert!(checked(json!({"events": []}), "x", b"").is_err());

    let e = checked(
        json!({"ok": false, "error": "not_found", "message": "没有排队记录 9"}),
        "x",
        b"",
    )
    .unwrap_err();
    assert_eq!(
        (e.code.as_ref(), e.message.as_str()),
        ("not_found", "没有排队记录 9")
    );
    assert!(e.is_code("not_found"));

    for known in [
        "stale",
        "closed",
        "conflict",
        "landing_outside",
        "rewound",
        "main_moved",
        "replaced",
        "no_main",
        "not_aigit",
        "no_paths",
        "held",
        "db",
    ] {
        let e = checked(
            json!({"ok": false, "error": known, "message": "why"}),
            "x",
            b"",
        )
        .unwrap_err();
        assert_eq!(e.code, known);
    }
    // 未知错误码原样透传，不再折成 "aigit"。
    let e = checked(json!({"ok": false, "error": "new_kind"}), "x", b"").unwrap_err();
    assert_eq!(e.code, "new_kind");
    // 缺错误码或空串时兜底为 "aigit"。
    let e = checked(json!({"ok": false, "error": ""}), "x", b"").unwrap_err();
    assert_eq!(e.code, "aigit");
    let e = checked(json!({"ok": false}), "x", b"").unwrap_err();
    assert_eq!(e.code, "aigit");

    let e = checked(serde_json::Value::Null, "aigit x", b"boom\n").unwrap_err();
    assert_eq!(e.message, "boom");
    let e = checked(serde_json::Value::Null, "aigit x", b"").unwrap_err();
    assert_eq!(e.message, "aigit x 没有给出回答");
}

#[test]
fn latest_empty_ids_returns_without_spawning() {
    let dir = temp_root("latest-empty");
    let val = latest(&dir, &[], false).unwrap();
    assert_eq!(val["ok"], true);
    assert_eq!(val["changes"].as_array().unwrap().len(), 0);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn latest_batches_by_200_falls_back_to_show_on_usage_and_propagates_errors() {
    const CHILD: &str = "AIGIT_KIT_LATEST_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        let dir = PathBuf::from(std::env::var_os("AIGIT_KIT_LATEST_DIR").unwrap());
        let ids_owned: Vec<String> = (0..450).map(|i| format!("c-{i:04}")).collect();
        let ids: Vec<&str> = ids_owned.iter().map(String::as_str).collect();
        match mode.as_str() {
            "batch" => {
                let got = latest(&dir, &ids, false).unwrap();
                assert_eq!(got["ok"], true);
                assert_eq!(got["main"], "m-head");
                let changes = got["changes"].as_array().unwrap();
                assert_eq!(changes.len(), 450);
                assert_eq!(changes[0]["id"], "c-0000");
                assert_eq!(changes[449]["id"], "c-0449");
            }
            "compat-show" => {
                let got = latest(&dir, &["c1", "missing-id", "c2"], true).unwrap();
                assert_eq!(got["ok"], true);
                assert_eq!(got["main"], "m-from-show");
                let arr = got["changes"].as_array().unwrap();
                assert_eq!(arr.len(), 3);
                assert_eq!(arr[0]["ok"], true);
                assert_eq!(arr[0]["id"], "c1");
                assert_eq!(arr[0]["dir"]["path"], "/wt/c1");
                assert_eq!(arr[1]["ok"], false);
                assert_eq!(arr[1]["error"], "not_found");
                assert_eq!(arr[2]["ok"], true);
                assert_eq!(arr[2]["id"], "c2");
            }
            "propagate-err" => {
                let err = latest(&dir, &["c1", "c2"], false).unwrap_err();
                assert_eq!(err.code, "db");
                assert!(err.message.contains("corrupt"));
            }
            "client-agent" => {
                let mut client = Client::new(&dir);
                client.set_agent(Some("claude/sess-1".into()));
                let st = client.status().unwrap();
                assert_eq!(st["agent"], "claude/sess-1");
            }
            other => panic!("unknown mode {other}"),
        }
        return;
    }

    let root = temp_root("latest-modes");
    let log = root.join("calls.log");

    // 1. Batching by 200 -> 3 invocations for 450 ids (200 + 200 + 50).
    let fake_batch = root.join("fake-batch");
    fs::write(
        &fake_batch,
        format!(
            r#"#!/usr/bin/env python3
import json, sys, os
data = json.loads(sys.stdin.read())
assert data["op"] == "latest"
ids = data["ids"]
assert len(ids) <= {LATEST_BATCH_SIZE}
with open({log:?}, "a") as f:
    f.write(f"{{len(ids)}}\n")
items = [{{"id": i, "ok": True, "change": {{"id": i}}, "version": None, "dir": None}} for i in ids]
print(json.dumps({{"ok": True, "main": "m-head", "changes": items}}))
"#,
            log = log.to_str().unwrap()
        ),
    )
    .unwrap();
    platform::set_executable(&fake_batch).unwrap();

    let run = |mode: &str, exe: &Path| {
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "latest_batches_by_200_falls_back_to_show_on_usage_and_propagates_errors",
                "--exact",
                "--nocapture",
            ])
            .env(CHILD, mode)
            .env("AIGIT_KIT_LATEST_DIR", &root)
            .env("AIGIT_EXE", exe)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "mode {mode} failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run("batch", &fake_batch);
    assert_eq!(fs::read_to_string(&log).unwrap(), "200\n200\n50\n");

    // 2. Compat fallback to `aigit show <id> --json` ONLY on `usage`.
    let fake_old = root.join("fake-old");
    fs::write(
        &fake_old,
        r#"#!/usr/bin/env python3
import json, sys
if sys.argv[1] == "request":
    print(json.dumps({"ok": False, "error": "usage", "message": "不认识的请求：latest"}))
    sys.exit(1)
if sys.argv[1] == "show":
    cid = sys.argv[2]
    if cid == "missing-id":
        print(json.dumps({"ok": False, "error": "not_found", "message": "not found"}))
        sys.exit(1)
    print(json.dumps({
        "ok": True,
        "main": "m-from-show",
        "change": {"id": cid, "opened_seq": 5},
        "version": {"base": "b1", "commit": "v1"},
        "dir": {"machine": "m1", "path": f"/wt/{cid}", "gone": False},
        "conflicts": []
    }))
    sys.exit(0)
sys.exit(2)
"#,
    )
    .unwrap();
    platform::set_executable(&fake_old).unwrap();
    run("compat-show", &fake_old);

    // 3. Non-usage errors (e.g. `db`) propagate instead of falling back to `show`.
    let fake_err = root.join("fake-err");
    fs::write(
        &fake_err,
        r#"#!/usr/bin/env python3
import json, sys
if sys.argv[1] == "request":
    print(json.dumps({"ok": False, "error": "db", "message": "corrupt sqlite"}))
    sys.exit(1)
sys.exit(99)
"#,
    )
    .unwrap();
    platform::set_executable(&fake_err).unwrap();
    run("propagate-err", &fake_err);

    // 4. Client forwards AIGIT_AGENT env var.
    let fake_client = root.join("fake-client");
    fs::write(
        &fake_client,
        r#"#!/usr/bin/env python3
import json, os, sys
print(json.dumps({"ok": True, "agent": os.environ.get("AIGIT_AGENT", "")}))
"#,
    )
    .unwrap();
    platform::set_executable(&fake_client).unwrap();
    run("client-agent", &fake_client);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stream_raw_ask_and_drop_flood_and_stderr_capture() {
    let script = r#"
while IFS= read -r line; do
  case "$line" in
    *'"stale"'*) printf '{"ok":false,"error":"stale","message":"stale","data":{"latest":"v2"}}\n' ;;
    *'"custom_err"'*) printf '{"ok":false,"error":"custom_code","message":"custom","data":{"k":1}}\n' ;;
    *'"echo_env"'*) printf '{"ok":true,"custom":"%s","hook":"%s"}\n' "$AIGIT_KIT_CUSTOM_ENV" "$AIGIT_HOOK" ;;
    *'"die_silent"'*) exit 0 ;;
    *) printf '{"ok":true,"got":"ping"}\n' ;;
  esac
done
"#;
    let mut cmd = Command::new(platform::shell_program());
    cmd.args(["-c", script])
        .env("AIGIT_KIT_CUSTOM_ENV", "hello");
    let mut stream = Stream::open_command(cmd).unwrap();
    assert!(stream.pid() > 0);

    let stale = stream.raw_ask(&json!({"op": "stale"})).unwrap();
    assert_eq!(stale["ok"], false);
    assert_eq!(stale["error"], "stale");
    assert_eq!(stale["data"]["latest"], "v2");

    let refused = stream
        .answer(&json!({"op": "custom_err"}))
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.code, "custom_code");
    assert_eq!(refused.data["k"], 1);

    let err = stream.ask(&json!({"op": "stale"})).unwrap_err();
    assert_eq!(err.code, "stale");

    let ok = stream.ask(&json!({"op": "ping"})).unwrap();
    assert_eq!(ok["got"], "ping");

    let after = stream.raw_ask(&json!({"op": "die_silent"})).unwrap_err();
    assert!(matches!(after, StreamBreak::AfterSend(_)), "{after:?}");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if matches!(
            stream.raw_ask(&json!({"op": "ping"})),
            Err(StreamBreak::BeforeSend(_))
        ) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(matches!(
        stream.raw_ask(&json!({"op": "ping"})),
        Err(StreamBreak::BeforeSend(_))
    ));

    #[cfg(unix)]
    {
        let dir = temp_root("stream-open-with");
        let fake = dir.join("fake-aigit");
        fs::write(&fake, format!("#!/bin/sh\n{script}")).unwrap();
        platform::set_executable(&fake).unwrap();
        let mut s = loop {
            match Stream::open_with(
                &dir,
                Some(fake.as_os_str()),
                &[("AIGIT_KIT_CUSTOM_ENV", OsStr::new("from-open-with"))],
            ) {
                Ok(s) => break s,
                Err(e) if e.message.contains("Text file busy") => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => panic!("open_with failed: {e:?}"),
            }
        };
        let got = s.raw_ask(&json!({"op": "echo_env"})).unwrap();
        assert_eq!(got["custom"], "from-open-with");
        assert_eq!(got["hook"], "");
        drop(s);
        let _ = fs::remove_dir_all(&dir);
    }

    let flood = r#"
IFS= read -r _line
printf 'NOT_JSON\n'
dd if=/dev/zero bs=4096 count=64 2>/dev/null | tr '\0' 'A'
sleep 30
"#;
    let mut cmd_flood = Command::new(platform::shell_program());
    cmd_flood.args(["-c", flood]);
    let mut sf = Stream::open_command(cmd_flood).unwrap();
    let err_f = sf.raw_ask(&json!({"op": "main"})).unwrap_err();
    assert!(matches!(err_f, StreamBreak::AfterSend(_)));
    let t0 = std::time::Instant::now();
    drop(sf);
    assert!(t0.elapsed() < std::time::Duration::from_secs(3));

    let crash = r#"
IFS= read -r _line
echo 'FATAL: simulated sqlite io error' >&2
exit 1
"#;
    let mut cmd_crash = Command::new(platform::shell_program());
    cmd_crash.args(["-c", crash]);
    let mut sc = Stream::open_command(cmd_crash).unwrap();
    let msg = sc
        .raw_ask(&json!({"op": "main"}))
        .unwrap_err()
        .into_message();
    assert!(msg.contains("FATAL: simulated sqlite io error"), "{msg}");
}

#[test]
fn discover_and_diff_and_reftable_and_batch_cat_file() {
    let root = temp_root("git-all");
    let repo = root.join("repo");
    init_repo(&repo, &[]);
    fs::create_dir_all(repo.join("sub")).unwrap();
    fs::write(repo.join("sub/a.md"), "# Title\nline2\n").unwrap();
    fs::write(repo.join("sub/b.txt"), "old\n").unwrap();
    #[cfg(unix)]
    fs::write(repo.join("tab\t\"q\".txt"), "first\n").unwrap();
    assert_eq!(
        output(command(&repo).args(["add", "."]), None)
            .unwrap()
            .code,
        0
    );
    assert_eq!(
        output(command(&repo).args(["commit", "-qm", "c1"]), None)
            .unwrap()
            .code,
        0
    );
    let c1 = output(command(&repo).args(["rev-parse", "HEAD"]), None)
        .unwrap()
        .text();

    // 启用 diff.relative = true 和外部 diff 程序，验证 kit 的 diff 免疫它们。
    assert_eq!(
        output(
            command(&repo).args(["config", "diff.relative", "true"]),
            None
        )
        .unwrap()
        .code,
        0
    );
    assert_eq!(
        output(
            command(&repo).args(["config", "diff.external", "false"]),
            None
        )
        .unwrap()
        .code,
        0
    );

    fs::write(repo.join("sub/a.md"), "# Title\nline2\nline3\n").unwrap();
    #[cfg(unix)]
    {
        fs::remove_file(repo.join("sub/b.txt")).unwrap();
        std::os::unix::fs::symlink("a.md", repo.join("sub/b.txt")).unwrap();
        fs::write(repo.join("tab\t\"q\".txt"), "first\nsecond\n").unwrap();
    }
    #[cfg(not(unix))]
    fs::write(repo.join("sub/b.txt"), "new\n").unwrap();

    assert_eq!(
        output(command(&repo).args(["add", "-A"]), None)
            .unwrap()
            .code,
        0
    );
    assert_eq!(
        output(command(&repo).args(["commit", "-qm", "c2"]), None)
            .unwrap()
            .code,
        0
    );
    let c2 = output(command(&repo).args(["rev-parse", "HEAD"]), None)
        .unwrap()
        .text();

    // 从子目录 `sub/` 调 diff_names：不得受 `diff.relative=true` / `diff.external=false` 影响。
    let names = diff_names(&repo.join("sub"), &c1, &c2).unwrap();
    assert!(names.contains(&"sub/a.md".to_string()), "{names:?}");
    assert!(names.contains(&"sub/b.txt".to_string()), "{names:?}");

    // discover_dirs：工作目录内、`.git` 公共目录内都能识别。
    let d_wt = discover_dirs(&repo.join("sub"), false).unwrap();
    assert!(d_wt.worktree.is_some());
    assert_eq!(d_wt.git_dir, d_wt.common_dir);

    let d_git = discover_dirs(&repo.join(".git"), false).unwrap();
    assert_eq!(d_git.worktree, None);
    assert_eq!(d_git.common_dir, d_wt.common_dir);

    // diff_names_at + diff_raw_hunks_at（含 typechange `T` 和含 tab/引号路径）。
    let names_at = diff_names_at(&d_wt, &c1, &c2).unwrap();
    assert_eq!(names_at, names);

    let entries = diff_raw_hunks_at(&d_wt, &c1, &c2, &[]).unwrap();
    let md_entry = entries.iter().find(|e| e.path == "sub/a.md").unwrap();
    assert_eq!(md_entry.status, 'M');
    assert_eq!(md_entry.hunks.len(), 1);
    assert_eq!(md_entry.hunks[0].new_start, 3);
    #[cfg(unix)]
    {
        let tc = entries.iter().find(|e| e.path == "sub/b.txt").unwrap();
        assert_eq!(tc.status, 'T');
        let special = entries.iter().find(|e| e.path == "tab\t\"q\".txt").unwrap();
        assert_eq!(special.hunks.len(), 1);
        assert_eq!(special.hunks[0].new_start, 2);
    }

    // diff_names / diff_names_at / diff_raw_hunks_at 在 from == to 时直接返回空，不起 git 进程。
    assert_eq!(
        diff_names(&repo, "not-a-real-commit", "not-a-real-commit").unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        diff_names_at(&d_wt, "not-a-real-commit", "not-a-real-commit").unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        diff_raw_hunks_at(&d_wt, "not-a-real-commit", "not-a-real-commit", &[]).unwrap(),
        Vec::new()
    );

    // cat_file_batch_at 批量读对象并保留 missing 对应位。
    let blobs = cat_file_batch_at(&d_wt, &[&md_entry.new_oid, "deadbeefdeadbeef"]).unwrap();
    assert_eq!(blobs.len(), 2);
    assert_eq!(
        blobs[0].as_deref(),
        Some(b"# Title\nline2\nline3\n".as_slice())
    );
    assert_eq!(blobs[1], None);

    // config_list_with_origin_at 返回来源文件与键值对。
    let cfg = config_list_with_origin_at(&d_wt).unwrap();
    assert!(
        cfg.iter()
            .any(|e| { e.key == "diff.relative" && e.value == "true" && e.file_path().is_some() })
    );

    // resolve_ref_fast + packed-refs。
    assert_eq!(
        resolve_ref_fast(&d_wt.git_dir, &d_wt.common_dir, "HEAD").as_deref(),
        Some(c2.as_str())
    );
    assert_eq!(
        output(command(&repo).args(["pack-refs", "--all"]), None)
            .unwrap()
            .code,
        0
    );
    let head_ref = fs::read_to_string(d_wt.git_dir.join("HEAD")).unwrap();
    let branch_ref = head_ref.trim().strip_prefix("ref: ").unwrap();
    assert_eq!(
        lookup_packed_ref(&d_wt.common_dir, branch_ref).as_deref(),
        Some(c2.as_str())
    );
    assert_eq!(
        resolve_ref_fast(&d_wt.git_dir, &d_wt.common_dir, "HEAD").as_deref(),
        Some(c2.as_str())
    );

    // reftable 仓库：resolve_ref_fast 退回问 git，拿到真实 HEAD。
    let rt_repo = root.join("rt-repo");
    fs::create_dir_all(&rt_repo).unwrap();
    let rt_init = output(
        command(&rt_repo).args(["init", "-q", "--ref-format=reftable"]),
        None,
    )
    .unwrap();
    if rt_init.code == 0 {
        for args in [
            &["config", "user.email", "test@example.com"][..],
            &["config", "user.name", "Test"][..],
        ] {
            assert_eq!(output(command(&rt_repo).args(args), None).unwrap().code, 0);
        }
        fs::write(rt_repo.join("f.txt"), "hi\n").unwrap();
        assert_eq!(
            output(command(&rt_repo).args(["add", "."]), None)
                .unwrap()
                .code,
            0
        );
        assert_eq!(
            output(command(&rt_repo).args(["commit", "-qm", "init"]), None)
                .unwrap()
                .code,
            0
        );
        let rt_head = output(command(&rt_repo).args(["rev-parse", "HEAD"]), None)
            .unwrap()
            .text();
        let rt_dirs = discover_dirs(&rt_repo, false).unwrap();
        assert!(is_reftable(&rt_dirs.git_dir, &rt_dirs.common_dir));
        assert_eq!(
            resolve_ref_fast(&rt_dirs.git_dir, &rt_dirs.common_dir, "HEAD").as_deref(),
            Some(rt_head.as_str())
        );
    }

    let _ = fs::remove_dir_all(&root);
}
