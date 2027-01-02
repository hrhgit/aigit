//! 用真的 `aigit` 和 `aigit-issue` 在临时仓库里跑。
use aigit_test_kit::{RunOut, TestRepo, wait_center_idle};
use serde_json::{Value, json};
use std::fs;
use std::ops::Deref;

fn issue_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-issue")
}

struct Lab(TestRepo);

impl Deref for Lab {
    type Target = TestRepo;
    fn deref(&self) -> &TestRepo {
        &self.0
    }
}

impl Lab {
    fn new(name: &str) -> Self {
        let lab = Self(TestRepo::new("aigit-issue-it", name, issue_bin()));
        lab.link_bin(issue_bin(), "aigit-issue");
        lab.write(&lab.repo, "f.txt", "one\n");
        lab.git(&lab.repo, &["add", "-A"]);
        lab.git(&lab.repo, &["commit", "-q", "-m", "init"]);
        lab.init_aigit();
        lab.git(&lab.repo, &["config", "aigit.machineName", "box"]);
        lab
    }

    fn run(&self, args: &[&str]) -> RunOut {
        let args = [&["issue"], args].concat();
        self.aigit_raw(&self.repo, &args, &[], None)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let said = self.run(args);
        assert_eq!(said.code, 0, "{args:?} {} {}", said.out, said.err);
        said.json
    }

    fn new_issue(&self, name: &str, title: &str) -> Value {
        self.ok(&[
            "new",
            name,
            "--area",
            "disk",
            "--title",
            title,
            "--what",
            "看到了",
        ])
    }

    fn names(&self, args: &[&str]) -> Vec<String> {
        let said = self.ok(&[&["list"], args].concat());
        let all = said["issues"].as_array().unwrap();
        all.iter()
            .map(|i| i["name"].as_str().unwrap()[11..].into())
            .collect()
    }
}

