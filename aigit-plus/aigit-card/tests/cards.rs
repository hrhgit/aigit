use aigit_plugin_kit::now;
use aigit_test_kit::{TestRepo, build_bin, copy_bin, wait_for};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[path = "cards/fields.rs"]
mod fields;
#[path = "cards/on_write.rs"]
mod on_write;

const SESSION: &str = "019c0000-0000-7000-8000-000000000001";
fn card_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-card")
}
struct Lab {
    repo: TestRepo,
    a: PathBuf,
    b: PathBuf,
}

impl Lab {
    fn new() -> Self {
        let mut repo = TestRepo::new("aigit-card", "cards", card_bin());
        copy_bin(
            card_bin(),
            repo.bin_dir
                .join(format!("aigit-card{}", std::env::consts::EXE_SUFFIX)),
        );
        repo.set_env("AIGIT_NO_RUNNER", "1");
        repo.git(&repo.repo, &["commit", "--allow-empty", "-qm", "init"]);
        repo.init_aigit();
        let a = repo.connect("a");
        let b = repo.connect("b");
        Self { repo, a, b }
    }
    fn agent(&self) {
        copy_bin(
            &self.repo.aigit,
            self.repo.bin_dir.join(self.repo.aigit.file_name().unwrap()),
        );
        for (package, name) in [
            ("aigit-agent", "aigit-agent"),
            ("aigit-host-codex", "aigit-agent-codex"),
        ] {
            let bin = build_bin(Path::new(card_bin()), package, name);
            copy_bin(&bin, self.repo.bin_dir.join(bin.file_name().unwrap()));
            if name == "aigit-agent-codex" {
                self.repo.config(
                    "aigit-agent.host.codex.path",
                    self.repo
                        .bin_dir
                        .join(bin.file_name().unwrap())
                        .to_str()
                        .unwrap(),
                );
            }
        }
    }
    fn hook(&self, event: &str) -> Value {
        self.hook_for(event, "a")
    }
    fn hook_for(&self, event: &str, session: &str) -> Value {
        let input = json!({"cwd":self.a,"hook_event_name":event,"session_id":session,"prompt":"用户原话","stop_hook_active":false,"last_assistant_message":"最后回复"});
        let output = self.repo.exec(
            self.repo
                .bin_dir
                .join(format!("aigit-agent-codex{}", std::env::consts::EXE_SUFFIX)),
            &self.a,
            &["hook", event],
            &[],
            Some(input.to_string().as_bytes()),
        );
        assert_eq!(output.code, 0, "{output:?}");
        output.json
    }
    fn card(&self, agent: &str, args: &[&str]) -> Value {
        let dir = if agent == "codex/a" { &self.a } else { &self.b };
        let mut command = vec!["card"];
        command.extend(args);
        let result = self
            .repo
            .aigit_raw(dir, &command, &[("AIGIT_AGENT", agent)], None);
        assert_eq!(result.code, 0, "{result:?}");
        result.json
    }
    fn show(&self, id: &Value) -> Value {
        self.repo
            .aigit(&self.b, &["card", "show", id.as_str().unwrap()])["card"]
            .clone()
    }
    fn change(&self, land: bool) {
        self.repo.write(&self.a, "src/a.rs", "a");
        if land {
            self.repo.write(&self.a, "src/b.rs", "b")
        }
        let cmd = if land {
            &["land", "-m", "both"][..]
        } else {
            &["publish"][..]
        };
        let out = self
            .repo
            .aigit_raw(&self.a, cmd, &[("AIGIT_AGENT", "codex/a")], None);
        assert_eq!(out.code, 0, "{out:?}");
    }
}

