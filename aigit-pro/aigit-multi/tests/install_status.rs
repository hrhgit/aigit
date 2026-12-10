//! `install` / `uninstall`（场景 18、22 的一半）、只读 `status`、非法配置报错与 `--help` 一致性。

mod common;
use common::{Cluster, MULTI, TestRepo};
use std::fs;
use std::time::{Duration, Instant};

#[test]
fn install_dry_run_writes_nothing_and_rerun_is_idempotent() {
    let cluster = Cluster::new_with_remote_main("inst-dry", &["a"], false);
    let a = &cluster.machines[0];

    // --dry-run 不推不拉不写配置、不建 multi/ 目录。
    let dry = a.multi(&["install", "origin", "--dry-run", "--json"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["ok"], true);
    assert_eq!(dry.json["dry_run"], true);
    assert_eq!(dry.json["installed"], false);
    assert_eq!(dry.json["notices"].as_array().unwrap().len(), 2);
    assert!(cluster.remote_refs().is_empty(), "dry-run must not push");
    assert!(!a.data_dir().join("multi").exists());
    assert_eq!(a.status_json()["installed"], false);

    // 首次真正安装：远端没有 main，把本机主干推上去，写配置、登记钩子并走第一轮。
    let inst = a.multi(&["install", "origin", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert_eq!(inst.json["ok"], true);
    assert_eq!(inst.json["installed"], true);
    assert_eq!(inst.json["changed"], true);
    assert_eq!(inst.json["pushed_main"], true);
    assert_eq!(inst.json["notices"].as_array().unwrap().len(), 2);

    let refs = cluster.remote_refs();
    assert_eq!(
        refs.get("refs/heads/main").map(String::as_str),
        Some(a.main_commit().as_str())
    );
    assert!(refs.contains_key(&format!("refs/aigit/machines/{}", a.machine_id())));

    // 重跑 install 幂等。
    let again = a.multi(&["install", "origin", "--json"]);
    assert_eq!(again.code, 0, "{} {}", again.out, again.err);
    assert_eq!(again.json["installed"], true);
    assert_eq!(again.json["changed"], false);

    // 卸载后撤干净，本机中心和主干不动。
    let main_before = a.main_commit();
    let off = a.multi(&["uninstall", "--json"]);
    assert_eq!(off.code, 0, "{} {}", off.out, off.err);
    assert_eq!(off.json["ok"], true);
    assert_eq!(off.json["installed"], false);
    assert_eq!(off.json["remote_cleaned"], true);
    assert_eq!(a.main_commit(), main_before);
    assert_eq!(a.status_json()["installed"], false);
}

#[test]
fn install_stops_at_each_error_step_with_exact_codes() {
    let cluster = Cluster::new("inst-err", &["a"]);
    let a = &cluster.machines[0];

    // 给的是地址而不是远端名：报错提醒先 git remote add，不替人加远端。
    let bad_url = a.multi(&["install", cluster.remote.to_str().unwrap(), "--json"]);
    assert_ne!(bad_url.code, 0);
    assert_eq!(bad_url.json["error"], "usage");
    assert!(
        bad_url.json["message"]
            .as_str()
            .unwrap()
            .contains("git remote add")
    );

    // 远端连不上：停在步骤 2，报 offline。
    a.inner.git(
        a.repo(),
        &["remote", "add", "broken", "/no/such/aigit/remote"],
    );
    let off = a.multi(&["install", "broken", "--json"]);
    assert_ne!(off.code, 0);
    assert_eq!(off.json["error"], "offline");
    assert_eq!(a.status_json()["installed"], false);

    // 历史不相干：停在步骤 3，报 unrelated。
    let other_bare = cluster.root.join("unrelated.git");
    let other_src = cluster.root.join("unrelated-src");
    fs::create_dir_all(&other_bare).unwrap();
    fs::create_dir_all(&other_src).unwrap();
    a.inner
        .git(&other_bare, &["init", "-q", "--bare", "-b", "main"]);
    a.inner.git(&other_src, &["init", "-q", "-b", "main"]);
    a.inner
        .write(&other_src, "other.txt", "different history\n");
    a.inner.git(&other_src, &["add", "-A"]);
    a.inner
        .git(&other_src, &["commit", "-q", "-m", "unrelated"]);
    a.inner.git(
        &other_src,
        &["remote", "add", "r", other_bare.to_str().unwrap()],
    );
    a.inner.git(&other_src, &["push", "-q", "r", "main"]);
    a.inner.git(
        a.repo(),
        &["remote", "add", "unrel", other_bare.to_str().unwrap()],
    );
    let unrel = a.multi(&["install", "unrel", "--json"]);
    assert_ne!(unrel.code, 0);
    assert_eq!(unrel.json["error"], "unrelated");
    assert_eq!(a.status_json()["installed"], false);

    // 远端不收 refs/aigit/*：停在步骤 4，报 refs_refused。
    cluster.install_reject_aigit_refs_hook();
    let refused = a.multi(&["install", "origin", "--json"]);
    assert_ne!(refused.code, 0);
    assert_eq!(refused.json["error"], "refs_refused");
    assert_eq!(a.status_json()["installed"], false);
}

#[test]
fn install_main_only_and_then_enable_versions_and_github_interval() {
    let cluster = Cluster::new("main-only", &["a"]);
    let a = &cluster.machines[0];
    let wt = a.connect("w1");
    a.write(&wt, "README.md", "# edited\n");
    let pub_out = a.publish(&wt);
    let cid = pub_out["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // --main-only：远端只有 main，没有现状单也没有版本引用。
    let inst = a.multi(&["install", "origin", "--main-only", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert_eq!(inst.json["versions"], false);
    assert!(inst.json["notices"].as_array().unwrap().is_empty());
    let refs = cluster.remote_refs();
    assert_eq!(refs.len(), 1, "only main should exist: {refs:?}");
    assert!(refs.contains_key("refs/heads/main"));

    let st = a.status_json();
    assert_eq!(st["versions"], false);
    assert!(!st["summary"].as_str().unwrap().contains("台机器"));

    // 打开 aigit-multi.versions：现状单和版本补上去（场景 22 一半）。
    a.config("aigit-multi.versions", "true");
    let r = a.run_once_ok();
    assert_eq!(r["pushed_manifest"], true);
    assert_eq!(r["pushed_versions"], 1);
    let refs2 = cluster.remote_refs();
    assert!(refs2.contains_key(&format!("refs/aigit/machines/{}", a.machine_id())));
    assert!(
        refs2
            .keys()
            .any(|k| k.starts_with(&format!("refs/aigit/v/{cid}/")))
    );

    // 远端地址是 github.com（通过 git url.insteadOf 指向本地裸仓，不联网）：
    // install 把 pushInterval 设成 30 并说明。
    let gh_url = "https://github.com/example/aigit-multi-test.git";
    a.inner.git(a.repo(), &["remote", "add", "gh", gh_url]);
    a.inner.git(
        a.repo(),
        &[
            "config",
            &format!("url.{}.insteadOf", cluster.remote.to_str().unwrap()),
            gh_url,
        ],
    );
    let gh = a.multi(&["install", "gh", "--json"]);
    assert_eq!(gh.code, 0, "{} {}", gh.out, gh.err);
    assert_eq!(gh.json["github_push_interval"], 30);
    assert_eq!(
        a.inner
            .git(a.repo(), &["config", "aigit-multi.pushInterval"]),
        "30"
    );
}

#[test]
fn status_is_readonly_fast_and_never_touches_remote() {
    let repo = TestRepo::new("aigit-multi-ro", "uninit", MULTI);
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    assert!(!repo.data_dir().exists());

    // 未初始化中心、未安装：installed: false，不建任何文件。
    let pre = repo.exec(MULTI, &repo.repo, &["status", "--json"], &[], None);
    assert_eq!(pre.code, 0, "{} {}", pre.out, pre.err);
    assert_eq!(pre.json["ok"], true);
    assert_eq!(pre.json["installed"], false);
    assert!(!repo.data_dir().exists());

    // 已安装但远端指到不存在的地方：status 不碰远端、2 秒内答完、数据目录不新增文件。
    let cluster = Cluster::new("ro-offline", &["a"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.inner.git(
        a.repo(),
        &["remote", "set-url", "origin", "/no/such/path/nowhere"],
    );

    let before: Vec<String> = list_files(&a.data_dir().join("multi"));
    let start = Instant::now();
    let st = a.status_json();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "status took {elapsed:?}, must not touch remote"
    );
    assert_eq!(st["ok"], true);
    assert_eq!(st["installed"], true);
    let after: Vec<String> = list_files(&a.data_dir().join("multi"));
    assert_eq!(before, after, "status must not add files to data dir");
}

#[test]
fn invalid_config_fails_with_config_error_code() {
    let cluster = Cluster::new("bad-cfg", &["a"]);
    let a = &cluster.machines[0];
    for (key, val) in [
        ("aigit-multi.remote", ""),
        ("aigit-multi.remote", "has space"),
        ("aigit-multi.versions", "sometimes"),
        ("aigit-multi.pollInterval", "-1"),
        ("aigit-multi.pushInterval", "2s"),
        ("aigit-multi.idleExit", "abc"),
        ("aigit-multi.keepDays", "-7"),
        ("aigit-multi.staleDays", "30d"),
    ] {
        a.config(key, val);
        let r = a.multi(&["status", "--json"]);
        assert_ne!(r.code, 0, "{key}={val} should fail");
        assert_eq!(r.json["ok"], false, "{key}={val}: {}", r.out);
        assert_eq!(r.json["error"], "config", "{key}={val}: {}", r.out);
        let msg = r.json["message"].as_str().unwrap_or("");
        assert!(
            msg.to_ascii_lowercase().contains(&key.to_ascii_lowercase()),
            "error must name key {key}: {msg}"
        );
        a.config_unset(key);
    }
}

#[test]
fn help_registration_points_and_doc_match_install_uninstall() {
    let cluster = Cluster::new("help-reg", &["a"]);
    let a = &cluster.machines[0];

    let top_help = a.inner.exec(MULTI, a.repo(), &["--help"], &[], None);
    assert_eq!(top_help.code, 0);
    assert!(!top_help.out.contains("--service"));
    assert!(!top_help.out.contains("wait "));

    let install_line = top_help
        .out
        .lines()
        .find(|l| l.trim_start().starts_with("install "))
        .expect("install line in --help");
    let uninstall_line = top_help
        .out
        .lines()
        .find(|l| l.trim_start().starts_with("uninstall "))
        .expect("uninstall line in --help");
    let install_help = a
        .inner
        .exec(MULTI, a.repo(), &["install", "--help"], &[], None);
    let uninstall_help = a
        .inner
        .exec(MULTI, a.repo(), &["uninstall", "--help"], &[], None);
    assert_eq!(install_help.code, 0);
    assert_eq!(uninstall_help.code, 0);

    let before = aigit_plugin_kit::testing::local_config_keys(&a.inner);
    let inst = a.multi(&["install", "origin", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    let after = aigit_plugin_kit::testing::local_config_keys(&a.inner);

    let all_added: std::collections::BTreeSet<String> =
        after.difference(&before).cloned().collect();
    let hook_added: std::collections::BTreeSet<String> = all_added
        .iter()
        .filter(|k| {
            k.starts_with("aigit.") && *k != "aigit.multi.program" && *k != "aigit.multi.events"
        })
        .cloned()
        .collect();
    assert_eq!(
        hook_added,
        ["aigit.onevent", "aigit.status"]
            .into_iter()
            .map(str::to_string)
            .collect()
    );

    let mut events: Vec<String> = a
        .inner
        .git(a.repo(), &["config", "--get-all", "aigit.multi.events"])
        .lines()
        .map(str::to_string)
        .collect();
    events.sort();
    assert_eq!(
        events,
        [
            "closed",
            "landed",
            "main_advanced",
            "opened",
            "reverted",
            "version"
        ]
    );

    for text in [
        install_line,
        uninstall_line,
        &install_help.out,
        &uninstall_help.out,
    ] {
        let got = aigit_plugin_kit::testing::extract_config_keys(text, &["aigit."]);
        assert_eq!(got, hook_added, "mismatch in help:\n{text}");
        let got_multi = aigit_plugin_kit::testing::extract_config_keys(text, &["aigit-multi."]);
        assert!(
            got_multi.contains("aigit-multi.remote"),
            "missing aigit-multi.remote in help:\n{text}"
        );
    }

    aigit_plugin_kit::testing::assert_doc_matches_install_config(
        "docs/multi/usage.md",
        &[
            "aigit multi install <远端> [--dry-run] [--moved] [--main-only]",
            "aigit multi uninstall [--json]",
        ],
        &hook_added,
        &["aigit."],
    );
    let remote_only: std::collections::BTreeSet<String> =
        ["aigit-multi.remote".to_string()].into_iter().collect();
    aigit_plugin_kit::testing::assert_doc_matches_install_config(
        "docs/multi/usage.md",
        &[
            "aigit multi install <远端> [--dry-run] [--moved] [--main-only]",
            "aigit multi uninstall [--json]",
        ],
        &remote_only,
        &["aigit-multi."],
    );

    let off = a.multi(&["uninstall", "--json"]);
    assert_eq!(off.code, 0, "{} {}", off.out, off.err);
    let after_uninst = aigit_plugin_kit::testing::local_config_keys(&a.inner);
    let leftover: Vec<&String> = all_added
        .iter()
        .filter(|k| *k != "aigit.multi.program" && after_uninst.contains(*k))
        .collect();
    assert!(leftover.is_empty(), "uninstall left keys: {leftover:?}");
}

fn list_files(dir: &std::path::Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
