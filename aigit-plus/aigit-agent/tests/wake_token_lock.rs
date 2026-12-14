use aigit_plugin_kit::testing::{TestRepo, WAIT_LIMIT, run_output_timeout, wait_child_output};
use serde_json::Value;
use std::fs::{self, File};
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn setup_repo(label: &str) -> TestRepo {
    let repo = TestRepo::new("wake-token-lock", label, env!("CARGO_BIN_EXE_aigit-agent"));
    repo.link_bin(&repo.aigit, "aigit");
    repo.link_bin(env!("CARGO_BIN_EXE_aigit-agent"), "aigit-agent");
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
