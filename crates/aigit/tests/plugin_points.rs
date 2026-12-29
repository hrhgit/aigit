//! The point `status` (`aigit.status`), and where a registered plugin's
//! program is: written down when it is registered, found there by every
//! command whatever its PATH (docs/core/acceptance/README.md #168, #169;
//! docs/core/plugins.md).

use crate::common;
use crate::common::Lab;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn quiet_lab(name: &str) -> Lab {
    let mut lab = Lab::new(name);
    lab.env
        .push(("AIGIT_NO_RUNNER".to_string(), "1".to_string()));
    lab
}

fn names(status: &Value) -> Vec<String> {
    let plugins = status["plugins"].as_array().expect("plugins");
    plugins
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_string())
        .collect()
}

const STATUS: &str = r#"
case "$1" in
status) echo '{"ok":true,"alarms":[{"kind":"k","text":"它的警报","since":1}]}' ;;
on-event|pre-land) cat >/dev/null ;;
*) echo "ran $*" ;;
esac"#;

// 168. `aigit plugin add <名字> --status` 登记到 `aigit.status`：`aigit status` 只问
// 这个点上的插件（和 `hooks/status`），只接事件、落地前被问的插件不被问状态，
// 也就不因为没有 `status` 报错；`plugin ls` 列出这个点；`remove` 撤掉。
#[test]
fn status_asks_only_the_plugins_registered_for_it() {
    let lab = quiet_lab("status-point");
    let repo = lab.repo();
    let dir = lab.connect("a");
    lab.plugin("told", "cat >/dev/null"); // no `status` of its own
    lab.plugin("seen", STATUS);
    lab.ok(
        &repo,
        &["plugin", "add", "told", "--on-event", "--pre-land"],
    );
    let added = lab.ok(&repo, &["plugin", "add", "seen", "--status"]);
    assert_eq!(added["points"], json!(["status"]), "{added}");

    let st = lab.ok(&dir, &["status"]);
    assert_eq!(names(&st), ["seen"], "{st}");
    assert_eq!(st["plugins"][0]["ok"], true, "{st}");
    assert_eq!(st["plugins"][0]["alarm_count"], 1, "{st}");
    assert_eq!(
        st["plugins"][0]["held"],
        json!([]),
        "held is optional: {st}"
    );

    // The file in `hooks/` for the point is asked first, with no argument.
    lab.hook_at(
        "status",
        r#"[ $# -eq 0 ] && echo '{"alarms":[{"kind":"h","text":"文件","since":1}]}'"#,
    );
    let st = lab.ok(&dir, &["status"]);
    assert_eq!(names(&st), ["", "seen"], "{st}");
    assert_eq!(st["plugins"][0]["alarms"][0]["kind"], "h", "{st}");

    let listed = lab.ok(&repo, &["plugin", "ls"]);
    let rows: Vec<(String, String)> = listed["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["point"].as_str().unwrap().into(),
                r["name"].as_str().unwrap().into(),
            )
        })
        .collect();
    let row = |p: &str, n: &str| (p.to_string(), n.to_string());
    assert!(rows.contains(&row("status", "seen")), "{listed}");
    assert!(rows.contains(&row("status", "")), "{listed}");
    assert!(!rows.contains(&row("status", "told")), "{listed}");

    let removed = lab.ok(&repo, &["plugin", "remove", "seen", "--status"]);
    assert_eq!(removed["changed"], true, "{removed}");
    std::fs::remove_file(lab.data().join("hooks").join("status")).unwrap();
    // Nobody at the `status` point any more: `aigit status` asks no one.
    let st = lab.ok(&dir, &["status"]);
    assert!(names(&st).is_empty(), "{st}");
}