#[test]
fn write_edit_finish_and_read() {
    let lab = Lab::new();
    let card = lab.card("codex/a", &["new", "--goal", "目标"]);
    assert_eq!(card["turns_available"], false);
    let id = &card["card"]["id"];
    lab.card(
        "codex/a",
        &[
            "edit",
            "--file",
            "src/a.rs",
            "--done-when",
            "通过",
            "--plan",
            "改",
            "--test-change",
            "测试",
        ],
    );
    let done = lab.card("codex/a", &["done", "--result", "结果", "--lesson", "教训"]);
    let show = lab.show(id);
    assert_eq!(show["state"], "closed");
    assert_eq!(show["reason"], "done");
    assert_eq!(show["goal"], "目标");
    assert_eq!(show["files"], json!(["src/a.rs"]));
    assert_eq!(show["tests"], json!(["测试"]));
    assert_eq!(show["result"], "结果");
    assert_eq!(show["lessons"], json!(["教训"]));
    assert_eq!(show["id"], done["card"]["id"]);
    let closed = lab.repo.aigit_raw(
        &lab.a,
        &["card", "edit", id.as_str().unwrap(), "--goal", "再改"],
        &[("AIGIT_AGENT", "codex/a")],
        None,
    );
    assert_eq!(closed.json["error"], "closed");
    let rows = aigit_plugin_kit::log::read(&lab.repo.repo.join(".git"));
    assert!(
        rows.iter().any(|r| r.code.as_deref() == Some("closed")
            && r.level == aigit_plugin_kit::log::Level::Info),
        "{rows:?}"
    );
    let unknown = lab.repo.aigit(&lab.b, &["card", "new", "--goal", "未知"]);
    assert!(unknown["card"]["agent"].is_null());
    lab.repo.aigit(&lab.b, &["card", "drop"]);
    assert_eq!(lab.show(&unknown["card"]["id"])["state"], "closed");
    assert_eq!(lab.show(&unknown["card"]["id"])["reason"], "dropped");
}

#[test]
fn git_dir_reads_and_writes_by_id_without_selecting_a_current_card() {
    let lab = Lab::new();
    let a = lab.card("codex/a", &["new", "--goal", "甲"]);
    let b = lab.card("codex/b", &["new", "--goal", "乙"]);
    let id = b["card"]["id"].as_str().unwrap();
    let git = lab.repo.repo.join(".git");
    let run = |args: &[&str]| {
        lab.repo
            .aigit_raw(&git, args, &[("AIGIT_AGENT", "codex/a")], None)
    };
    for args in [
        &["card", "new", "--goal", "新卡"][..],
        &["card", "edit", "--goal", "改名"],
        &["card", "done", "--result", "完成"],
        &["card", "drop"],
        &["card", "agent-turn-start"],
    ] {
        let out = run(args);
        assert_eq!(out.json["error"], "not_a_worktree", "{out:?}");
    }
    let list = lab.repo.aigit(&git, &["card", "ls"]);
    assert_eq!(list["cards"].as_array().unwrap().len(), 2);
    assert_eq!(
        lab.repo.aigit(&git, &["card", "show", id])["card"],
        b["card"]
    );
    let edit = run(&["card", "edit", id, "--goal", "改名"]);
    assert_eq!(edit.code, 0, "{edit:?}");
    let done = run(&["card", "done", id, "--result", "完成"]);
    assert_eq!(done.code, 0, "{done:?}");
    let shown = lab.show(&b["card"]["id"]);
    assert_eq!(shown["goal"], "改名");
    assert_eq!(shown["agent"], "codex/b");
    assert_eq!(shown["state"], "closed");
    assert_eq!(shown["reason"], "done");
    assert_eq!(lab.show(&a["card"]["id"]), a["card"]);
}

#[test]
fn directory_matches_file_only_for_later_writer() {
    let lab = Lab::new();
    let a = lab.card("codex/a", &["new", "--goal", "甲", "--file", "src/a.rs"]);
    assert_eq!(a["related"], json!([]));
    let b = lab.card("codex/b", &["new", "--goal", "乙", "--file", "src/"]);
    assert_eq!(b["related"][0]["id"], a["card"]["id"]);
    assert_eq!(b["related"][0]["why"], "files");
    assert_eq!(b["related"][0]["file"], "src/a.rs");
    assert_eq!(lab.show(&a["card"]["id"])["state"], "active");
}

