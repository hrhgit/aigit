//! How plugins are run and registered: told of events side by side,
//! registered again from scratch, the environment each way of calling gets,
//! a plugin that is not there (docs/core/acceptance/README.md #170-#173).
mod common;
use common::*;
use serde_json::Value;
use std::time::Instant;

const TELL: &str = "aigit.onEvent";

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

/// A plugin that keeps what it is told in `<root>/<name>`, after `delay`
/// seconds.
fn keeper(lab: &Lab, name: &str, delay: u32) {
    let file = lab.root.join(name);
    let script = format!(
        "[ \"$1\" = on-event ] || exit 9\nsleep {delay}\ncat >> '{}'",
        file.display()
    );
    lab.plugin(name, &script);
    lab.name_plugin(TELL, name);
}

fn kept(lab: &Lab, name: &str) -> Vec<Value> {
    let lines = std::fs::read_to_string(lab.root.join(name)).unwrap_or_default();
    lines
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

// 170. 几个被告诉事件的程序同时送：一个慢的（直到 `aigit.eventTimeout`）不耽误别的。
#[test]
fn a_slow_program_holds_up_none_of_the_others() {
    let lab = quiet_lab("parallel-tell");
    keeper(&lab, "slow1", 2);
    keeper(&lab, "slow2", 2);
    keeper(&lab, "quick", 0);
    let dir = lab.connect("a");
    lab.set_line(&dir, "f.txt", 2, "a");
    lab.ok(&dir, &["publish"]);
    let started = Instant::now();
    let handed = lab.ok(&lab.repo(), &["plugin", "run"]);
    let took = started.elapsed().as_secs_f64();
    for name in ["slow1", "slow2", "quick"] {
        assert!(!kept(&lab, name).is_empty(), "{name}: {handed}");
    }
    assert_eq!(kept(&lab, "slow1"), kept(&lab, "quick"));
    assert!(took < 3.5, "told one after another: {took}s");
}

// 171. 撤掉插件（`aigit plugin remove`）再登记：从再登记起的事件交给它，中间的不补，上次没接住的
//      等待也不留；只在本仓库以外的配置里登记着时，`remove` 说它还在（`still`、`installed: true`）。
#[test]
fn registered_again_a_plugin_starts_afresh() {
    let lab = quiet_lab("again-afresh");
    lab.git(&lab.repo(), &["config", "aigit.eventRetry", "3600"]);
    let flag = lab.root.join("fail");
    std::fs::write(&flag, "").unwrap();
    let script = format!(
        "[ -e '{f}' ] && exit 3\ncat >> '{}'",
        lab.root.join("p").display(),
        f = flag.display()
    );
    lab.plugin("p", &script);
    lab.ok(&lab.repo(), &["plugin", "add", "p", "--on-event"]);
    let dir = lab.connect("a");
    lab.set_line(&dir, "f.txt", 2, "a");
    lab.ok(&dir, &["publish"]);
    lab.ok(&lab.repo(), &["plugin", "run"]);
    let ls = lab.ok(&lab.repo(), &["plugin", "ls"]);
    assert!(ls.to_string().contains("\"tries\":1"), "{ls}");

    let off = lab.ok(&lab.repo(), &["plugin", "remove", "p"]);
    assert_eq!(off["installed"], false, "{off}");
    lab.set_line(&dir, "f.txt", 3, "b");
    lab.ok(&dir, &["publish"]); // while it is off
    std::fs::remove_file(&flag).unwrap();
    lab.ok(&lab.repo(), &["plugin", "add", "p", "--on-event"]);
    let from = lab.events().last().unwrap()["seq"].as_i64().unwrap();
    lab.set_line(&dir, "f.txt", 4, "c");
    lab.ok(&dir, &["publish"]);
    let handed = lab.ok(&lab.repo(), &["plugin", "run"]);
    let got = kept(&lab, "p");
    assert!(!got.is_empty(), "no old wait kept it back: {handed}");
    assert!(
        got.iter().all(|e| e["seq"].as_i64().unwrap() > from),
        "nothing from while it was off: {got:?}"
    );

    // Registered globally as well: said, not passed over.
    let global = lab.root.join("gitconfig");
    let text = std::fs::read_to_string(&global).unwrap();
    std::fs::write(&global, format!("{text}\tonEvent = p\n")).unwrap();
    let off = lab.ok(&lab.repo(), &["plugin", "remove", "p", "--on-event"]);
    assert_eq!(off["changed"], true, "{off}");
    assert_eq!(off["installed"], true, "{off}");
    assert_eq!(off["still"], serde_json::json!(["on-event"]), "{off}");
    let said = lab.text(&lab.repo(), &["plugin", "remove", "p", "--on-event"]);
    assert!(said.contains("本仓库以外"), "{said}");
}

// 172. 每种叫法的环境只在一处定：被告诉事件、落地前被问、被问情况的程序拿到 `AIGIT_DIR`，
//      拿不到调用者的 `GIT_COMMON_DIR` 之类指路的变量；只有被问情况的带 `AIGIT_IN_PLUGIN_STATUS`。
//      `aigit <名字>` 不带 `AIGIT_DIR`。临时文件放在数据目录的 `tmp/`，被杀的留下的由下一个清掉。
#[test]
fn each_way_of_calling_gets_its_own_environment() {
    let lab = quiet_lab("plugin-env");
    let dump = |name: &str| {
        format!(
            "{{ echo \"$1 dir=${{AIGIT_DIR:-}} common=${{GIT_COMMON_DIR:-}} prefix=${{GIT_PREFIX:-}} \
             status=${{AIGIT_IN_PLUGIN_STATUS:-}} hook=${{AIGIT_HOOK:-}}\"; }} >> '{}'\n\
             [ \"$1\" = status ] && echo '{{\"alarms\":[]}}'\nexit 0",
            lab.root.join(name).display()
        )
    };
    lab.plugin("env", &dump("env"));
    for point in ["--on-event", "--pre-land", "--status"] {
        lab.ok(&lab.repo(), &["plugin", "add", "env", point]);
    }
    // Left by a runner that was killed.
    let tmp = lab.data().join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("hook-999.in"), "old").unwrap();

    let mut lab = lab;
    lab.env.push(("GIT_COMMON_DIR".into(), "/nowhere".into()));
    lab.env.push(("GIT_PREFIX".into(), "sub/".into()));
    lab.env.push(("AIGIT_IN_PLUGIN_STATUS".into(), "".into()));
    lab.env.push(("AIGIT_DIR".into(), "/elsewhere".into()));
    let dir = lab.connect("a");
    lab.set_line(&dir, "f.txt", 2, "a");
    lab.ok(&dir, &["land", "--no-wait"]);
    lab.ok(&lab.repo(), &["queue", "run"]);
    lab.ok(&lab.repo(), &["plugin", "run"]);
    // Set, it means "asked from inside a status": nothing is asked.
    lab.env.retain(|(k, _)| k != "AIGIT_IN_PLUGIN_STATUS");
    lab.ok(&dir, &["status"]);
    lab.ok(&dir, &["env", "here"]);
    let said = std::fs::read_to_string(lab.root.join("env")).unwrap();
    let data = std::fs::canonicalize(lab.data()).unwrap();
    let line = |first: &str| {
        said.lines()
            .find(|l| l.starts_with(first))
            .unwrap_or_else(|| panic!("{first}: {said}"))
            .to_string()
    };
    for point in ["on-event", "pre-land", "status"] {
        let line = line(point);
        assert!(line.contains("common= prefix= "), "{line}");
        let got = line
            .split(" dir=")
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap();
        assert_eq!(std::fs::canonicalize(got).unwrap(), data, "{point}: {line}");
    }
    assert!(line("on-event").ends_with("status= hook="), "{said}");
    assert!(
        line("pre-land").ends_with("status= hook=pre-land"),
        "{said}"
    );
    assert!(line("status").ends_with("status=1 hook="), "{said}");
    assert!(line("--json").contains(" dir= "), "{said}");
    assert!(!tmp.join("hook-999.in").exists(), "left over, swept");
    let left: Vec<_> = std::fs::read_dir(&tmp).unwrap().collect();
    assert!(left.is_empty(), "nothing left behind: {left:?}");
}

// 173. `aigit <名字>` 找不到程序 `aigit-<名字>`：错误码 `plugin_not_found`，和插件自己说的 `usage` 分得开。
#[test]
fn a_plugin_that_is_not_there_is_said_so() {
    let lab = quiet_lab("no-plugin");
    let ran = lab.run(&lab.repo(), &["nosuch", "x"], &[], None);
    assert_ne!(ran.code, 0, "{}", ran.out);
    assert_eq!(ran.json["error"], "plugin_not_found", "{}", ran.out);
    assert_eq!(ran.json["data"]["program"], "aigit-nosuch", "{}", ran.out);
}
