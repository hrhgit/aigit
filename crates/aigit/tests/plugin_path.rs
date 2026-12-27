//! `aigit.pluginPath` lookup order, missing-plugin hints, ignored bad entries
//! reported once in `aigit status`, and kicked queue runners without the dir on `PATH`.

use crate::common;
use crate::common::Lab;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

fn write_demo_plugin(dir: &Path, name: &str, tag: &str, log: &Path) {
    fs::create_dir_all(dir).unwrap();
    let script = format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
           pre-land) cat >/dev/null; echo \"pre-land:{tag}\" >> '{log}'; echo '{{\"decision\":\"allow\"}}' ;;\n\
           on-event) cat >/dev/null; echo \"on-event:{tag}\" >> '{log}' ;;\n\
           status) echo '{{\"ok\":true,\"alarms\":[{{\"kind\":\"k\",\"text\":\"{tag}\",\"since\":1}}]}}' ;;\n\
           *) echo \"cmd:{tag}:$*\" ;;\n\
         esac\n",
        log = log.display(),
    );
    common::write_exec(&dir.join(format!("aigit-{name}")), &script);
}

#[test]
fn plugin_path_precedes_path_and_respects_order_across_all_points() {
    let lab = quiet_lab("plugin-path-order");
    let repo = lab.repo();
    let dir = lab.connect("a");
    let log = lab.root.join("calls.log");

    let d1 = lab.root.join("p1");
    let d2 = lab.root.join("p2");
    let path_bin = lab.root.join("bin");
    write_demo_plugin(&d1, "demo", "from-d1", &log);
    write_demo_plugin(&d2, "demo", "from-d2", &log);
    write_demo_plugin(&path_bin, "demo", "from-path", &log);
    write_demo_plugin(&d2, "onlypath", "only-d2", &log);

    lab.git(
        &repo,
        &["config", "--add", "aigit.pluginPath", d1.to_str().unwrap()],
    );
    lab.git(
        &repo,
        &["config", "--add", "aigit.pluginPath", d2.to_str().unwrap()],
    );
    for key in ["aigit.preLand", "aigit.onEvent", "aigit.status"] {
        lab.name_plugin(key, "demo");
    }

    // 1. First entry in `aigit.pluginPath` beats second entry and `PATH` everywhere.
    assert_eq!(lab.text(&repo, &["demo", "hi"]).trim(), "cmd:from-d1:hi");
    let st = lab.ok(&dir, &["status"]);
    assert_eq!(st["plugins"][0]["alarms"][0]["text"], "from-d1", "{st}");
    assert_eq!(st["plugin_path_warnings"], json!([]), "{st}");

    let listed = lab.ok(&repo, &["plugin", "ls"]);
    for row in listed["plugins"].as_array().unwrap() {
        assert_eq!(
            row["path"],
            d1.join("aigit-demo").to_str().unwrap(),
            "{listed}"
        );
    }

    lab.set_line(&dir, "f.txt", 2, "two");
    lab.ok(&dir, &["land", "--no-wait"]);
    lab.ok(&repo, &["queue", "run"]);
    lab.ok(&repo, &["plugin", "run"]);
    let calls = fs::read_to_string(&log).unwrap();
    assert!(calls.contains("pre-land:from-d1"), "{calls}");
    assert!(calls.contains("on-event:from-d1"), "{calls}");

    // 2. Removing from `d1` falls through to `d2` (still before `PATH`).
    fs::remove_file(d1.join("aigit-demo")).unwrap();
    assert_eq!(lab.text(&repo, &["demo", "two"]).trim(), "cmd:from-d2:two");
    let st2 = lab.ok(&dir, &["status"]);
    assert_eq!(st2["plugins"][0]["alarms"][0]["text"], "from-d2", "{st2}");

    // 3. Removing from `d2` falls through to `PATH`.
    fs::remove_file(d2.join("aigit-demo")).unwrap();
    assert_eq!(
        lab.text(&repo, &["demo", "three"]).trim(),
        "cmd:from-path:three"
    );

    // 4. `aigit plugin add` also searches `aigit.pluginPath` before `PATH`.
    let added = lab.ok(&repo, &["plugin", "add", "onlypath", "--status"]);
    assert_eq!(
        added["program"],
        d2.join("aigit-onlypath").to_str().unwrap(),
        "{added}"
    );

    // 5. External command outside any git repo still honors global `aigit.pluginPath`.
    let outside = lab.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let global_cfg = lab.root.join("gitconfig");
    let cur = fs::read_to_string(&global_cfg).unwrap();
    fs::write(
        &global_cfg,
        format!("{cur}\n[aigit]\n\tpluginPath = {}\n", d2.display()),
    )
    .unwrap();
    assert_eq!(
        lab.text(&outside, &["onlypath", "global"]).trim(),
        "cmd:only-d2:global"
    );
}

