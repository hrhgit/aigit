//! 仓库定装哪些插件、共享什么，以及各机采用到哪。

use crate::common::{Env, setup_bin};
use crate::multi::{MultiGuard, init_bare_remote};
use crate::settings::{
    NOT_LINKED, arrives, installed, local, row, set, settings, settings_bin, values,
};
use aigit_test_kit::build_bin;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

fn plugin(name: &str, on: bool) -> String {
    format!("[aigit-setup \"{name}\"]\n\tenabled = {on}\n")
}

fn registered(env: &Env, name: &str) -> bool {
    let status = local(env, "aigit.status");
    status.lines().any(|line| line == name)
}

fn effective(env: &Env, key: &str) -> String {
    let said = env.repo.git_try(&env.repo.repo, &["config", key]);
    said.out.trim().into()
}

fn kinds(env: &Env) -> Vec<String> {
    let status = env.setup(&["status"]);
    let alarms = status.json["alarms"].as_array().unwrap();
    let kinds = alarms.iter().filter_map(|a| a["kind"].as_str());
    kinds.map(str::to_string).collect()
}

/// 关掉只撤登记，插件的数据和设置都留着；再打开就回来。
#[test]
fn a_plugin_is_switched_for_the_whole_repository() {
    let env = installed("plugins-switch", Some("[aigit-bigfile]\n\tdays = 3\n"), &[]);
    assert!(registered(&env, "crosscheck"));
    let data = env.repo.data_dir().join("crosscheck/kept");
    env.repo
        .write(&env.repo.repo, ".git/aigit/crosscheck/kept", "x");
    let off = set(&env, &["off", "crosscheck"]);
    assert_eq!(off["key"], "aigit-setup.crosscheck.enabled", "{off}");
    assert!(!registered(&env, "crosscheck"));
    assert!(registered(&env, "bigfile") && data.is_file());
    assert_eq!(
        env.setup(&["--check"]).json["plugins"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    set(&env, &["on", "crosscheck"]);
    assert!(registered(&env, "crosscheck"));

    // 别的机器关的、开的，这里跟着变。
    arrives(&env, Some(&plugin("bigfile", false)));
    assert!(!registered(&env, "bigfile"));
    // 不归 setup 装的没有这个开关。
    let frozen = settings(&env, &["on", "readfs"]);
    assert_eq!(frozen.json["error"], "unknown_setting", "{}", frozen.out);
}

/// 缺一个程序不影响别的设置；程序装上后自动登记。
#[test]
fn a_missing_program_is_reported_and_registered_once_it_is_there() {
    let env = installed(
        "plugins-missing",
        Some("[aigit-bigfile]\n\tdays = 3\n"),
        &[],
    );
    let others = NOT_LINKED.iter().filter(|p| **p != "issue");
    let off: String = others.map(|p| plugin(p, false)).collect();
    arrives(&env, Some(&off));
    assert_eq!(kinds(&env), ["program_missing"]);
    assert_eq!(values(&env, "aigit-bigfile.days"), json!([]));
    let checked = env.setup(&["--check"]);
    assert_eq!(checked.json["ok"], false, "{}", checked.out);

    let bin = build_bin(Path::new(setup_bin()), "aigit-issue", "aigit-issue");
    env.repo.link_bin(bin, "aigit-issue");
    assert_eq!(env.setup(&["_tick"]).code, 0);
    assert_eq!(local(&env, "aigit.status").matches("issue").count(), 1);
    assert_eq!(kinds(&env), [] as [&str; 0]);
    let checked = env.setup(&["--check"]);
    assert_eq!(checked.code, 0, "{} {}", checked.out, checked.err);
}

/// 做好的功能默认打开。要默认关，先把开关和原因写进这里。
#[test]
fn every_switch_is_on_by_default_unless_listed_here() {
    let off = [
        // 靠已冻结的 aigit-readfs 记读集，没有它就退回全跑。
        "aigit-test.autoBlocks",
        // 换一种继承环境的办法，会让靠自定变量编译的仓库编不过，不是多出来的功能。
        "aigit-test.isolateFastCargo",
        // 只对配了全仓快检的块有意义，由写测试块的人选。
        "aigit-test.block.*.useGlobalFast",
    ];
    let env = installed("plugins-default-on", None, &[]);
    env.link_all_plugins();
    env.link_multi();
    for name in ["aigit-board", "aigit-message"] {
        env.repo
            .link_bin(build_bin(Path::new(setup_bin()), name, name), name);
    }
    let mut seen = Vec::new();
    for plugin in [
        "test",
        "agent",
        "issue",
        "sample",
        "delivery",
        "crosscheck",
        "multi",
        "board",
        "message",
        "daemon",
        "park",
        "web",
    ] {
        let program = env.repo.bin_dir.join(format!("aigit-{plugin}"));
        let said = env
            .repo
            .exec(&program, &env.repo.repo, &["settings", "--json"], &[], None);
        for setting in said.json["settings"].as_array().unwrap() {
            if setting["type"] == "switch" && setting["default"] != "true" {
                seen.push(setting["key"].as_str().unwrap().to_owned());
            }
        }
    }
    seen.sort();
    let mut off = off.to_vec();
    off.sort();
    assert_eq!(seen, off);
}

/// 共享什么、合并用不用自家的驱动，都由仓库定，本机写的不算。
#[test]
fn sharing_and_the_merge_driver_follow_the_repository() {
    let env = installed("plugins-shared", None, &[("aigit-multi.fact.board", "off")]);
    env.link_all_plugins();
    for name in ["aigit-board", "aigit-message", "aigit-versions"] {
        env.repo
            .link_bin(build_bin(Path::new(setup_bin()), name, name), name);
    }
    arrives(&env, Some("[aigit-bigfile]\n\tdays = 3\n"));
    assert_eq!(effective(&env, "aigit-multi.fact.sample"), "v1:both");
    assert_eq!(effective(&env, "aigit-multi.factRefresh.sample"), "60");
    assert_eq!(effective(&env, "aigit-multi.fact.card"), "v1:both");
    assert_eq!(effective(&env, "aigit-multi.factRefresh.card"), "60");
    assert_eq!(effective(&env, "aigit-multi.fact.board"), "v1:both");
    assert_eq!(effective(&env, "aigit-multi.fact.message"), "v1:both");
    assert_eq!(effective(&env, "aigit-multi.drafts"), "v1:versions");
    assert_eq!(effective(&env, "merge.default"), "aigit-mergedriver");
    // 归仓库的不再往本机写。
    assert_eq!(local(&env, "aigit-multi.fact.card"), "");
    assert_eq!(local(&env, "merge.default"), "");
    assert!(registered(&env, "card") && registered(&env, "mergedriver"));

    set(&env, &["off", "aigit-multi.fact.board"]);
    assert_eq!(effective(&env, "aigit-multi.fact.board"), "off");
    assert_eq!(
        row(&env, "aigit-multi.fact.board")["values"],
        json!(["false"])
    );
    set(&env, &["off", "merge.default"]);
    assert_eq!(effective(&env, "merge.default"), "text");
    let status = env.repo.aigit(&env.repo.repo, &["mergedriver", "status"]);
    assert_eq!(status["registration"]["complete"], true, "{status}");
    // 关掉插件，它的共享一起停。
    set(&env, &["off", "card"]);
    assert_eq!(effective(&env, "aigit-multi.fact.card"), "off");
    assert_eq!(env.setup(&["--check"]).code, 0);
}

fn until(what: &str, mut done: impl FnMut() -> Result<(), String>) {
    let start = Instant::now();
    loop {
        match done() {
            Ok(()) => return,
            Err(now) if start.elapsed() > Duration::from_secs(30) => panic!("{what}: {now}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn said(ok: bool, now: impl std::fmt::Display) -> Result<(), String> {
    if ok { Ok(()) } else { Err(now.to_string()) }
}

/// 两台真的接上的机器：一台改，另一台跟着变，两边都看得到对方用到哪一版。
#[test]
fn two_machines_follow_one_repository_and_see_each_other() {
    let env = installed("plugins-two", None, &[("aigit-test.cmd", "true")]);
    // The first machine runs the tests. Both machines need the command runner.
    let runner = build_bin(Path::new(setup_bin()), "aigit-run", "aigit-run");
    env.repo.link_bin(runner, "aigit-run");
    env.link_multi();
    let other = Env::empty("plugins-two-b");
    other.repo.link_bin(settings_bin(), "aigit-settings");
    for name in ["aigit-test", "aigit-run", "aigit-fix", "aigit-crosscheck"] {
        let bin = build_bin(Path::new(setup_bin()), name, name);
        other.repo.link_bin(bin, name);
    }
    other.link_multi();
    let mut guard = MultiGuard::new();
    guard.track(&env, env.repo.repo.clone());
    guard.track(&other, other.repo.repo.clone());
    // 仓库里先关掉这里没有程序的，两台各缺什么才看得清。
    for name in NOT_LINKED {
        set(&env, &["off", name]);
    }
    for env in [&env, &other] {
        for (key, value) in [("pollInterval", "1"), ("pushInterval", "0")] {
            let key = format!("aigit-multi.{key}");
            env.repo.git(&env.repo.repo, &["config", &key, value]);
        }
    }
    let bare = init_bare_remote(&env, "remote.git");
    let bare = bare.to_str().unwrap();
    let up = env.setup(&["--remote", bare, "--machine-name", "one"]);
    assert_eq!(up.code, 0, "{} {}", up.out, up.err);
    let git = |args: &[&str]| other.repo.git(&other.repo.repo, args);
    git(&["remote", "add", "origin", bare]);
    git(&["fetch", "-q", "origin", "main"]);
    git(&["reset", "-q", "--hard", "FETCH_HEAD"]);
    let up = other.setup(&["--remote", "origin", "--machine-name", "two"]);
    assert_eq!(up.code, 0, "{} {}", up.out, up.err);

    let states = |env: &Env| -> Value {
        let rows = set(env, &[])["machines"].clone();
        let rows = rows.as_array().unwrap().iter();
        rows.map(|m| (m["name"].as_str().unwrap().to_string(), m["state"].clone()))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    let expect = |wanted: Value| {
        for (at, env) in [("one", &env), ("two", &other)] {
            until(at, || {
                let now = states(env);
                said(now == wanted, now)
            });
        }
    };
    // 第二台没有 bigfile。
    expect(json!({"one": "current", "two": "incomplete"}));
    set(&env, &["off", "bigfile"]);
    expect(json!({"one": "current", "two": "current"}));

    // 第二台改，第一台跟着变；测试改由第一台跑，另一台只收。
    set(&other, &["off", "crosscheck"]);
    until("crosscheck", || {
        said(!registered(&env, "crosscheck"), "still registered")
    });
    set(&other, &["set", "aigit-test.runner", "one"]);
    until("runner", || {
        let now = [&env, &other].map(|e| effective(e, "aigit-multi.fact.test"));
        said(now == ["v1:publish", "v1:receive"], format!("{now:?}"))
    });
    until("result", || {
        let status = other.repo.aigit(&other.repo.repo, &["test", "status"]);
        let main = other.repo.main_commit();
        let runner = env.repo.aigit(&env.repo.repo, &["test", "status"]);
        let now = format!("{status}\nrunner: {runner}");
        said(status["last_passed"] == main.as_str(), now)
    });
    expect(json!({"one": "current", "two": "current"}));

    // 共享范围不能由一台机器在接入时改。
    let args = ["multi", "install", "origin", "--no-drafts"];
    let alone = other.repo.aigit_raw(&other.repo.repo, &args, &[], None);
    assert_eq!(alone.json["error"], "managed", "{}", alone.out);

    // 插件自己的安装命令改的也是仓库的，另一台跟着开。
    for env in [&env, &other] {
        let bin = build_bin(Path::new(setup_bin()), "aigit-board", "aigit-board");
        env.repo.link_bin(bin, "aigit-board");
    }
    let board = env.repo.aigit(&env.repo.repo, &["board", "setup"]);
    assert_eq!(board["changed"], true, "{board}");
    until("board", || {
        let now = [&env, &other].map(|e| effective(e, "aigit-multi.fact.board"));
        said(now == ["v1:both", "v1:both"], format!("{now:?}"))
    });
    let text = settings(&env, &[]);
    assert_eq!(text.code, 0, "{}", text.err);
}