#[test]
fn unclaimed_change_uses_original_request() {
    let lab = Lab::new();
    lab.agent();
    lab.hook("UserPromptSubmit");
    lab.change(false);
    let b = lab.card("codex/b", &["new", "--goal", "乙", "--file", "src/"]);
    let auto = &b["related"][0];
    assert_eq!(auto["auto"], true, "{b}");
    assert_eq!(auto["goal"], "用户原话");
    let show = lab.show(&auto["id"]);
    assert_eq!(show["actual"], json!(["src/a.rs"]));
    assert_eq!(show["pending"].as_array().unwrap().len(), 1);
    assert!(
        !lab.repo
            .data_dir()
            .join("card")
            .join(format!("{}.json", auto["id"].as_str().unwrap()))
            .exists()
    );
}

#[test]
fn three_rows_in_priority_order_and_full_query() {
    let lab = Lab::new();
    for (id, path, flag) in [
        ("one", "src/mod/a", "--alters"),
        ("two", "src/mod/b", "--test-change"),
        ("three", "src/mod/x", "--alters"),
        ("four", "other/y", "--alters"),
        ("five", "other/z", "--test-change"),
    ] {
        lab.card(
            &format!("codex/{id}"),
            &["new", "--goal", id, "--file", path, flag, "变化"],
        );
    }
    let b = lab.card("codex/b", &["new", "--goal", "乙", "--file", "src/mod/x"]);
    assert_eq!(b["related"].as_array().unwrap().len(), 3);
    assert_eq!(b["related"][0]["why"], "files");
    assert_eq!(b["related"][1]["why"], "alters");
    assert_eq!(b["related"][2]["why"], "alters");
    assert_eq!(b["more"], 2);
    let list = lab.repo.aigit(
        &lab.b,
        &["card", "ls", "--related", b["card"]["id"].as_str().unwrap()],
    );
    assert_eq!(list["related"].as_array().unwrap().len(), 5);
    assert_eq!(list["more"], 0);
}

#[test]
fn actual_files_and_landing_and_lesson() {
    let lab = Lab::new();
    let a = lab.card("codex/a", &["new", "--goal", "甲", "--file", "src/a.rs"]);
    lab.change(true);
    let show = lab.show(&a["card"]["id"]);
    assert_eq!(show["actual"], json!(["src/a.rs", "src/b.rs"]));
    assert_eq!(show["landed"], json!([lab.repo.main_commit()]));
    assert_eq!(show["pending"], json!([]));
    lab.card(
        "codex/a",
        &["done", "--result", "完成", "--lesson", "别绕路"],
    );
    let b = lab.card("codex/b", &["new", "--goal", "乙", "--file", "src/b.rs"]);
    assert_eq!(b["related"][0]["why"], "lesson");
    assert_eq!(b["related"][0]["text"], "别绕路");
}

#[test]
fn replaced_card_uses_last_reply() {
    let lab = Lab::new();
    lab.agent();
    lab.hook("UserPromptSubmit");
    let a = lab.card("codex/a", &["new", "--goal", "甲"]);
    assert_eq!(a["card"]["agent"], "codex/a");
    lab.hook("Stop");
    lab.card("codex/a", &["new", "--goal", "新任务"]);
    let show = lab.show(&a["card"]["id"]);
    assert_eq!(show["state"], "closed");
    assert_eq!(show["reason"], "replaced");
    assert_eq!(show["result_from"], "reply");
    assert_eq!(show["result"], "最后回复");
    assert_eq!(show["requests"][0]["text"], "用户原话");
}

