//! `exclude_concurrency` 共享测试夹具：隔离仓库、复制 `aigit-agent-demo` 最小包、
//! 启动带 stdin 与屏障环境变量的子进程，以及读取公共 `info/exclude` 与锁路径。

use crate::common::{Env, MERGING_CLAUDE};
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

pub const USER_HEADER: &str = "# user rules\n*.keep\n";
pub const DEMO_BLOCK: &str =
    "# aigit-agent-demo start\n/.demo-host/aigit-agent.json\n# aigit-agent-demo end\n";

fn demo_source() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("aigit-plus")
        .join("aigit-agent")
        .join("examples")
        .join("demo-host")
        .join("aigit-agent-demo")
}

pub fn has_python310() -> bool {
    let Ok(out) = Command::new("python3")
        .args([
            "-c",
            "import sys; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)",
        ])
        .output()
    else {
        return false;
    };
    out.status.success()
}

pub fn prepare_demo_copy(env: &Env) -> PathBuf {
    let dst_dir = env.repo.root.join("adapters");
    fs::create_dir_all(&dst_dir).unwrap();
    let src = demo_source();
    let dst = dst_dir.join("aigit-agent-demo");
    fs::copy(&src, &dst).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dst, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let pkg_src = src.parent().unwrap().join("demo_host");
    let pkg_dst = dst_dir.join("demo_host");
    fs::create_dir_all(&pkg_dst).unwrap();
    for entry in fs::read_dir(&pkg_src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_file() && path.extension().is_some_and(|e| e == "py") {
            fs::copy(&path, pkg_dst.join(entry.file_name())).unwrap();
        }
    }
    dst
}

pub fn register_host(env: &Env, id: &str, program: &Path) {
    env.repo.git(
        &env.repo.repo,
        &[
            "config",
            "--local",
            &format!("aigit-agent.host.{id}.path"),
            program.to_str().unwrap(),
        ],
    );
}

pub fn setup_dual_host_env(name: &str) -> (Env, PathBuf) {
    let env = Env::new(name);
    env.copy_host_package("claude");
    env.copy_host_package("agy");
    env.write_bin("claude", MERGING_CLAUDE);
    env.write_bin("agy", "#!/bin/sh\necho '[]'\n");
    let demo = prepare_demo_copy(&env);
    let claude_adapter = env.repo.bin_dir.join("aigit-agent-claude");
    register_host(&env, "claude", &claude_adapter);
    register_host(&env, "demo", &demo);
    let exclude = env.repo.repo.join(".git/info/exclude");
    fs::write(&exclude, USER_HEADER).unwrap();
    (env, demo)
}

pub fn spawn_with_stdin(
    env: &Env,
    program: &Path,
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, String)],
    stdin_payload: Option<&[u8]>,
) -> Child {
    let mut cmd = env.repo.command(program, cwd);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn child");
    if let Some(bytes) = stdin_payload {
        let mut sin = child.stdin.take().expect("stdin");
        sin.write_all(bytes).expect("write stdin");
    }
    child
}

pub fn parse_json_output(out: &Output) -> Value {
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.trim()).unwrap_or_else(|e| {
        panic!(
            "expected JSON output (exit={:?}): {e}\nstdout={text}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

pub fn host_setup_payload(id: &str, op: &str, dirs: &[&Path], program: &Path) -> Vec<u8> {
    let mut raw = serde_json::to_vec(&json!({
        "version": 1,
        "id": id,
        "op": op,
        "scope": "project",
        "dirs": dirs.iter().map(|d| d.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        "program": program.to_string_lossy().into_owned(),
    }))
    .unwrap();
    raw.push(b'\n');
    raw
}

pub fn demo_setup_payload(op: &str, dirs: &[&Path], program: &Path) -> Vec<u8> {
    host_setup_payload("demo", op, dirs, program)
}

pub fn agent_host_setup_payload(op: &str, dirs: &[&Path], hosts: &[&str]) -> Vec<u8> {
    let mut raw = serde_json::to_vec(&json!({
        "version": 1,
        "op": op,
        "scope": "project",
        "dirs": dirs.iter().map(|d| d.to_string_lossy().into_owned()).collect::<Vec<_>>(),
        "hosts": hosts,
    }))
    .unwrap();
    raw.push(b'\n');
    raw
}

pub fn exclude_text(env: &Env) -> String {
    fs::read_to_string(env.repo.repo.join(".git/info/exclude")).unwrap_or_default()
}

pub fn exclude_lock_path(env: &Env) -> PathBuf {
    env.repo
        .repo
        .join(".git")
        .canonicalize()
        .unwrap()
        .join("aigit-info-exclude.lock")
}

pub fn release_barrier(dir: &Path) {
    fs::write(dir.join("go"), b"1\n").unwrap();
}
