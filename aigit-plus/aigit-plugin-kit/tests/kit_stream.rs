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
    for op in [
        "main", "status", "changes", "show", "latest", "events", "queue", "entry", "merge",
    ] {
        assert!(
            can_retry_after_send(&json!({"op": op})),
            "只读操作 {op} 发出后断流应可重发"
        );
    }

    // 带幂等键的写请求可重发。
    assert!(can_retry_after_send(
        &json!({"op": "enqueue", "request_id": "up/m/1/land/v"})
    ));
    assert!(can_retry_after_send(
        &json!({"op": "cancel", "if_request": "up/m/1/land/v"})
    ));
    assert!(can_retry_after_send(
        &json!({"op": "close", "change": "c1", "unless_queued": true})
    ));

    // 不带幂等键的写请求（含空串、false 或错放字段）不得发出后重发。
    for req in [
        json!({"op": "publish", "change": "c1"}),
        json!({"op": "enqueue", "change": "c1", "request_id": ""}),
        json!({"op": "cancel", "entry": 1}),
        json!({"op": "cancel", "if_request": ""}),
        json!({"op": "close", "change": "c1"}),
        json!({"op": "close", "change": "c1", "unless_queued": false}),
        json!({"op": "enqueue", "unless_queued": true}),
        json!({"op": "publish", "if_request": "r1"}),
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