#[test]
fn all_cards_revision_tracks_turns_card_text_and_recorded_versions() {
    let lab = Lab::new();
    lab.agent();
    lab.hook("UserPromptSubmit");
    let card = lab.card("codex/a", &["new", "--goal", "甲"]);
    let id = card["card"]["id"].as_str().unwrap();
    let list = |revision: Option<&str>| {
        let mut args = vec!["card", "ls", "--all"];
        if let Some(revision) = revision {
            args.extend(["--if-revision", revision]);
        }
        lab.repo.aigit(&lab.a, &args)
    };
    let first = list(None);
    let revision = first["revision"].as_str().unwrap();
    // 相同版本应从文件标记和开放改动确认，连本地完整索引也不重读重建。
    let index = lab.repo.data_dir().join("card/cache/changes");
    assert!(index.is_file());
    fs::remove_file(&index).unwrap();
    let same = list(Some(revision));
    assert!(!index.exists(), "未变的列表重建了整个改动索引");
    assert_eq!(same["unchanged"], true, "{same}");
    assert!(same.get("cards").is_none(), "{same}");

    lab.hook("Stop");
    let with_reply = list(Some(revision));
    assert_ne!(with_reply["revision"], revision);
    assert_eq!(with_reply["cards"][0]["result"], "最后回复", "{with_reply}");
    let summary = lab.repo.aigit(
        &lab.a,
        &[
            "card",
            "ls",
            "--all",
            "--summary",
            "--if-revision",
            with_reply["revision"].as_str().unwrap(),
        ],
    );
    let mut expected = with_reply["cards"][0].clone();
    for key in ["requests", "reply", "turns_available"] {
        expected.as_object_mut().unwrap().remove(key);
    }
    assert_eq!(summary["cards"][0], expected);
    assert!(index.is_file(), "有变化时应能按需重建缺失索引");

    lab.card("codex/a", &["edit", id, "--goal", "甲更新"]);
    let edited = list(with_reply["revision"].as_str());
    assert_eq!(edited["cards"][0]["goal"], "甲更新", "{edited}");

    lab.change(false);
    let recorded = list(edited["revision"].as_str());
    assert_eq!(
        recorded["cards"][0]["actual"],
        json!(["src/a.rs"]),
        "{recorded}"
    );
    assert_eq!(recorded["cards"], list(None)["cards"]);
    lab.change(true);
    let landed = list(recorded["revision"].as_str());
    assert_eq!(
        landed["cards"][0]["landed"],
        json!([lab.repo.main_commit()])
    );
    assert_eq!(landed["cards"][0]["pending"], json!([]));
    assert_eq!(landed["cards"], list(None)["cards"]);
}

