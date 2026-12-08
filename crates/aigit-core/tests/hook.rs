//! How a program from outside is run and waited for.
#![cfg(unix)]
use aigit_core::hook::{self, Ran};
use std::fs;
use std::process::Command;
use std::time::{Duration, Instant};

// 86. 马上就答的程序不用等满一步（20 毫秒）：问 20 次，总共用的时间比“每次至少等一步”少。
#[test]
fn a_program_that_answers_at_once_is_not_waited_for_a_whole_step() {
    let dir = std::env::temp_dir().join(format!("aigit-test-step-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (times, step) = (20, Duration::from_millis(20));
    let start = Instant::now();
    for _ in 0..times {
        let ran = hook::run(
            Command::new("true"),
            &dir.join("ask"),
            "",
            Duration::from_secs(30),
            &|| Ok(false),
        );
        assert!(matches!(ran, Ok(Ran::Exited { status, .. }) if status.success()));
    }
    let took = start.elapsed();
    fs::remove_dir_all(&dir).unwrap();
    assert!(took < step * times, "{took:?}");
}

// hook 输出包含非 UTF-8 字节时不置空，改为 lossy 解码保留其余文本和 JSON 字段。
#[test]
fn non_utf8_stdout_and_stderr_are_preserved_lossily() {
    let dir = std::env::temp_dir().join(format!("aigit-test-nonutf8-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let mut cmd = Command::new("sh");
    cmd.args([
        "-c",
        r#"printf '{"decision":"deny","reason":"bad \377 byte"}\n'; printf 'err \376 msg\n' >&2"#,
    ]);
    let ran = hook::run(cmd, &dir.join("ask"), "", Duration::from_secs(30), &|| {
        Ok(false)
    })
    .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    match ran {
        Ran::Exited {
            status,
            stdout,
            stderr,
        } => {
            assert!(status.success());
            let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
            assert_eq!(parsed["decision"], "deny");
            assert!(parsed["reason"].as_str().unwrap().contains("bad "));
            assert!(stderr.contains("err "));
            assert!(stderr.contains("msg"));
        }
        _ => panic!("expected Exited"),
    }
}
