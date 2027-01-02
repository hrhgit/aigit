//! 主干上的 `.aigit/config`：各机自动采用、盖过本机，以及 `aigit settings` 的看和改。

use crate::common::{Env, setup_bin, step, wait_setup_events};
use aigit_test_kit::{RunOut, build_bin};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

pub fn settings_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-settings")
}
const FILE: &str = ".aigit/config";
/// 默认要装、[`installed`] 没有链接程序的。
pub const NOT_LINKED: [&str; 19] = [
    "run",
    "autoland",
    "notice",
    "delivery",
    "who",
    "agent",
    "card",
    "mergedriver",
    "issue",
    "sample",
    "dispatch",
    "fix",
    "line",
    "files",
    "keep",
    "disk",
    "web",
    "daemon",
    "park",
];

/// 主干上有 `config`，本机先写好 `local`，再装上。主干上有设置时装哪些由它定，
/// 没链接程序的那几个（[`NOT_LINKED`]）只报缺程序。
pub fn installed(name: &str, config: Option<&str>, local: &[(&str, &str)]) -> Env {
    let env = Env::empty(name);
    let repo = &env.repo;
    repo.link_bin(settings_bin(), "aigit-settings");
    for plugin in ["aigit-test", "aigit-bigfile", "aigit-crosscheck"] {
        repo.link_bin(build_bin(Path::new(setup_bin()), plugin, plugin), plugin);
    }
    if let Some(config) = config {
        repo.write(&repo.repo, FILE, config);
        repo.git(&repo.repo, &["add", ".aigit"]);
    }
    env.commit_init();
    for (key, value) in local {
        repo.git(&repo.repo, &["config", "--add", key, value]);
    }
    let setup = match config {
        Some(_) => env.setup(&[]),
        None => env.setup(&["--only", "test,bigfile,crosscheck"]),
    };
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    env
}

pub fn settings(env: &Env, args: &[&str]) -> RunOut {
    let full = [&["settings"], args].concat();
    env.repo.aigit_raw(&env.repo.repo, &full, &[], None)
}

pub fn set(env: &Env, args: &[&str]) -> Value {
    let said = settings(env, args);
    assert_eq!(said.code, 0, "{args:?}: {} {}", said.out, said.err);
    said.json
}

pub fn row(env: &Env, key: &str) -> Value {
    let all = set(env, &[]);
    let rows = all["settings"].as_array().unwrap();
    let found = rows.iter().find(|row| row["key"] == key);
    found.unwrap_or_else(|| panic!("no {key} in {all}")).clone()
}

pub fn values(env: &Env, key: &str) -> Value {
    row(env, key)["values"].clone()
}

pub fn local(env: &Env, key: &str) -> String {
    let args = ["config", "--local", "--no-includes", "--get-all", key];
    env.repo.git_try(&env.repo.repo, &args).out.trim().into()
}

/// 别的机器落地的改动同步过来时，中心就是这样前进的。
pub fn arrives(env: &Env, config: Option<&str>) {
    let (repo, dir) = (&env.repo, &env.repo.repo);
    let work = repo.root.join("other-machine");
    let main = repo.main_commit();
    repo.git(
        dir,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            work.to_str().unwrap(),
            &main,
        ],
    );
    match config {
        Some(text) => repo.write(&work, FILE, text),
        None => fs::remove_file(work.join(FILE)).unwrap(),
    }
    repo.git(&work, &["add", "-A"]);
    repo.git(&work, &["commit", "-qm", "from another machine"]);
    let commit = repo.git(&work, &["rev-parse", "HEAD"]).trim().to_string();
    repo.git(
        dir,
        &["worktree", "remove", "--force", work.to_str().unwrap()],
    );
    let request = json!({"protocol": 2, "op": "advance", "commit": commit, "shared": true});
    let input = request.to_string();
    let said = repo.aigit_raw(dir, &["request"], &[], Some(input.as_bytes()));
    assert_eq!(said.code, 0, "{} {}", said.out, said.err);
    wait_setup_events(env);
}

