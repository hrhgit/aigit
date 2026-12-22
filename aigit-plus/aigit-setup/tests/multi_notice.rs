//! `setup --remote` prints the data-sharing notice before its first remote push.
mod common;

use common::Env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn setup_warns_before_first_push_and_keeps_json_stdout_clean() {
    let env = Env::new("multi-notice");
    env.link_multi();
    let bare = env.repo.root.join("remote.git");
    fs::create_dir_all(&bare).unwrap();
    env.repo
        .git(&bare, &["init", "--bare", "--initial-branch=main", "-q"]);
    let entered = env.repo.root.join("push-entered");
    let release = env.repo.root.join("push-release");
    let hook = bare.join("hooks/pre-receive");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\n: > '{}'\nwhile [ ! -f '{}' ]; do sleep 0.01; done\n",
            entered.display(),
            release.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let bare = bare.to_str().unwrap();
    let mut command = env.repo.command(&env.repo.aigit, &env.repo.repo);
    command
        .args(["setup", "--project", "--remote", bare, "--json"])
        .env("AIGIT_NO_RUNNER", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut notice = None;
    let mut push_started = false;
    while Instant::now() < deadline {
        if entered.exists() {
            push_started = true;
        }
        while let Ok(line) = rx.try_recv() {
            if line.contains("正在做的内容") && line.contains("会推到远端") {
                notice = Some(line);
            }
        }
        if push_started && notice.is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // Release the isolated receiver even if the notice is missing.
    fs::write(&release, "continue\n").unwrap();
    let output = child.wait_with_output().unwrap();
    reader.join().unwrap();
    let _ = env
        .repo
        .aigit_raw(&env.repo.repo, &["multi", "uninstall"], &[], None);

    assert!(
        push_started,
        "the first setup push never reached the gated remote"
    );
    assert!(
        notice.is_some(),
        "setup must show the data-sharing notice while the first push is still blocked"
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .expect("setup --json stdout must contain only the final JSON object");
    assert_eq!(json["ok"], true);
}