fn path_with(lab: &Lab, dir: &Path) -> String {
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = vec![dir.to_path_buf(), lab.root.join("bin")];
    dirs.extend(std::env::split_paths(&inherited));
    std::env::join_paths(dirs)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

// 169. `aigit plugin add` 记下插件程序在哪（`aigit.<名字>.registered`）：之后不管
// 运行命令的 PATH 是什么，落地前问、问状态、`aigit <名字>` 都找这一个；记下的程序
// 不在了明说，不去 PATH 上另找；每个点都撤掉时这条也撤掉。没登记过位置的照旧在
// PATH 上找。
#[test]
fn a_registered_plugin_is_found_where_it_was_registered() {
    let lab = Lab::new("plugin-where");
    let repo = lab.repo();
    let dir = lab.connect("a");
    let elsewhere = lab.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let program = elsewhere.join("aigit-gate");
    let ran = lab.root.join("gate-ran");
    common::write_exec(
        &program,
        &format!(
            "#!/bin/sh\ncase \"$1\" in\npre-land) cat >/dev/null; touch '{}' ;;\n{}",
            ran.display(),
            &STATUS[STATUS.find("status)").unwrap()..]
        ),
    );
    let path = path_with(&lab, &elsewhere);
    let added = lab.run(
        &repo,
        &["plugin", "add", "gate", "--pre-land", "--status"],
        &[("PATH", &path)],
        None,
    );
    assert_eq!(
        added.json["program"],
        program.to_str().unwrap(),
        "{}",
        added.out
    );
    let key = "aigit.gate.registered";
    assert_eq!(
        lab.git(&repo, &["config", key]).trim(),
        program.to_str().unwrap()
    );

    // Without `elsewhere` on PATH: the queue's runner, `status` and `aigit gate`.
    lab.set_line(&dir, "f.txt", 2, "two");
    lab.ok(&dir, &["land"]);
    assert!(ran.exists(), "the pre-land plugin ran");
    let st = lab.ok(&dir, &["status"]);
    assert_eq!(st["plugins"][0]["ok"], true, "{st}");
    assert_eq!(lab.text(&repo, &["gate", "hi"]).trim(), "ran hi");
    let listed = lab.ok(&repo, &["plugin", "ls"]);
    assert_eq!(
        listed["plugins"][0]["path"],
        program.to_str().unwrap(),
        "{listed}"
    );

    // Gone from where it was: said so, not looked for on PATH.
    lab.plugin("gate", STATUS);
    let again = lab.ok(&repo, &["plugin", "add", "gate", "--status"]);
    assert_eq!(again["program"], program.to_str().unwrap(), "{again}");
    assert_eq!(again["changed"], false);
    std::fs::remove_file(&program).unwrap();
    let st = lab.ok(&dir, &["status"]);
    let error = st["plugins"][0]["error"].as_str().unwrap();
    assert!(error.contains(key), "{st}");
    let listed = lab.ok(&repo, &["plugin", "ls"]);
    assert!(
        listed["plugins"][0]["problem"]
            .as_str()
            .unwrap()
            .contains(key)
    );

    // Added again, where it is now; off every point, forgotten.
    let added = lab.ok(&repo, &["plugin", "add", "gate", "--status"]);
    let now = lab.root.join("bin").join("aigit-gate");
    assert_eq!(added["program"], now.to_str().unwrap(), "{added}");
    lab.ok(&repo, &["plugin", "remove", "gate"]);
    let (code, _) = lab.git_code(&repo, &["config", key]);
    assert_eq!(code, 1, "forgotten");
}

#[test]
fn direct_add_and_remove_preserve_explicit_programs() {
    let lab = Lab::new("pinned-program");
    let repo = lab.repo();
    lab.plugin("gate", STATUS);
    let explicit = lab.root.join("my gate");
    common::write_exec(&explicit, "#!/bin/sh\necho pinned\n");
    let pin = explicit.to_str().unwrap();
    for scope in ["--global", "--local"] {
        lab.git(&repo, &["config", scope, "aigit.gate.program", pin]);
        let reg = lab.ok(&repo, &["plugin", "add", "gate", "--status"]);
        assert_eq!(reg["program"], pin);
        assert_eq!(lab.text(&repo, &["gate"]).trim(), "pinned");
        lab.ok(&repo, &["plugin", "remove", "gate"]);
        assert_eq!(
            lab.git(&repo, &["config", scope, "aigit.gate.program"])
                .trim(),
            pin
        );
        assert_eq!(
            lab.git_code(&repo, &["config", "--local", "aigit.gate.registered"])
                .0,
            1
        );
        lab.git(&repo, &["config", scope, "--unset", "aigit.gate.program"]);
    }
    lab.ok(&repo, &["plugin", "add", "gate", "--status"]);
    lab.git(&repo, &["config", "--global", "aigit.gate.program", pin]);
    assert_eq!(lab.text(&repo, &["gate"]).trim(), "pinned");
    std::fs::remove_file(&explicit).unwrap();
    let failure = lab.run(&repo, &["plugin", "add", "gate", "--pre-land"], &[], None);
    assert_ne!(failure.code, 0);
    assert_eq!(
        lab.git_code(&repo, &["config", "--local", "aigit.preLand"])
            .0,
        1
    );
    lab.ok(&repo, &["plugin", "remove", "gate"]);
    assert_eq!(
        lab.git(&repo, &["config", "aigit.gate.program"]).trim(),
        pin
    );
}
