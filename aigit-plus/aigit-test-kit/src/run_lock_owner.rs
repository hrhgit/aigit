//! 在测试子进程中启动常驻服务，供父测试强杀启动者并验证自退出。

use super::{TestRepo, wait_for_ok};
use aigit_plugin_kit::run_lock::RunLock;
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const OWNER_ROOT: &str = "AIGIT_TEST_RUN_LOCK_OWNER";
const LOCK: &str = "child-run.lock";
const READY: &str = "child-run-ready.json";

pub fn spawn_run_lock_owner(repo: &TestRepo, test: &str) -> (Child, PathBuf, Value) {
    let mut child = repo
        .command(std::env::current_exe().unwrap(), &repo.repo)
        .args(["--exact", test, "--nocapture"])
        .env(OWNER_ROOT, &repo.root)
        .env("AIGIT_NO_RUNNER", "1")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let ready = repo.root.join(READY);
    let result = wait_for_ok("child starts detached service", || {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "run-lock owner exited early"
        );
        let bytes = fs::read(&ready).map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    });
    (child, repo.root.join(LOCK), result)
}

/// 由测试二进制的指定用例调用。普通测试运行时直接返回。
pub fn run_lock_owner(aigit_bin: impl FnOnce() -> &'static Path, args: &[&str]) {
    let Some(root) = std::env::var_os(OWNER_ROOT).map(PathBuf::from) else {
        return;
    };
    let lock = RunLock::acquire(&root.join(LOCK)).unwrap();
    let mut command = Command::new(aigit_bin());
    lock.pass_to(&mut command);
    let output = command.arg("--json").args(args).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    aigit_plugin_kit::fsutil::write_atomic(&root.join(READY), &output.stdout, false, false)
        .unwrap();
    // 父测试保留写端以便强杀我们。父测试提前结束时，EOF 也能放锁。
    assert_eq!(std::io::stdin().read(&mut [0]).unwrap(), 0);
}
