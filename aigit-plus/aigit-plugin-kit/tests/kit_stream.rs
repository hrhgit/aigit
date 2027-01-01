//! `kit::center::Stream` 断流重开、重发判定与 `StderrTail` 尾缓冲测试。

#[cfg(unix)]
use aigit_plugin_kit::center::Stream;
use aigit_plugin_kit::center::{
    READ_ONLY_KERNEL_OPS, STDERR_TAIL_CAP, StderrTail, can_retry_after_send,
};
#[cfg(unix)]
use serde_json::Value;
use serde_json::json;
use std::io::Cursor;
#[cfg(unix)]
use std::process::Command;
#[cfg(unix)]
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn read_only_ops_include_merge_and_idempotent_keys_retry_after_send() {
    assert!(
        READ_ONLY_KERNEL_OPS.contains(&"merge"),
        "内核只读操作清单应含 merge：{READ_ONLY_KERNEL_OPS:?}"
    );
    for op in ["main", "changes", "events", "queue", "merge"] {
        assert!(
            can_retry_after_send(&json!({"op": op})),
            "只读操作 {op} 发出后断流应可重发"
        );
    }

    // 带 expect.queued: false 的 close 可安全重发。
    assert!(can_retry_after_send(
        &json!({"op": "close", "change": "c1", "expect": {"queued": false}})
    ));

    // 不满足条件的写请求不得发出后重发。
    for req in [
        json!({"op": "publish", "change": "c1"}),
        json!({"op": "enqueue", "change": "c1"}),
        json!({"op": "cancel", "entry": 1}),
        json!({"op": "close", "change": "c1"}),
        json!({"op": "close", "change": "c1", "expect": {"queued": true}}),
        json!({"op": "enqueue", "expect": {"queued": false}}),
    ] {
        assert!(
            !can_retry_after_send(&req),
            "非幂等写发出后断流不得重发：{req}"
        );
    }
}

#[test]
fn stderr_tail_keeps_last_4kib_and_attaches_hint() {
    let mut payload = vec![b'A'; STDERR_TAIL_CAP + 512];
    payload.extend_from_slice(b"TAIL_MARKER\n");
    let tail = StderrTail::spawn(Cursor::new(payload));
    let hint = tail.hint();
    assert!(
        hint.len() <= STDERR_TAIL_CAP,
        "尾缓冲不应超过 4 KiB：{}",
        hint.len()
    );
    assert!(hint.ends_with("TAIL_MARKER"), "应保留末尾内容：{hint}");
    assert_eq!(
        tail.attach("出错".into()),
        format!("出错：{hint}"),
        "attach 应拼接尾缓冲"
    );

    let empty = StderrTail::empty();
    assert_eq!(empty.attach("原话".into()), "原话");
}

#[cfg(unix)]
fn shell_script_command(script: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", script]);
    cmd
}

#[cfg(unix)]
#[test]
fn pending_read_can_resume_reuse_and_cancel_the_stream() {
    use aigit_plugin_kit::center::ReadOutcome;
    use std::time::Duration;
    let tmp = tempfile::tempdir().unwrap();
    let mut cmd = shell_script_command(
        r#"read -r _request
while [ ! -f ready ]; do sleep 0.01; done
echo '{"ok":true,"next":1}'
read -r _request
echo '{"ok":true,"next":2}'
read -r _request
cat >/dev/null
touch closed"#,
    );
    cmd.current_dir(tmp.path());
    let stream = Stream::open_command(cmd).unwrap();
    let request = json!({"op": "events", "wait_ms": 1000});
    let read = stream.begin_read(&request).unwrap();
    let ReadOutcome::Waiting(read) = read.receive(Duration::ZERO).unwrap() else {
        panic!("read completed before the reply");
    };
    std::fs::write(tmp.path().join("ready"), "").unwrap();
    let ReadOutcome::Ready(mut stream, result) = read.receive(aigit_test_kit::WAIT_LIMIT).unwrap()
    else {
        panic!("missing reply");
    };
    assert_eq!(result["next"], 1);
    assert_eq!(stream.ask(&request).unwrap()["next"], 2);
    let pid = stream.pid();
    drop(stream.begin_read(&request).unwrap());
    assert!(tmp.path().join("closed").exists());
    assert!(!aigit_plugin_kit::platform::is_process_alive(pid));
}