#[test]
fn missing_plugin_errors_suggest_plugin_path() {
    let lab = quiet_lab("plugin-path-missing-hint");
    let repo = lab.repo();
    let dir = lab.connect("a");

    // Unknown non-plugin command (`aigit log`) points to `aigit --help` and related commands without `aigit.pluginPath`.
    let log_cmd = lab.run(&repo, &["log"], &[], None);
    assert_ne!(log_cmd.code, 0, "{}", log_cmd.out);
    assert_eq!(log_cmd.json["error"], "plugin_not_found", "{}", log_cmd.out);
    let log_msg = log_cmd.json["message"].as_str().unwrap();
    assert!(
        log_msg.contains("不是 aigit 的命令，见 aigit --help")
            && log_msg.contains("git log")
            && !log_msg.contains("aigit.pluginPath"),
        "{log_msg}"
    );

    // External missing plugin-like command suggests `git config --add aigit.pluginPath <目录>`.
    let ext = lab.run(&repo, &["nope", "status"], &[], None);
    assert_ne!(ext.code, 0, "{}", ext.out);
    assert_eq!(ext.json["error"], "plugin_not_found", "{}", ext.out);
    let ext_msg = ext.json["message"].as_str().unwrap();
    assert!(
        ext_msg.contains("没有找到程序 aigit-nope")
            && ext_msg.contains("git config --add aigit.pluginPath <目录>"),
        "{ext_msg}"
    );

    // Missing registered plugin mentions `git config --add aigit.pluginPath` at pre-land, on-event, status, plugin ls.
    lab.ok(
        &repo,
        &[
            "plugin",
            "add",
            "ghost",
            "--pre-land",
            "--on-event",
            "--status",
        ],
    );
    let listed = lab.ok(&repo, &["plugin", "ls"]);
    for row in listed["plugins"].as_array().unwrap() {
        let problem = row["problem"].as_str().unwrap();
        assert!(
            problem.contains("没有找到程序 aigit-ghost")
                && problem.contains("git config --add aigit.pluginPath <目录>"),
            "{listed}"
        );
    }
    let st_ghost = lab.ok(&dir, &["status"]);
    assert!(
        st_ghost["plugins"][0]["error"]
            .as_str()
            .unwrap()
            .contains("git config --add aigit.pluginPath <目录>"),
        "{st_ghost}"
    );
}

