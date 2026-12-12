use aigit_plugin_kit::platform::{self, TimedOutput};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn temp_root(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aigit-kit-timeout-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn run_with_timeout_completes_with_stdin_and_unlimited_mode() {
    let mut ok_cmd = platform::shell_command("cat", &[]);
    let ok_res = platform::run_with_timeout(
        &mut ok_cmd,
        Some(b"hello timeout"),
        Some(Duration::from_secs(5)),
    )
    .unwrap();
    match ok_res {
        TimedOutput::Completed(out) => {
            assert!(out.status.success());
            assert_eq!(String::from_utf8_lossy(&out.stdout), "hello timeout");
        }
        TimedOutput::TimedOut { elapsed } => {
            panic!("cat unexpectedly timed out after {elapsed:?}");
        }
    }

    let mut unlimited = platform::shell_command("printf '%s' ok", &[]);
    let unlimited_res = platform::run_with_timeout(&mut unlimited, None, None).unwrap();
    match unlimited_res {
        TimedOutput::Completed(out) => {
            assert!(out.status.success());
            assert_eq!(String::from_utf8_lossy(&out.stdout), "ok");
        }
        TimedOutput::TimedOut { .. } => unreachable!("None timeout cannot time out"),
    }
}

#[test]
fn run_with_timeout_kills_grandchild_and_pipe_holder_on_timeout() {
    let root = temp_root("tree");
    let pid_file = root.join("grandchild.pid");
    let Some((prog, args)) = platform::grandchild_sleep_command(&pid_file, 30) else {
        let _ = fs::remove_dir_all(&root);
        return;
    };
    let mut hang_cmd = Command::new(prog);
    hang_cmd.args(args);
    let t0 = Instant::now();
    let res =
        platform::run_with_timeout(&mut hang_cmd, None, Some(Duration::from_millis(400))).unwrap();
    let wall = t0.elapsed();
    assert!(
        matches!(res, TimedOutput::TimedOut { .. }),
        "expected TimedOut, got {res:?}"
    );
    assert!(wall < Duration::from_secs(5), "timeout took {wall:?}");

    let pid: u32 = fs::read_to_string(&pid_file)
        .expect("grandchild pid file should have been written before timeout")
        .trim()
        .parse()
        .expect("valid grandchild pid");
    let dead_deadline = Instant::now() + Duration::from_secs(2);
    while platform::is_process_alive(pid) && Instant::now() < dead_deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    let alive = platform::is_process_alive(pid);
    if alive {
        let _ = platform::kill_pid(pid);
    }
    assert!(
        !alive,
        "run_with_timeout must kill grandchild pid {pid} on timeout"
    );

    // 直接子进程先退出但孙进程仍占着 stdout 管道：超限后同样杀掉孙进程并返回 TimedOut。
    let pipe_pid_file = root.join("pipe-holder.pid");
    let script = format!(
        "sleep 30 &\necho $! > '{}'\nexit 0\n",
        pipe_pid_file.display()
    );
    let mut pipe_holder = platform::shell_command(&script, &[]);
    let t1 = Instant::now();
    let pipe_res =
        platform::run_with_timeout(&mut pipe_holder, None, Some(Duration::from_millis(400)))
            .unwrap();
    assert!(
        matches!(pipe_res, TimedOutput::TimedOut { .. }),
        "expected TimedOut for pipe-holding grandchild, got {pipe_res:?}"
    );
    assert!(t1.elapsed() < Duration::from_secs(5));
    if let Ok(text) = fs::read_to_string(&pipe_pid_file)
        && let Ok(holder_pid) = text.trim().parse::<u32>()
    {
        let dead_deadline = Instant::now() + Duration::from_secs(2);
        while platform::is_process_alive(holder_pid) && Instant::now() < dead_deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        let holder_alive = platform::is_process_alive(holder_pid);
        if holder_alive {
            let _ = platform::kill_pid(holder_pid);
        }
        assert!(
            !holder_alive,
            "run_with_timeout must kill pipe-holding grandchild pid {holder_pid}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}