fn alarms(env: &Env) -> Vec<Value> {
    let status = env.setup(&["status"]);
    let alarms = status.json["alarms"].as_array().unwrap();
    let ours = alarms.iter().filter(|a| a["kind"] == "settings_refused");
    ours.cloned().collect()
}

#[test]
fn committed_settings_are_reinstalled_after_purge_and_checks_landing() {
    let env = Env::empty("settings-install");
    let repo = &env.repo;
    let dir = &repo.repo;
    for name in ["aigit-test", "aigit-run"] {
        repo.link_bin(build_bin(Path::new(setup_bin()), name, name), name);
    }
    // 这里只有 aigit-test 和它用的 aigit-run 的程序，别的插件关着。
    let off: String = [&["crosscheck", "bigfile"], &NOT_LINKED[..]]
        .concat()
        .iter()
        .map(|p| format!("[aigit-setup \"{p}\"]\n\tenabled = false\n"))
        .collect();
    let checks = "[aigit]\n\tpreLand = rustfmt\n\tpreLand = buildcheck\n";
    let config = format!("{checks}[aigit-test]\n\tcmd = true\n{off}");
    repo.write(dir, FILE, &config);
    for name in ["rustfmt", "buildcheck"] {
        repo.write(
            dir,
            &format!(".aigit/checks/{name}.sh"),
            &format!("#!/bin/sh\nprintf '%s\\n' '{name}' >> \"$AIGIT_DIR/check-order\"\n"),
        );
    }
    repo.git(dir, &["add", ".aigit"]);
    env.commit_init();
    // Installing should read the committed settings even with uncommitted changes in the checkout.
    repo.write(dir, FILE, "uncommitted");
    let preview = env.setup(&["--dry-run"]);
    assert_eq!(preview.code, 0, "{} {}", preview.out, preview.err);
    assert_eq!(step(&preview.json, "settings")["status"], "planned");
    assert!(!repo.data_dir().exists());
    let setup = env.setup(&[]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);
    assert_eq!(
        repo.git(dir, &["config", "--get-all", "aigit.preLand"])
            .trim(),
        "rustfmt\nbuildcheck"
    );
    assert_eq!(repo.git(dir, &["config", "aigit-test.cmd"]).trim(), "true");
    let repeat = env.setup(&[]);
    assert_eq!(
        repeat.json["changed"], false,
        "{} {}",
        repeat.out, repeat.err
    );
    let checked = env.setup(&["--check"]);
    assert_eq!(checked.code, 0, "{} {}", checked.out, checked.err);
    // 装哪些归仓库定，一台机器不能自己挑。
    let picked = env.setup(&["--only", "test"]);
    assert_eq!(picked.json["error"], "managed", "{}", picked.out);

    let removed = env.setup(&["--remove", "--purge"]);
    assert_eq!(removed.code, 0, "{} {}", removed.out, removed.err);
    assert!(!repo.data_dir().exists());
    assert_ne!(
        repo.git_try(dir, &["config", "--get", "aigit.preLand"])
            .code,
        0
    );
    let rebuilt = env.setup(&[]);
    assert_eq!(rebuilt.code, 0, "{} {}", rebuilt.out, rebuilt.err);
    assert_eq!(repo.git(dir, &["config", "aigit-test.cmd"]).trim(), "true");
    repo.git(dir, &["restore", FILE]);
    repo.write(dir, "README.md", "modify after rebuild\n");
    let landed = repo.aigit(dir, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed");
    assert_eq!(
        fs::read_to_string(repo.data_dir().join("check-order")).unwrap(),
        "rustfmt\nbuildcheck\n"
    );
}

/// 仓库写了的盖过本机，仓库没写的用默认值；本机写的原样留着。
#[test]
fn the_repository_overrides_this_machine() {
    let env = installed(
        "settings-override",
        Some("[aigit-bigfile]\n\tmaxLines = 800\n\texclude = repo.txt\n"),
        &[
            ("aigit-bigfile.maxLines", "5"),
            ("aigit-bigfile.warnLines", "4"),
            ("aigit-bigfile.exclude", "local.txt"),
            ("aigit-crosscheck.tell", "false"),
            ("aigit-test.block.mine.cmd", "exit 1"),
            ("aigit-test.jobs", "3"),
        ],
    );
    assert_eq!(values(&env, "aigit-bigfile.maxLines"), json!(["800"]));
    assert_eq!(values(&env, "aigit-bigfile.exclude"), json!(["repo.txt"]));
    assert_eq!(values(&env, "aigit-bigfile.warnLines"), json!([]));
    assert_eq!(values(&env, "aigit-crosscheck.tell"), json!(["true"]));
    assert_eq!(values(&env, "aigit-test.jobs"), json!(["3"]));
    let ignored = row(&env, "aigit-bigfile.maxLines");
    assert_eq!(ignored["ignored"], json!(["5"]));
    // 插件自己读到的也是仓库的。
    let dir = &env.repo.repo;
    let rules = env.repo.aigit(dir, &["bigfile", "rules"]);
    let text = rules["text"].as_str().unwrap();
    assert!(text.contains("800") && text.contains("600"), "{text}");
    let status = env.repo.aigit(dir, &["test", "status"]);
    assert_eq!(status["configured"], false, "{status}");

    // 之后又在本机写一遍：新开的一节排到了引用后面，核对时移回来。
    let config = env.repo.repo.join(".git/config");
    let mut text = fs::read_to_string(&config).unwrap();
    text += "[aigit-bigfile]\n\tmaxLines = 6\n";
    fs::write(&config, text).unwrap();
    // 已装的仓库可能还会送来版本事件。即使本机有变化也留到定时核对。
    let unrelated = env.repo.exec(
        setup_bin(),
        dir,
        &["on-event"],
        &[],
        Some(br#"{"kind":"version"}"#),
    );
    assert_eq!(unrelated.code, 0, "{}", unrelated.err);
    assert!(row(&env, "aigit-bigfile.maxLines")["overridden"] == true);
    assert_eq!(env.setup(&["_tick"]).code, 0);
    assert_eq!(values(&env, "aigit-bigfile.maxLines"), json!(["800"]));

    assert_eq!(local(&env, "aigit-bigfile.maxLines"), "5\n6");
    assert_eq!(local(&env, "aigit-bigfile.exclude"), "local.txt");
    assert_eq!(local(&env, "aigit-test.block.mine.cmd"), "exit 1");
}

/// 主干变了就自动换上；写坏了继续用旧的并报警，改好自动恢复，删掉就回到本机的。
#[test]
fn a_change_on_main_is_adopted_and_a_bad_one_is_not() {
    let env = installed(
        "settings-adopt",
        Some("[aigit-bigfile]\n\tmaxLines = 800\n"),
        // 旧版登记的引用，换上新的时一起去掉。
        &[
            ("aigit-bigfile.maxLines", "5"),
            ("include.path", "aigit/setup/project.gitconfig"),
        ],
    );
    let include = local(&env, "include.path");
    assert!(include.starts_with("aigit/settings/"), "{include}");
    let limit = || values(&env, "aigit-bigfile.maxLines");
    arrives(&env, Some("[aigit-bigfile]\n\tmaxLines = 700\n"));
    assert_eq!(limit(), json!(["700"]));
    assert!(alarms(&env).is_empty());

    for bad in [
        "[aigit-bigfile\n",
        "[aigit-bigfile]\n\tmaxLines = many\n",
        "[aigit-bigfile]\n\tmaxLines = 1\n[aigit-test]\n\tjobs = 9\n",
        "[aigit-bigfile]\n\tmaxLines = 1\n[core]\n\teditor = vi\n",
        "[aigit-bigfile]\n\tmaxLines = 1\n[aigit]\n\tpreLand = missing\n",
    ] {
        arrives(&env, Some(bad));
        assert_eq!(limit(), json!(["700"]), "{bad}");
        assert_eq!(alarms(&env).len(), 1, "{bad}");
    }
    arrives(
        &env,
        Some("[aigit-bigfile]\n\tmaxLines = 600\n[aigit-later]\n\tnew = 1\n"),
    );
    assert_eq!(limit(), json!(["600"]));
    assert!(alarms(&env).is_empty());
    assert_eq!(set(&env, &[])["unknown"], json!(["aigit-later.new"]));

    arrives(&env, None);
    assert_eq!(limit(), json!(["5"]));
    assert_eq!(set(&env, &[])["managed"], false);
}

/// 改归仓库的设置只动主干，正在改的文件一个字节都不变。
#[test]
fn repository_settings_are_changed_on_main_only() {
    let env = installed(
        "settings-edit",
        Some("# 说明留着\n[aigit-bigfile]\n\tmaxLines = 800\n"),
        &[],
    );
    let (repo, dir) = (&env.repo, &env.repo.repo);
    repo.write(dir, "README.md", "half done\n");
    let before = repo.git(dir, &["status", "--porcelain"]);
    let landed = set(&env, &["set", "aigit-bigfile.maxLines", "900"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
    assert_eq!(values(&env, "aigit-bigfile.maxLines"), json!(["900"]));
    assert_eq!(
        repo.git(dir, &["show", "refs/aigit/main:.aigit/config"])
            .trim(),
        "# 说明留着\n[aigit-bigfile]\n\tmaxLines = 900"
    );
    assert_eq!(
        fs::read_to_string(dir.join("README.md")).unwrap(),
        "half done\n"
    );
    let readme = |status: &str| status.contains("README.md");
    assert!(readme(&before) && readme(&repo.git(dir, &["status", "--porcelain"])));
    assert!(!repo.on_main("README.md").contains("half done"));

    let again = set(&env, &["set", "aigit-bigfile.maxLines", "900"]);
    assert_eq!(again["changed"], false);
    set(&env, &["set", "aigit-bigfile.exclude", "a.lock", "b.lock"]);
    assert_eq!(
        values(&env, "aigit-bigfile.exclude"),
        json!(["a.lock", "b.lock"])
    );
    set(&env, &["off", "aigit-crosscheck.tell"]);
    assert_eq!(values(&env, "aigit-crosscheck.tell"), json!(["false"]));
    set(&env, &["unset", "aigit-bigfile.maxLines"]);
    assert_eq!(values(&env, "aigit-bigfile.maxLines"), json!([]));

    let main = repo.main_commit();
    for (args, code) in [
        (["set", "aigit-bigfile.maxLines", "many"], "usage"),
        (["set", "aigit-bigfile.nothing", "1"], "unknown_setting"),
        (["set", "aigit.main", "dev"], "unknown_setting"),
        (["set", "aigit.preLand", "missing"], "config"),
    ] {
        let said = settings(&env, &args);
        assert_eq!(said.code, 1, "{args:?}");
        assert_eq!(said.json["error"], code, "{}", said.out);
    }
    let jobs = settings(&env, &["on", "aigit-test.jobs"]);
    assert_eq!(jobs.json["error"], "usage", "{}", jobs.out);
    assert_eq!(repo.main_commit(), main);
    // `--json` 写在最后也不会被当成一个值。
    set(&env, &["set", "aigit-bigfile.exclude", "a.lock", "--json"]);
    assert_eq!(values(&env, "aigit-bigfile.exclude"), json!(["a.lock"]));
    let main = repo.main_commit();
    // 归机器的只写本机，不动主干。
    set(&env, &["set", "aigit-test.jobs", "2"]);
    assert_eq!(local(&env, "aigit-test.jobs"), "2");
    assert_eq!(repo.main_commit(), main);
}

/// 写错的检查挡住一切改动时，改设置仍能落地，把它关掉就恢复。
#[test]
fn a_wrong_check_can_be_turned_off_from_settings() {
    let env = Env::empty("settings-check");
    let (repo, dir) = (&env.repo, &env.repo.repo);
    repo.link_bin(settings_bin(), "aigit-settings");
    repo.write(dir, ".aigit/checks/wrong.sh", "#!/bin/sh\nexit 1\n");
    repo.write(dir, FILE, "[aigit]\n\tpreLand = wrong\n");
    repo.git(dir, &["add", ".aigit"]);
    env.commit_init();
    let setup = env.setup(&[]);
    assert_eq!(setup.code, 0, "{} {}", setup.out, setup.err);

    repo.write(dir, "README.md", "blocked\n");
    let refused = repo.aigit_raw(dir, &["land"], &[], None);
    assert_eq!(refused.json["error"], "rejected", "{}", refused.out);

    let off = set(&env, &["unset", "aigit.preLand"]);
    assert_eq!(off["entry"]["state"], "landed", "{off}");
    assert_eq!(values(&env, "aigit.preLand"), json!([]));
    assert_eq!(repo.aigit(dir, &["land"])["entry"]["state"], "landed");
}

/// 两边同时改不同的项，都要成功。
#[test]
fn different_settings_can_be_changed_at_the_same_time() {
    let env = installed("settings-race", Some("[aigit-bigfile]\n\tdays = 3\n"), &[]);
    let keys = ["maxLines", "warnLines", "docMaxLines"];
    std::thread::scope(|scope| {
        for key in keys {
            let env = &env;
            scope.spawn(move || {
                set(env, &["set", &format!("aigit-bigfile.{key}"), "400"]);
            });
        }
    });
    for key in keys {
        assert_eq!(
            values(&env, &format!("aigit-bigfile.{key}")),
            json!(["400"]),
            "{key}"
        );
    }
}

/// 两边同时改同一项：没改成的要说是被别人改了，主干上留下的是改成了的那个值。
#[test]
fn the_same_setting_changed_at_the_same_time_is_never_lost_silently() {
    let env = installed("settings-same", Some("[aigit-bigfile]\n\tdays = 3\n"), &[]);
    let done: Vec<_> = std::thread::scope(|scope| {
        let start = |value: &'static str| {
            let env = &env;
            scope.spawn(move || (value, settings(env, &["set", "aigit-bigfile.days", value])))
        };
        let all = ["4", "5", "6"].map(start);
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let now = values(&env, "aigit-bigfile.days");
    for (value, said) in &done {
        if said.code != 0 {
            assert_eq!(said.json["error"], "changed", "{}", said.out);
            assert_ne!(now, json!([value]));
        }
    }
    assert!(
        done.iter()
            .any(|(value, said)| said.code == 0 && now == json!([value]))
    );
}

/// 第一次建仓库设置，不能把本机正在用的检查和测试关掉。
#[test]
fn the_first_change_takes_what_this_machine_already_uses() {
    let env = installed(
        "settings-first",
        None,
        &[
            ("aigit-test.cmd", "true"),
            ("aigit-test.jobs", "3"),
            ("aigit-bigfile.exclude", "a.lock"),
        ],
    );
    let first = set(&env, &["set", "aigit-bigfile.maxLines", "900"]);
    let mut taken = json!({"aigit-bigfile.exclude": ["a.lock"], "aigit-test.cmd": ["true"]});
    // 这台没装的照样不装。
    for name in NOT_LINKED {
        taken[format!("aigit-setup.{name}.enabled")] = json!(["false"]);
    }
    assert_eq!(first["taken"], taken);
    let main = env.repo.on_main(FILE);
    assert!(
        main.contains("cmd = true") && !main.contains("jobs"),
        "{main}"
    );
    assert_eq!(values(&env, "aigit-test.cmd"), json!(["true"]));
}