#[test]
fn bad_plugin_path_entries_are_ignored_and_warned_once_in_status() {
    let lab = quiet_lab("plugin-path-warnings");
    let repo = lab.repo();
    let dir = lab.connect("a");
    let log = lab.root.join("ok.log");

    // Put a trap executable inside a relative dir under `dir` to prove relative entries are ignored.
    let rel_trap_dir = dir.join("rel-plugins");
    write_demo_plugin(&rel_trap_dir, "trap", "should-not-run", &log);
    let valid_dir = lab.root.join("valid-plugins");
    write_demo_plugin(&valid_dir, "good1", "g1", &log);
    write_demo_plugin(&valid_dir, "good2", "g2", &log);
    let missing_dir = lab.root.join("no-such-plugin-dir");

    for entry in [
        "./rel-plugins",
        "./rel-plugins",
        missing_dir.to_str().unwrap(),
        valid_dir.to_str().unwrap(),
    ] {
        lab.git(&repo, &["config", "--add", "aigit.pluginPath", entry]);
    }

    // Relative entry is ignored (never runs `dir/rel-plugins/aigit-trap`), valid entry still works.
    let trap = lab.run(&dir, &["trap"], &[], None);
    assert_eq!(trap.json["error"], "plugin_not_found", "{}", trap.out);
    assert_eq!(lab.text(&dir, &["good1", "ok"]).trim(), "cmd:g1:ok");

    // Register two status plugins: bad entries are warned ONCE (not once per plugin), no failure.
    lab.name_plugin("aigit.status", "good1");
    lab.name_plugin("aigit.status", "good2");
    let st = lab.ok(&dir, &["status"]);
    assert_eq!(st["plugins"].as_array().unwrap().len(), 2, "{st}");
    assert_eq!(st["plugins"][0]["ok"], true, "{st}");
    assert_eq!(st["plugins"][1]["ok"], true, "{st}");
    let warnings = st["plugin_path_warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 2, "{st}");
    assert_eq!(warnings[0]["path"], "./rel-plugins", "{st}");
    assert_eq!(warnings[0]["reason"], "relative", "{st}");
    assert_eq!(warnings[1]["path"], missing_dir.to_str().unwrap(), "{st}");
    assert_eq!(warnings[1]["reason"], "not_dir", "{st}");

    let text = lab.text(&dir, &["status"]);
    assert_eq!(
        text.matches("./rel-plugins").count(),
        1,
        "relative warning must appear once:\n{text}"
    );
    assert_eq!(
        text.matches(missing_dir.to_str().unwrap()).count(),
        1,
        "missing dir warning must appear once:\n{text}"
    );

    // Even with zero registered plugins, `aigit status` still surfaces the warnings once.
    lab.git(&repo, &["config", "--unset-all", "aigit.status"]);
    let st_empty = lab.ok(&dir, &["status"]);
    assert_eq!(st_empty["plugins"], json!([]), "{st_empty}");
    assert_eq!(
        st_empty["plugin_path_warnings"].as_array().unwrap().len(),
        2,
        "{st_empty}"
    );
    let text_empty = lab.text(&dir, &["status"]);
    assert_eq!(
        text_empty.matches("./rel-plugins").count(),
        1,
        "{text_empty}"
    );

    // `--no-plugins` skips plugin path warnings too.
    let st_skip = lab.ok(&dir, &["status", "--no-plugins"]);
    assert_eq!(st_skip["plugin_path_warnings"], json!([]), "{st_skip}");
}

#[test]
fn runner_kicked_by_ordinary_command_without_plugin_in_path_uses_plugin_path() {
    let lab = Lab::new("plugin-path-kick");
    let repo = lab.repo();
    let dir = lab.connect("a");

    let extra_gate = lab.root.join("extra-gate");
    let ran_flag = lab.root.join("gate-ran.txt");
    fs::create_dir_all(&extra_gate).unwrap();
    common::write_exec(
        &extra_gate.join("aigit-gate"),
        &format!(
            "#!/bin/sh\ncase \"$1\" in\npre-land) cat >/dev/null; echo ok > '{}'; echo '{{\"decision\":\"allow\"}}' ;;\n*) cat >/dev/null ;;\nesac\n",
            ran_flag.display()
        ),
    );
    lab.ok(&repo, &["plugin", "add", "gate", "--pre-land"]);
    lab.git(
        &repo,
        &[
            "config",
            "--add",
            "aigit.pluginPath",
            extra_gate.to_str().unwrap(),
        ],
    );

    lab.set_line(&dir, "f.txt", 2, "from a");
    let enq = lab.run(
        &dir,
        &["land", "--no-wait"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(enq.code, 0, "{}", enq.out);
    let entry_id = enq.json["entry"]["entry"].as_i64().unwrap();
    assert!(!ran_flag.exists(), "queued with AIGIT_NO_RUNNER");

    // An ordinary `aigit ls` whose PATH does NOT include `extra_gate` kicks the runner.
    let kicked = lab.ok(&repo, &["ls"]);
    assert!(kicked["changes"].is_array(), "{kicked}");

    let ask = json!({"protocol": 2, "op": "queue", "entry": entry_id}).to_string();
    let final_entry: Value = lab.wait_until_ok("entry to settle via kicked runner", || {
        let r = lab.run(&repo, &["request"], &[("AIGIT_NO_RUNNER", "1")], Some(&ask));
        let entry = r.json["entries"][0].clone();
        let st = entry["state"].as_str().unwrap_or("");
        if st == "queued" {
            Err(format!("state={st} {}", r.json))
        } else {
            Ok(entry)
        }
    });
    assert_eq!(final_entry["state"], "landed", "{final_entry}");
    assert!(ran_flag.exists(), "aigit-gate must have run");
}