#[cfg(unix)]
#[test]
fn stream_ask_with_reopen_retries_retryable_and_honors_before_reopen_rejection() {
    // 1. 第一次进程读完请求后直接崩溃（AfterSend）；第二次正常答 ok。
    let opens = AtomicUsize::new(0);
    let mut slot: Option<Stream> = None;
    let open = || {
        let n = opens.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            shell_script_command("IFS= read -r _line; echo 'CRASH_1' >&2; exit 1")
        } else {
            shell_script_command(
                "while IFS= read -r _line; do printf '{\"ok\":true,\"reopened\":true}\\n'; done",
            )
        }
    };

    // 只读 merge 发出后断流：自动重开并重发成功。
    let merge_ans = Stream::ask_reopen(
        &mut slot,
        &json!({"op": "merge", "tree": "t", "base": "b"}),
        open,
    );
    assert_eq!(merge_ans["ok"], true, "{merge_ans}");
    assert_eq!(merge_ans["reopened"], true, "{merge_ans}");
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    drop(slot);

    // 2. 非幂等写发出后断流：不重开也不重发，直接返回带 stderr 诊断的 aigit 错误。
    let opens_nr = AtomicUsize::new(0);
    let mut slot_nr: Option<Stream> = None;
    let non_retry = Stream::ask_reopen(&mut slot_nr, &json!({"op": "publish"}), || {
        opens_nr.fetch_add(1, Ordering::SeqCst);
        shell_script_command("IFS= read -r _line; echo 'NR_BOOM' >&2; exit 1")
    });
    assert_eq!(non_retry["ok"], false, "{non_retry}");
    assert_eq!(non_retry["error"], "aigit", "{non_retry}");
    assert!(
        non_retry["message"]
            .as_str()
            .unwrap_or("")
            .contains("NR_BOOM"),
        "{non_retry}"
    );
    assert_eq!(opens_nr.load(Ordering::SeqCst), 1, "非幂等写不得重开");

    // 3. 断流准备重开时 before_reopen 拒绝：直接返回拒绝 JSON，不再起第二次进程。
    let opens_cb = AtomicUsize::new(0);
    let cb_calls = AtomicUsize::new(0);
    let mut slot_cb: Option<Stream> = None;
    let rejected = Stream::ask_with_reopen(
        &mut slot_cb,
        &json!({"op": "main"}),
        || {
            opens_cb.fetch_add(1, Ordering::SeqCst);
            shell_script_command("IFS= read -r _line; exit 1")
        },
        || -> std::result::Result<(), Value> {
            cb_calls.fetch_add(1, Ordering::SeqCst);
            Err(json!({"ok": false, "error": "stale_session", "message": "expired"}))
        },
    );
    assert_eq!(rejected["ok"], false, "{rejected}");
    assert_eq!(rejected["error"], "stale_session", "{rejected}");
    assert_eq!(cb_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        opens_cb.load(Ordering::SeqCst),
        1,
        "before_reopen 拒绝后不得再次起流进程"
    );
}

#[cfg(unix)]
#[test]
fn stream_answer_reopen_distinguishes_refusal_retry_and_transport_error() {
    // 1. 业务拒绝（ok: false）原样返回 Ok(Err(Refused))，不断流也不重开。
    let opens = AtomicUsize::new(0);
    let mut slot: Option<Stream> = None;
    let refused = Stream::answer_reopen(&mut slot, &json!({"op": "advance"}), || {
        opens.fetch_add(1, Ordering::SeqCst);
        Stream::open_command(shell_script_command(
            "while IFS= read -r _line; do printf '{\"ok\":false,\"error\":\"changed\",\"message\":\"moved\",\"data\":{\"main\":\"abc\"}}\\n'; done",
        ))
    })
    .expect("transport ok")
    .expect_err("expected Refused");
    assert_eq!(refused.code, "changed");
    assert_eq!(refused.message, "moved");
    assert_eq!(refused.data["main"], "abc");
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert!(slot.is_some(), "业务拒绝不应关闭流");
    drop(slot);

    // 2. 只读请求发出后断流：自动重开并返回 Ok(Ok(val))。
    let opens_r = AtomicUsize::new(0);
    let mut slot_r: Option<Stream> = None;
    let ok = Stream::answer_reopen(&mut slot_r, &json!({"op": "main"}), || {
        let n = opens_r.fetch_add(1, Ordering::SeqCst);
        let script = if n == 0 {
            "IFS= read -r _line; exit 1"
        } else {
            "while IFS= read -r _line; do printf '{\"ok\":true,\"main\":\"123\"}\\n'; done"
        };
        Stream::open_command(shell_script_command(script))
    })
    .expect("retry ok")
    .expect("not refused");
    assert_eq!(ok["main"], "123");
    assert_eq!(opens_r.load(Ordering::SeqCst), 2);
    drop(slot_r);

    // 3. 非幂等写发出后断流：直接返 Err("aigit")，不重开。
    let opens_w = AtomicUsize::new(0);
    let mut slot_w: Option<Stream> = None;
    let err = Stream::answer_reopen(&mut slot_w, &json!({"op": "publish"}), || {
        opens_w.fetch_add(1, Ordering::SeqCst);
        Stream::open_command(shell_script_command(
            "IFS= read -r _line; echo 'DEAD' >&2; exit 1",
        ))
    })
    .expect_err("expected transport error");
    assert_eq!(err.code, "aigit");
    assert!(err.message.contains("DEAD"), "{err}");
    assert_eq!(opens_w.load(Ordering::SeqCst), 1);
}