#[test]
fn landing_after_the_result_still_belongs_to_the_card() {
    let lab = Lab::new();
    lab.agent();
    lab.hook("UserPromptSubmit");
    let a = lab.card("codex/a", &["new", "--goal", "甲"]);
    let done = lab.card("codex/a", &["done", "--result", "好了"]);
    let end = done["card"]["end"].as_i64().unwrap();
    lab.hook("Stop");
    wait_for("过了写结果的那一秒", || now() > end + 1);
    lab.change(true);
    let show = lab.show(&a["card"]["id"]);
    assert_eq!(show["landed"], json!([lab.repo.main_commit()]), "{show}");

    // 下一次请求里的改动不算。
    let landed = now();
    wait_for("下一秒的请求", || now() > landed);
    lab.hook("UserPromptSubmit");
    lab.repo.write(&lab.a, "src/later.rs", "x");
    let out = lab.repo.aigit_raw(
        &lab.a,
        &["land", "-m", "later"],
        &[("AIGIT_AGENT", "codex/a")],
        None,
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(lab.show(&a["card"]["id"])["actual_total"], 2);
}

#[test]
fn opening_has_one_new_overlap() {
    let lab = Lab::new();
    lab.agent();
    lab.repo.aigit(&lab.a, &["card", "install"]);
    let first = lab.hook("UserPromptSubmit");
    assert!(first.to_string().contains("aigit card new"), "{first}");
    let a = lab.card("codex/a", &["new", "--goal", "甲", "--file", "src/"]);
    let start = a["card"]["start"].as_i64().unwrap();
    wait_for("下一秒的新卡", || now() > start);
    for id in ["b", "c"] {
        lab.card(
            &format!("codex/{id}"),
            &["new", "--goal", id, "--file", "src/a.rs"],
        );
    }
    lab.card("codex/d", &["new", "--goal", "约定", "--alters", "变化"]);
    let second = lab.hook("UserPromptSubmit");
    let text = second["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(text.contains("aigit card done"), "{text}");
    assert_eq!(text.matches("src/a.rs").count(), 1);
    assert!(!text.contains("约定"));
}

#[test]
fn concurrent_writes_and_bad_files() {
    let lab = Lab::new();
    std::thread::scope(|s| {
        s.spawn(|| lab.card("codex/a", &["new", "--goal", "甲"]));
        s.spawn(|| lab.card("codex/b", &["new", "--goal", "乙"]));
    });
    let root = lab.repo.data_dir().join("card");
    fs::write(root.join("aaaaaaaa.json"), "{").unwrap();
    let path = root.join("bbbbbbbb.json");
    let old = r#"{"format":1,"state":"open","id":"bbbbbbbb"}"#;
    fs::write(&path, old).unwrap();
    let refused = lab
        .repo
        .aigit_raw(&lab.a, &["card", "drop", "bbbbbbbb"], &[], None);
    assert_eq!(refused.json["error"], "format");
    assert_eq!(fs::read_to_string(path).unwrap(), old);
    let list = lab.repo.aigit(&lab.a, &["card", "ls"]);
    assert_eq!(list["cards"].as_array().unwrap().len(), 2);
    assert_eq!(list["errors"].as_array().unwrap().len(), 2);
    assert!(list["errors"].to_string().contains("aaaaaaaa.json"));
    assert!(list["errors"].to_string().contains("bbbbbbbb.json"));
    lab.card("codex/a", &["done", "--result", "完成"]);
    assert_eq!(fs::read_to_string(root.join("aaaaaaaa.json")).unwrap(), "{");
}

#[test]
fn registration_is_repeatable_and_keeps_cards() {
    let lab = Lab::new();
    let a = lab.card("codex/a", &["new", "--goal", "甲"]);
    for (cmd, on) in [("install", true), ("uninstall", false)] {
        for changed in [true, false] {
            let output = lab.repo.aigit(&lab.a, &["card", cmd]);
            assert_eq!(output["changed"], changed, "{output}");
            let status = lab.repo.aigit(&lab.a, &["card", "status"]);
            assert_eq!(status["installed"], on, "{status}");
            for (key, value) in [
                ("aigit-multi.fact.card", "v1:both"),
                ("aigit-multi.factRefresh.card", "60"),
            ] {
                let config = lab.repo.git_try(&lab.a, &["config", "--get", key]);
                assert_eq!(config.code == 0, on, "{key} {config:?}");
                if on {
                    assert_eq!(config.out.trim(), value)
                }
            }
            assert_eq!(status["open"], 1);
            assert_eq!(status["alarms"], json!([]));
        }
    }
    assert_eq!(lab.show(&a["card"]["id"])["goal"], "甲");
}

#[test]
fn lost_request_stops_when_the_next_one_starts() {
    let lab = Lab::new();
    let at = now();
    let turns = json!({"ok":true,"turns":[
        {"agent":"codex","session":"a","dir":lab.a,"state":"lost","start":at-100,"last_seen":at,"end":null,"text":"旧请求"},
        {"agent":"codex","session":"a","dir":lab.a,"state":"failed","start":at-80,"end":null,"text":"中断"},
        {"agent":"codex","session":"a","dir":lab.a,"state":"running","start":at-10,"end":null,"text":"当前请求"}
    ]});
    lab.repo.write_exec(
        lab.repo.bin_dir.join("aigit-agent"),
        &format!("#!/bin/sh\necho '{turns}'\n"),
    );
    let card = lab.card("codex/a", &["new", "--goal", "新任务"]);
    let shown = lab.show(&card["card"]["id"]);
    assert_eq!(shown["requests"].as_array().unwrap().len(), 1);
    assert_eq!(shown["requests"][0]["text"], "当前请求");
}

#[test]
fn native_identity_owns_card_and_matches_hook_recording() {
    let lab = Lab::new();
    lab.agent();
    lab.hook_for("UserPromptSubmit", SESSION);
    let run = |args: &[&str], env: &[(&str, &str)]| {
        let result = lab.repo.aigit_raw(&lab.a, args, env, None);
        assert_eq!(result.code, 0, "{result:?}");
        result.json
    };
    let whoami = &["agent", "whoami", "--json"];
    let machine_only = run(whoami, &[]);
    assert_eq!(machine_only["source"], "machine");
    assert!(machine_only["agent"].is_null(), "{machine_only}");
    let manual = run(&["card", "new", "--goal", "终端任务"], &[]);
    assert!(manual["card"]["agent"].is_null(), "{manual}");
    run(&["card", "done", "--result", "终端完成"], &[]);

    let env = [("CODEX_THREAD_ID", SESSION), ("AIGIT_AGENT", "")];
    let native = run(whoami, &env);
    let agent = format!("codex/{SESSION}");
    assert_eq!(native["agent"], agent);
    assert_eq!(native["host"], "codex");
    assert_eq!(native["session"], SESSION);
    assert_eq!(native["source"], "host");
    let provided = run(
        whoami,
        &[
            ("CODEX_THREAD_ID", SESSION),
            ("AIGIT_AGENT", "claude/given"),
        ],
    );
    assert_eq!(provided["agent"], "claude/given");
    assert_eq!(provided["source"], "env");
    let card = run(&["card", "new", "--goal", "Codex 任务"], &env);
    assert_eq!(card["card"]["agent"], agent);
    // 同一个目录里后来又从终端开了一张没主人的，会话的改动仍归它自己的卡。
    let later = run(&["card", "new", "--goal", "终端又一件"], &[]);

    lab.repo.write(&lab.a, "native.txt", "from Codex");
    lab.hook_for("Stop", SESSION);
    // Observe the actual version made by the hook, including versions already landed.
    let changes = run(&["ls", "--all", "--json"], &[]);
    let change = changes["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|change| change["who"]["agent"] == agent)
        .expect("hook recorded the version under the native identity");
    let shown = run(&["show", change["id"].as_str().unwrap(), "--json"], &[]);
    assert_eq!(shown["all_versions"][0]["who"]["agent"], agent);
    assert_eq!(
        lab.show(&card["card"]["id"])["actual"],
        json!(["native.txt"])
    );
    assert_eq!(lab.show(&later["card"]["id"])["actual"], json!([]));
    let done = run(&["card", "done", "--result", "Codex 完成"], &env);
    assert_eq!(done["card"]["id"], card["card"]["id"]);
}

#[cfg(unix)]
fn path_text(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[cfg(unix)]
#[test]
fn directory_attribution_requires_host_evidence_and_one_running_session() {
    let lab = Lab::new();
    lab.agent();
    lab.hook_for("UserPromptSubmit", SESSION);

    let probe = lab.repo.bin_dir.join("current-session-probe");
    lab.repo.write_exec(
        &probe,
        r#"#!/bin/sh
test "$1" = current-session || exit 1
if test "$TEST_IN_CODEX" = 1; then
    echo '{"version":1,"id":"codex","current_session":null,"in_agent":true}'
fi
"#,
    );
    let key = "aigit-agent.host.codex.path";
    let register = || lab.repo.config(key, probe.to_str().unwrap());
    let whoami = |env: &[(&str, &str)]| {
        let result = lab
            .repo
            .aigit_raw(&lab.a, &["agent", "whoami", "--json"], env, None);
        assert_eq!(result.code, 0, "{result:?}");
        result.json
    };
    register();
    assert!(whoami(&[])["agent"].is_null());
    let env = [("TEST_IN_CODEX", "1")];
    let identified = whoami(&env);
    assert_eq!(identified["source"], "directory", "{identified}");
    assert_eq!(identified["session"], SESSION);

    let turns = lab.repo.data_dir().join("agent").join("turns");
    fs::create_dir_all(&turns).unwrap();
    let second = json!({
        "kind": "start",
        "at": 1,
        "agent": "codex",
        "session": "019c0000-0000-7000-8000-000000000002",
        "dir": path_text(&lab.a),
        "text": null,
        "text_cut": false,
    });
    fs::write(
        turns.join("another-session.jsonl"),
        format!("{second}{}", char::from(10)),
    )
    .unwrap();
    let ambiguous = whoami(&env);
    assert_eq!(ambiguous["source"], "machine");
    assert!(ambiguous["agent"].is_null(), "{ambiguous}");
    let ambiguous = whoami(&env);
    assert_eq!(ambiguous["source"], "machine");
    assert!(ambiguous["agent"].is_null(), "{ambiguous}");
}

#[test]
fn write_without_card_auto_creates_persisted_card_before_edit_and_after_shell() {
    let lab = Lab::new();
    lab.agent();
    lab.repo.aigit(&lab.a, &["card", "install"]);
    let st = lab.repo.aigit(&lab.a, &["card", "status"]);
    assert_eq!(st["installed"], true, "{st}");

    // 1. 没手动开卡时，Edit 的 PreToolUse 自动建卡并落盘，随后再改文件复用同一张卡。
    lab.hook_for("UserPromptSubmit", "auto-s1");
    let f1 = lab.a.join("src/a.rs");
    let pre = json!({
        "cwd": lab.a,
        "hook_event_name": "PreToolUse",
        "session_id": "auto-s1",
        "tool_name": "Edit",
        "tool_use_id": "u1",
        "tool_input": {"file_path": f1}
    });
    let out = lab.repo.exec(
        lab.repo
            .bin_dir
            .join(format!("aigit-agent-codex{}", std::env::consts::EXE_SUFFIX)),
        &lab.a,
        &["hook", "PreToolUse"],
        &[],
        Some(pre.to_string().as_bytes()),
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert!(
        out.out.contains("已自动开任务卡"),
        "写前应自动开卡并告知：{out:?}"
    );

    let list = lab.repo.aigit(&lab.a, &["card", "ls", "--all"]);
    let cards = list["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 1, "{list}");
    let card = &cards[0];
    let id = card["id"].as_str().unwrap().to_owned();
    assert_eq!(card["auto"], true);
    assert_eq!(card["state"], "active");
    assert_eq!(card["goal"], "用户原话");
    assert_eq!(card["files"], json!(["src/a.rs"]));
    assert!(
        lab.repo
            .data_dir()
            .join("card")
            .join(format!("{id}.json"))
            .exists(),
        "自动建的卡应落盘"
    );

    // 已有开着的卡，第二次写文件不再重复建卡也不重复说话。
    let f2 = lab.a.join("src/b.rs");
    let pre2 = json!({
        "cwd": lab.a,
        "hook_event_name": "PreToolUse",
        "session_id": "auto-s1",
        "tool_name": "Edit",
        "tool_use_id": "u2",
        "tool_input": {"file_path": f2}
    });
    let out2 = lab.repo.exec(
        lab.repo
            .bin_dir
            .join(format!("aigit-agent-codex{}", std::env::consts::EXE_SUFFIX)),
        &lab.a,
        &["hook", "PreToolUse"],
        &[],
        Some(pre2.to_string().as_bytes()),
    );
    assert_eq!(out2.code, 0, "{out2:?}");
    assert!(!out2.out.contains("已自动开任务卡"), "{out2:?}");
    assert_eq!(
        lab.repo.aigit(&lab.a, &["card", "ls", "--all"])["cards"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 可以用 edit 补充目标（升级为手写卡）并用 done 结束。
    let edited = lab.repo.aigit_raw(
        &lab.a,
        &["card", "edit", "--goal", "补充后的目标"],
        &[("AIGIT_AGENT", "codex/auto-s1")],
        None,
    );
    assert_eq!(edited.code, 0, "{edited:?}");
    assert_eq!(edited.json["card"]["auto"], false);
    assert_eq!(edited.json["card"]["goal"], "补充后的目标");
    let done = lab.repo.aigit_raw(
        &lab.a,
        &["card", "done", "--result", "改完了"],
        &[("AIGIT_AGENT", "codex/auto-s1")],
        None,
    );
    assert_eq!(done.code, 0, "{done:?}");
    assert_eq!(done.json["card"]["state"], "closed");
    assert_eq!(done.json["card"]["reason"], "done");

    // 2. 通过 shell 工具改文件（无 PreToolUse 写路径）时，PostToolUse 自动兜底建卡。
    lab.repo.write(&lab.b, "src/c.rs", "shell\n");
    let post = json!({
        "cwd": lab.b,
        "hook_event_name": "PostToolUse",
        "session_id": "auto-s2",
        "tool_name": "Bash",
        "tool_use_id": "u3",
        "tool_input": {"command": "echo shell > src/c.rs"}
    });
    let out3 = lab.repo.exec(
        lab.repo
            .bin_dir
            .join(format!("aigit-agent-codex{}", std::env::consts::EXE_SUFFIX)),
        &lab.b,
        &["hook", "PostToolUse"],
        &[],
        Some(post.to_string().as_bytes()),
    );
    assert_eq!(out3.code, 0, "{out3:?}");
    let all = lab.repo.aigit(&lab.b, &["card", "ls", "--all"])["cards"]
        .as_array()
        .unwrap()
        .clone();
    let shell_card = all
        .iter()
        .find(|c| c["agent"] == "codex/auto-s2")
        .unwrap_or_else(|| panic!("应为 shell 改动自动建卡：{all:?}"));
    assert_eq!(shell_card["auto"], true);
    assert_eq!(shell_card["goal"], "修改 src/c.rs");
}

#[test]
fn paused_work_resumes_and_only_done_releases_dependents() {
    let lab = Lab::new();
    let a = lab.card("codex/a", &["new", "--goal", "前置"]);
    let id = a["card"]["id"].as_str().unwrap();
    let b = lab.card("codex/b", &["new", "--goal", "后续"]);
    let bid = &b["card"]["id"];
    let waiting = lab.card("codex/b", &["edit", "--after", id]);
    assert_eq!(waiting["card"]["state"], "waiting");
    assert_eq!(waiting["card"]["waiting_for"], json!([id]));
    let blocked = lab.card("codex/a", &["stop", "--blocked", "缺决定"]);
    assert_eq!(blocked["card"]["state"], "paused");
    assert_eq!(blocked["card"]["reason"], "blocked");
    assert_eq!(blocked["card"]["result"], "缺决定");
    assert_eq!(lab.show(bid)["state"], "waiting");
    let resumed = lab.card("codex/a", &["continue", id]);
    assert_eq!(resumed["card"]["state"], "active");
    assert!(resumed["card"]["reason"].is_null());
    lab.card("codex/a", &["done", "--result", "完成"]);
    assert_eq!(lab.show(bid)["state"], "active");
    let closed = lab
        .repo
        .aigit_raw(&lab.a, &["card", "continue", id], &[], None);
    assert_eq!(closed.json["error"], "closed");
}

#[test]
fn dropped_or_replaced_prerequisite_pauses_instead_of_starting() {
    let lab = Lab::new();
    for action in [&["drop"][..], &["new", "--goal", "替代"]] {
        let a = lab.card("codex/a", &["new", "--goal", "前置"]);
        let id = a["card"]["id"].as_str().unwrap();
        let b = lab.card("codex/b", &["new", "--goal", "后续", "--after", id]);
        lab.card("codex/a", action);
        let card = lab.show(&b["card"]["id"]);
        assert_eq!(card["state"], "paused");
        assert_eq!(card["reason"], "blocked");
        assert!(card["result"].as_str().unwrap().contains(id));
    }
}

#[test]
fn a_manual_result_waits_for_the_recorded_change_to_land() {
    let lab = Lab::new();
    let a = lab.card("codex/a", &["new", "--goal", "前置"]);
    let id = a["card"]["id"].as_str().unwrap();
    let b = lab.card("codex/b", &["new", "--goal", "后续", "--after", id]);
    lab.change(false);
    let done = lab.card("codex/a", &["done", "--result", "改好了"]);
    assert_eq!(done["card"]["state"], "active");
    assert_eq!(done["card"]["result"], "改好了");
    assert_eq!(lab.show(&b["card"]["id"])["state"], "waiting");
    lab.change(true);
    lab.card("codex/a", &["_tick"]);
    assert_eq!(lab.show(&a["card"]["id"])["reason"], "done");
    assert_eq!(lab.show(&b["card"]["id"])["state"], "active");
}

#[path = "cards/landings.rs"]
mod landings;