#[test]
fn an_issue_goes_from_new_to_closed_with_its_fix() {
    let lab = Lab::new("life");
    let made = lab.new_issue("sweep-flake", "清理偶尔失败");
    let path = lab.repo.join(made["path"].as_str().unwrap());
    let text = fs::read_to_string(&path).unwrap();
    let head = lab.git(&lab.repo, &["rev-parse", "HEAD"]);
    assert!(
        text.starts_with("---\nstatus: open\narea: disk\nseen: 20"),
        "{text}"
    );
    assert!(text.contains(&format!(" box {}\n", &head[..8])), "{text}");
    assert!(
        text.ends_with("# 清理偶尔失败\n\n**现象：** 看到了\n"),
        "{text}"
    );

    // 同名不盖掉，相近的会列出来。
    assert_eq!(
        lab.run(&[
            "new",
            "sweep-flake",
            "--area",
            "x",
            "--title",
            "y",
            "--what",
            "z"
        ])
        .json["error"],
        "exists"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    let near = lab.new_issue("other", "清理有时失败");
    assert!(
        near["similar"][0]["name"]
            .as_str()
            .unwrap()
            .ends_with("sweep-flake"),
        "{near}"
    );

    lab.ok(&["seen", "sweep-flake", "--version", "v2"]);
    assert_eq!(lab.names(&["--main"]), Vec::<String>::new(), "还没落地");
    lab.aigit(&lab.repo, &["land", "-m", "记下来"]);
    assert_eq!(lab.names(&["--main"]).len(), 2);

    lab.ok(&["close", "sweep-flake", "补了锁"]);
    assert_eq!(lab.names(&[]), ["other"]);
    assert_eq!(
        lab.names(&["--main"]).len(),
        2,
        "修复落地前主干上仍是没解决"
    );
    assert_eq!(
        lab.run(&["close", "sweep-flake", "再来"]).json["error"],
        "closed"
    );
    let all = lab.ok(&["list", "--all"]);
    let done = all["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["status"] == "fixed")
        .unwrap();
    assert_eq!(done["seen"].as_array().unwrap().len(), 2);
    assert!(
        done["body"]
            .as_str()
            .unwrap()
            .ends_with("**处理：** 补了锁")
    );
}

/// 需求和故障放在一处，按 `kind` 分开看。没写 `kind` 的旧文件都算故障。
#[test]
fn a_need_met_at_work_is_kept_apart_from_bugs() {
    let lab = Lab::new("need");
    lab.new_issue("sweep-flake", "清理偶尔失败");
    let base = [
        "new",
        "pick-tests",
        "--area",
        "test",
        "--title",
        "想只跑几条",
        "--what",
        "只能全跑",
    ];
    let need = [&base[..], &["--kind", "need"]].concat();
    for args in [&need[..], &[&base[..], &["--want", "能指定"]].concat()] {
        assert_eq!(lab.run(args).json["error"], "argument", "{args:?}");
    }
    let made = lab.ok(&[&need[..], &["--impact", "多等一轮", "--want", "能指定"]].concat());
    let text = fs::read_to_string(lab.repo.join(made["path"].as_str().unwrap())).unwrap();
    assert!(
        text.starts_with("---\nstatus: open\nkind: need\narea: test\n"),
        "{text}"
    );
    assert!(
        text.ends_with("**现象：** 只能全跑\n\n**影响：** 多等一轮\n\n**想要的：** 能指定\n"),
        "{text}"
    );
    assert_eq!(lab.names(&["--kind", "need"]), ["pick-tests"]);
    assert_eq!(lab.names(&["--kind", "bug"]), ["sweep-flake"]);
    assert_eq!(lab.names(&[]).len(), 2);
    lab.ok(&["seen", "pick-tests", "--version", "v2"]);
    lab.ok(&["close", "pick-tests", "加了选项"]);
    let all = lab.ok(&["list", "--all", "--kind", "need"]);
    assert_eq!(all["issues"][0]["status"], "fixed", "{all}");
    assert_eq!(all["issues"][0]["kind"], "need", "{all}");
}

#[test]
fn a_badly_written_file_is_reported_and_left_alone() {
    let lab = Lab::new("broken");
    lab.write(&lab.repo, "docs/issues/README.md", "说明\n");
    lab.write(&lab.repo, "docs/issues/2026-01-02-bad.md", "# 忘了字段\n");
    let said = lab.ok(&["list"]);
    assert_eq!(said["broken"].as_array().unwrap().len(), 1, "{said}");
    assert_eq!(said["broken"][0]["path"], "docs/issues/2026-01-02-bad.md");
    for bad in ["Has Space", "大写", ""] {
        assert_eq!(
            lab.run(&["new", bad, "--area", "a", "--title", "t", "--what", "w"])
                .json["error"],
            "argument"
        );
    }
}

#[test]
fn the_folder_is_a_setting() {
    let lab = Lab::new("dir");
    lab.git(&lab.repo, &["config", "aigit-issue.dir", "notes/bugs"]);
    let made = lab.new_issue("a", "一件事");
    assert!(
        made["path"].as_str().unwrap().starts_with("notes/bugs/20"),
        "{made}"
    );
    lab.git(&lab.repo, &["config", "aigit-issue.dir", "../out"]);
    assert_eq!(lab.run(&["list"]).json["error"], "config");
}

/// 反复出现的攒成候选，只在状态里报给人看，不交给落地的 agent，记下以后不再报。
#[cfg(unix)]
#[test]
fn a_repeated_alarm_is_shown_in_status_until_recorded() {
    let lab = Lab::new("collect");
    let reply = lab.root.join("noisy.json");
    let told = lab.root.join("told");
    lab.write_exec(
        lab.bin_dir.join("aigit-noisy"),
        &format!("#!/bin/sh\ncat '{}'\n", reply.display()),
    );
    lab.write_exec(
        lab.bin_dir.join("aigit-agent"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncat >/dev/null\necho '{{\"ok\":true}}'\n",
            told.display()
        ),
    );
    lab.git(&lab.repo, &["config", "--add", "aigit.status", "noisy"]);
    lab.ok(&["install"]);
    let now = aigit_plugin_kit::now();
    let state = lab.data_dir().join("issue/state.json");
    for n in 0..3 {
        fs::write(
            &reply,
            json!({"ok": true, "alarms": [{"kind": "k", "text": "又满了", "since": now - n}]})
                .to_string(),
        )
        .unwrap();
        lab.ok(&["_tick"]);
        // 十分钟内再叫不会重问；测试里把上次的时间拨回去。
        let mut v: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
        v["checked"] = json!(0);
        fs::write(&state, v.to_string()).unwrap();
    }
    let list = lab.ok(&["list"]);
    let one = &list["candidates"][0];
    assert_eq!(
        (&one["times"], &one["kind"]),
        (&json!(3), &json!("alarm")),
        "{list}"
    );
    let id = one["id"].as_str().unwrap().to_string();

    let alarms = || lab.ok(&["status"])["alarms"].clone();
    assert_eq!(alarms()[0]["kind"], "candidates", "{}", alarms());
    // 自己的警报不会又变成候选。
    let mut v: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    assert_eq!(v["signals"].as_object().unwrap().len(), 1, "{v}");
    v["checked"] = json!(0);
    fs::write(&state, v.to_string()).unwrap();
    lab.ok(&["_tick"]);
    assert_eq!(lab.ok(&["list"])["candidates"].as_array().unwrap().len(), 1);

    lab.write(&lab.repo, "f.txt", "two\n");
    lab.aigit(&lab.repo, &["land", "-m", "two"]);
    wait_center_idle(&lab.data_dir(), &[], std::time::Duration::from_secs(20));
    let said = fs::read_to_string(&told).unwrap_or_default();
    assert!(!said.contains(&id) && !said.contains("tell"), "{said}");

    let made = lab.ok(&[
        "new",
        "full-again",
        "--area",
        "noisy",
        "--title",
        "反复报满",
        "--from",
        &id,
    ]);
    let text = fs::read_to_string(lab.repo.join(made["path"].as_str().unwrap())).unwrap();
    assert!(text.contains("又满了"), "{text}");
    assert_eq!(lab.ok(&["list"])["candidates"], json!([]));
    assert_eq!(alarms(), json!([]));
    assert_eq!(lab.run(&["skip", "nope"]).json["error"], "not_found");
}

#[cfg(unix)]
#[test]
fn collection_reads_valid_snapshots_and_queries_only_the_missing_summaries() {
    use aigit_plugin_kit::{now, snapshot};
    let lab = Lab::new("status-snapshot");
    let test = lab.bin_dir.join("aigit-test");
    let calls = lab.root.join("test-called");
    let agent = lab.root.join("agent-called");
    lab.write_exec(
        &test,
        &format!(
            "#!/bin/sh\ntouch '{}'\necho '{{\"ok\":true}}'\n",
            calls.display()
        ),
    );
    lab.write_exec(lab.bin_dir.join("aigit-agent"), &format!(
        "#!/bin/sh\necho \"$AIGIT_IN_PLUGIN_STATUS $*\" >> '{}'\necho '{{\"ok\":true,\"alarms\":[{{\"kind\":\"one\",\"since\":{}}}]}}'\n",
        agent.display(), now() - 86401
    ));
    for plugin in ["test", "agent", "agent"] {
        lab.git(&lab.repo, &["config", "--add", "aigit.status", plugin]);
    }
    let test = test.canonicalize().unwrap();
    let stamp = test.metadata().unwrap();
    let modified = stamp
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let saved = json!({
        "format": 2, "read_at": now(),
        "basis": {
            "program": [test, [modified.as_nanos() as u64, stamp.len()]],
            "env": {"HOME": lab.root, "XDG_CONFIG_HOME": lab.root.join(".config"),
                    "GIT_CONFIG_GLOBAL": lab.gitconfig, "GIT_CONFIG_NOSYSTEM": "1"},
            "files": {}, "refs": {}, "locks": []
        },
        "answer": {"ok": true, "failures": [{"block": "one", "state": "flaky", "updated_at": now()}]}
    });
    let dir = lab.data_dir().join("test");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(snapshot::FILE), saved.to_string()).unwrap();
    lab.ok(&["_tick"]);
    assert!(!calls.exists());
    assert_eq!(fs::read_to_string(&agent).unwrap(), "1 status --json\n");
    let list = lab.ok(&["list"]);
    let candidates = list["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 2, "{list}");
    assert!(candidates.iter().any(|v| v["kind"] == "flaky"));
    assert!(candidates.iter().any(|v| v["kind"] == "alarm"));
    // 换了程序，快照失效，下轮重新问。
    fs::remove_file(lab.data_dir().join("issue/state.json")).unwrap();
    lab.write_exec(
        &test,
        &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", calls.display()),
    );
    lab.ok(&["_tick"]);
    assert!(calls.exists());
}

#[test]
fn a_report_is_printed_without_paths_or_code() {
    let lab = Lab::new("report");
    lab.ok(&[
        "new",
        "crash",
        "--area",
        "a",
        "--title",
        "崩了",
        "--what",
        "在 /home/me/x 里\n```\nsecret\n```",
    ]);
    let text = lab.ok(&["report", "crash"])["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        !text.contains("/home/me") && !text.contains("secret"),
        "{text}"
    );
    assert!(
        text.contains("aigit") && text.contains("git version"),
        "{text}"
    );
    assert!(
        lab.ok(&["report", "crash", "--full"])["text"]
            .as_str()
            .unwrap()
            .contains("secret")
    );
}
