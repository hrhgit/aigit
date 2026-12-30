#![cfg(target_os = "linux")]
use aigit_test_kit::{TestRepo, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn daemon_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-daemon")
}

fn lab(name: &str) -> TestRepo {
    let repo = TestRepo::new("daemon", name, daemon_bin());
    repo.link_bin(daemon_bin(), "aigit-daemon");
    repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
    repo.init_aigit();
    repo
}

/// 两个仓库共用的一个用户。
fn user(home: &Path) -> [(&'static str, &str); 4] {
    let home = home.to_str().unwrap();
    let config = Box::leak(format!("{home}/gitconfig").into_boxed_str());
    [
        ("XDG_CONFIG_HOME", home),
        ("XDG_STATE_HOME", home),
        ("GIT_CONFIG_GLOBAL", config),
        ("AIGIT_NO_SERVICE", "0"),
    ]
}

#[test]
fn a_due_check_is_asked_again_without_a_new_landing_or_manual_retry() {
    let repo = lab("queue");
    let dir = repo.connect("work");
    let gate = repo.root.join("allow");
    repo.write_exec(
        repo.bin_dir.join("aigit-check"),
        &format!(
            r#"#!/bin/sh
cat >/dev/null
if test -e '{}'; then
    echo '{{"decision":"allow"}}'
else
    echo '{{"decision":"pending","reason":"later"}}'
fi
"#,
            gate.display()
        ),
    );
    repo.aigit(&repo.repo, &["plugin", "add", "check", "--pre-land"]);
    repo.config("aigit.reaskAfter", "1");
    repo.write(&dir, "new", "ready");
    let main = repo.main_commit();
    let entry = repo.aigit_raw(
        &dir,
        &["land", "--no-wait"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(entry.code, 0, "{entry:?}");
    repo.aigit(&repo.repo, &["queue", "run"]);
    assert_eq!(repo.main_commit(), main);
    fs::write(gate, "").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    repo.aigit(&repo.repo, &["daemon", "run", "--once"]);
    wait_for("到期的检查重新询问并落地", || {
        repo.main_commit() != main
    });
    assert_eq!(repo.on_main("new"), "ready");
}

/// 装、改、卸只动自己写的那一份服务文件，用假的 systemctl。
#[test]
fn one_service_for_all_repositories() {
    let (a, b) = (lab("one"), lab("two"));
    let home = a.root.join("user");
    fs::create_dir_all(&home).unwrap();
    let run = |repo: &TestRepo, arg: &str| {
        repo.aigit_raw(&repo.repo, &["daemon", arg], &user(&home), None)
    };
    for repo in [&a, &b] {
        repo.write_exec(
            repo.bin_dir.join("systemctl"),
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$XDG_CONFIG_HOME/operations\"\n",
        );
    }
    let no_service = [&user(&home)[..3], &[("AIGIT_NO_SERVICE", "1")]].concat();
    let refused = a.aigit_raw(&a.repo, &["daemon", "install"], &no_service, None);
    assert_eq!(refused.json["error"], "unsupported", "{refused:?}");
    let told = a.aigit_raw(&a.repo, &["daemon", "status"], &no_service, None);
    assert!(told.json["unsupported"].is_string(), "{told:?}");
    assert_eq!(run(&a, "status").json["repos"], json!([]));

    let first = run(&a, "install");
    assert_eq!((first.code, &first.json["changed"]), (0, &json!(true)));
    let dir = home.join("systemd/user");
    let file = dir.join("aigit-daemon.service");
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains(" run\n") && text.contains("PATH="), "{text}");
    assert_eq!(run(&a, "install").json["changed"], false);

    run(&b, "install");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    let status = run(&a, "status").json;
    assert_eq!(status["repos"].as_array().unwrap().len(), 2, "{status}");
    assert_eq!(status["running"], false);
    assert_eq!(status["installed"], true);
    run(&a, "uninstall");
    assert_eq!(run(&a, "status").json["installed"], false);
    assert!(file.exists());
    let ours = fs::read(&file).unwrap();
    fs::write(&file, "我改过").unwrap();
    assert_eq!(run(&b, "install").json["error"], "service");
    fs::write(&file, ours).unwrap();
    assert_eq!(run(&b, "uninstall").code, 0);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    assert_eq!(run(&b, "uninstall").json["changed"], false);
    let calls = fs::read_to_string(home.join("operations")).unwrap();
    assert!(calls.contains("--user enable aigit-daemon\n"), "{calls}");
    assert!(calls.contains("--user disable --now aigit-daemon\n"));
}

/// 一个进程管几个仓库，慢的、坏的不耽误别的，换了程序就交接。
#[test]
fn one_process_keeps_every_repository_going() {
    let (a, b) = (lab("fast"), lab("slow"));
    let home = a.root.join("user");
    fs::create_dir_all(&home).unwrap();
    let config = home.join("gitconfig");
    let work = |repo: &TestRepo, name: &str, body: &str| {
        repo.write_exec(
            repo.bin_dir.join(format!("aigit-{name}")),
            &format!("#!/bin/sh\ntest \"$1\" = _tick || exit 1\n{body}\n"),
        );
        let program = repo.bin_dir.join(format!("aigit-{name}"));
        repo.config(&format!("aigit.{name}.program"), program.to_str().unwrap());
        repo.config(&format!("aigit.daemon.{name}"), "v1");
    };
    work(&a, "work", "echo x >> done");
    work(&b, "stuck", "sleep 20");
    a.config("aigit.daemon.missing", "v1");
    let global = |args: &[&str]| {
        let file = config.to_str().unwrap();
        a.git(&a.repo, &[&["config", "-f", file][..], args].concat())
    };
    for repo in [&a, &b] {
        let dir = repo.repo.join(".git");
        global(&["--add", "aigit-daemon.repo", dir.to_str().unwrap()]);
    }
    global(&["aigit-daemon.interval", "1"]);

    let exe = a.root.join("aigit-daemon");
    fs::copy(daemon_bin(), &exe).unwrap();
    let mut command = a.command(&exe, &a.repo);
    command.arg("run").envs(user(&home));
    command.env("AIGIT_EXE", &a.aigit);
    let mut daemon = command.spawn().unwrap();
    let done = || fs::read_to_string(a.repo.join(".git/done")).unwrap_or_default();
    wait_for("快的不等慢的", || done().len() >= 6);
    let status = || {
        a.aigit_raw(&a.repo, &["daemon", "status"], &user(&home), None)
            .json
    };
    let said = status();
    assert_eq!(said["pid"], daemon.id(), "{said}");
    let error = said["repos"][0]["last"]["error"].as_str().unwrap();
    assert!(error.contains("aigit-missing"), "{said}");
    let other = a.aigit_raw(&a.repo, &["daemon", "run"], &user(&home), None);
    assert_eq!(other.code, 0, "已经有一个在跑：{other:?}");

    // 换版：慢的那个还没答完时先等它，之后同一个进程号换成新程序接着跑。
    b.git(&b.repo, &["config", "--unset", "aigit.daemon.stuck"]);
    let started = status_started(&home);
    let mut bytes = fs::read(daemon_bin()).unwrap();
    bytes.push(0);
    let new = a.root.join("new");
    fs::write(&new, bytes).unwrap();
    fs::set_permissions(&new, fs::metadata(&exe).unwrap().permissions()).unwrap();
    fs::rename(&new, &exe).unwrap();
    wait_for("交接给新程序", || status_started(&home) > started);
    assert_eq!(status()["pid"], daemon.id());
    let before = done().len();
    wait_for("接着核对", || done().len() > before);
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    assert_eq!(status()["running"], false);
}

fn status_started(home: &Path) -> i64 {
    let text = fs::read(home.join("aigit/daemon/state.json")).unwrap();
    let state: Value = serde_json::from_slice(&text).unwrap();
    state["started"].as_i64().unwrap()
}
