use aigit_test_kit::{TestRepo, WAIT_LIMIT, run_output_timeout, wait_child_output};
use serde_json::Value;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

fn setup_repo(label: &str) -> TestRepo {
    let repo = TestRepo::new(
        "wake-token-lock",
        label,
        aigit_test_kit::cargo_bin!("aigit-agent"),
    );
    repo.link_bin(&repo.aigit, "aigit");
    repo.link_bin(aigit_test_kit::cargo_bin!("aigit-agent"), "aigit-agent");
    fs::write(repo.repo.join("f.txt"), "hello\n").unwrap();
    repo.git(&repo.repo, &["add", "."]);
    repo.git(&repo.repo, &["commit", "-qm", "init"]);
    repo.init_aigit();
    repo
}

fn token_cmd(repo: &TestRepo, json: bool) -> Command {
    let mut cmd = repo.command(&repo.aigit, &repo.repo);
    cmd.args(["agent", "wake-token"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if json {
        cmd.arg("--json");
    }
    cmd
}

fn hold_lock(path: &Path) -> File {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = File::create(path).unwrap();
    file.lock().unwrap();
    file
}

fn parse_token(out: Output, json: bool) -> String {
    assert!(out.status.success(), "exit={:?}", out.status.code());
    let raw = String::from_utf8(out.stdout).unwrap();
    let tok = if json {
        let v: Value = serde_json::from_str(raw.trim()).unwrap();
        assert_eq!(v["ok"].as_bool(), Some(true));
        v["token"].as_str().unwrap().to_owned()
    } else {
        raw.trim().to_owned()
    };
    assert!(tok.len() == 64 && tok.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    tok
}

fn run_token(repo: &TestRepo, json: bool) -> String {
    let out = run_output_timeout("wake-token", &mut token_cmd(repo, json), WAIT_LIMIT);
    parse_token(out, json)
}

fn read_only(repo: &TestRepo, json: bool) -> Output {
    let mut cmd = repo.command(&repo.aigit, &repo.repo);
    cmd.args(["agent", "wake-token", "--if-exists"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if json {
        cmd.arg("--json");
    }
    run_output_timeout("wake-token --if-exists", &mut cmd, Duration::from_secs(5))
}

#[test]
fn if_exists_is_read_only_when_missing_and_does_not_wait_for_creation_lock() {
    let repo = setup_repo("read-only-missing");
    let home = repo.data_dir().join("agent");
    let token_path = home.join("wake-token");
    let lock_path = home.join("wake-token.lock");
    assert!(!home.exists());

    let text = read_only(&repo, false);
    assert!(text.status.success() && text.stderr.is_empty());
    assert_eq!(text.stdout, b"\n");
    assert!(!home.exists());

    let json = read_only(&repo, true);
    assert!(json.status.success() && json.stderr.is_empty());
    let reply: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(reply, serde_json::json!({"ok": true, "token": null}));
    assert!(!home.exists());

    let _guard = hold_lock(&lock_path);
    let locked = read_only(&repo, true);
    assert!(locked.status.success() && locked.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&locked.stdout).unwrap(),
        serde_json::json!({"ok": true, "token": null})
    );
    assert!(!token_path.exists());
}

#[test]
fn both_modes_report_read_errors_without_replacing_the_token() {
    let repo = setup_repo("read-only-error");
    let home = repo.data_dir().join("agent");
    fs::create_dir_all(&home).unwrap();
    let token_path = home.join("wake-token");
    let invalid = b"private-sentinel\xff";
    fs::write(&token_path, invalid).unwrap();

    for args in [&["--if-exists"][..], &[]] {
        let mut cmd = token_cmd(&repo, true);
        cmd.args(args);
        let out = run_output_timeout("wake-token", &mut cmd, WAIT_LIMIT);
        assert!(!out.status.success() && out.stderr.is_empty(), "{args:?}");
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(reply["ok"], false);
        assert_eq!(reply["error"], "state");
        assert!(!reply.to_string().contains("private-sentinel"));
        assert_eq!(fs::read(&token_path).unwrap(), invalid);
        assert!(!home.join("wake-token.lock").exists());
    }
}

#[test]
fn existing_token_succeeds_while_creation_lock_is_held() {
    let repo = setup_repo("fast-path");
    let lock_path = repo.data_dir().join("agent/wake-token.lock");
    let initial = run_token(&repo, false);

    {
        let lock = hold_lock(&lock_path);
        assert!(run_token(&repo, false) == initial && run_token(&repo, true) == initial);
        lock.unlock().unwrap();
    }

    fs::remove_file(&lock_path).unwrap();
    assert!(run_token(&repo, true) == initial && !lock_path.exists());
}

#[test]
fn concurrent_first_creation_returns_one_valid_token() {
    let repo = setup_repo("concurrent-create");
    let token_path = repo.data_dir().join("agent/wake-token");
    let lock_path = repo.data_dir().join("agent/wake-token.lock");
    assert!(!token_path.exists());

    let mut children: Vec<_> = {
        let lock = hold_lock(&lock_path);
        let mut kids: Vec<_> = (0..6)
            .map(|i| (token_cmd(&repo, i % 2 == 1).spawn().unwrap(), i % 2 == 1))
            .collect();
        assert!(!token_path.exists());
        for (c, _) in &mut kids {
            assert!(c.try_wait().unwrap().is_none());
        }
        lock.unlock().unwrap();
        kids
    };

    let tokens: Vec<String> = children
        .drain(..)
        .map(|(c, json)| parse_token(wait_child_output("wake-token", c, WAIT_LIMIT), json))
        .collect();
    assert!(tokens.iter().all(|t| t == &tokens[0]));
    assert!(fs::read_to_string(&token_path).unwrap().trim() == tokens[0]);
}
