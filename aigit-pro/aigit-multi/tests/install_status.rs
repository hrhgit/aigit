//! `install` / `uninstall`（场景 18、22 的一半）、只读 `status`、非法配置报错与 `--help` 一致性。

use crate::common::{self, Cluster, MULTI, TestRepo, WAIT_LIMIT, collect_git_trace};
use std::collections::BTreeSet;
use std::fs;
use std::time::{Duration, Instant};

#[test]
fn install_dry_run_writes_nothing_and_rerun_is_idempotent() {
    let cluster = Cluster::new_with_remote_main("inst-dry", &["a"], false);
    let a = &cluster.machines[0];

    let cfg_before = aigit_plugin_kit::testing::local_config_keys(&a.inner);
    let dry = a.multi(&["install", "origin", "--dry-run", "--json"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["ok"], true);
    assert_eq!(dry.json["dry_run"], true);
    assert_eq!(dry.json["installed"], false);
    assert_eq!(dry.json["changed"], false);
    assert_eq!(dry.json["notices"].as_array().unwrap().len(), 2);
    assert!(cluster.remote_refs().is_empty(), "dry-run must not push");
    assert!(!a.data_dir().join("multi").exists());
    assert_eq!(
        aigit_plugin_kit::testing::local_config_keys(&a.inner),
        cfg_before
    );
    assert_eq!(a.status_json()["installed"], false);

    for (flag, versions, drafts) in [
        ("--main-only", false, false),
        ("--no-drafts", true, false),
        ("--drafts", true, true),
    ] {
        let preview = a.multi(&["install", "origin", flag, "--dry-run", "--json"]);
        assert_eq!(preview.code, 0, "{flag} {}", preview.err);
        assert_eq!(preview.json["versions"], versions, "{flag}");
        assert_eq!(preview.json["drafts"], drafts, "{flag}");
        let actions = preview.json["actions"].to_string();
        assert!(
            actions.contains(&format!("aigit-multi.versions = {versions}")),
            "{actions}"
        );
        assert_eq!(actions.matches("aigit-multi.versions = ").count(), 1);
    }
    assert_eq!(
        aigit_plugin_kit::testing::local_config_keys(&a.inner),
        cfg_before
    );

    // 首次真正安装。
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

    // 重跑 install 幂等（changed == false）；换 --main-only 时 changed == true（F-33）。
    let again = a.multi(&["install", "origin", "--json"]);
    assert_eq!(again.code, 0, "{} {}", again.out, again.err);
    assert_eq!(again.json["installed"], true);
    assert_eq!(again.json["changed"], false);

    let switch_mode = a.multi(&["install", "origin", "--main-only", "--json"]);
    assert_eq!(
        switch_mode.code, 0,
        "{} {}",
        switch_mode.out, switch_mode.err
    );
    assert_eq!(switch_mode.json["changed"], true);
    assert_eq!(switch_mode.json["versions"], false);
    // 刷新沿用仅主干，显式切换 --drafts 后重新共享草稿。
    let refresh = a.multi(&["install", "origin", "--json"]);
    assert_eq!(refresh.code, 0, "{refresh:?}");
    assert_eq!(refresh.json["versions"], false);
    assert_eq!(refresh.json["changed"], false);
    let back_full = a.multi(&["install", "origin", "--drafts", "--json"]);
    assert_eq!(back_full.code, 0, "{} {}", back_full.out, back_full.err);
    assert_eq!(back_full.json["changed"], true);
    assert_eq!(back_full.json["drafts"], true);

    // 卸载后撤干净，multi/ 整个目录删除，本机中心和主干不动。
    let main_before = a.main_commit();
    let off = a.multi(&["uninstall", "--json"]);
    assert_eq!(off.code, 0, "{} {}", off.out, off.err);
    assert_eq!(off.json["ok"], true);
    assert_eq!(off.json["installed"], false);
    assert_eq!(off.json["still"], serde_json::json!([]));
    assert_eq!(off.json["remote_cleaned"], true);
    assert_eq!(a.main_commit(), main_before);
    assert!(!a.data_dir().join("multi").exists());
    assert_eq!(a.status_json()["installed"], false);
}

#[test]
fn install_warns_before_first_push_and_keeps_json_stdout_clean() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let cluster = Cluster::new_with_remote_main("inst-notice-order", &["a"], false);
    let a = &cluster.machines[0];
    let entered = cluster.root.join("push-entered");
    let release = cluster.root.join("push-release");
    let hook = cluster.remote.join("hooks/pre-receive");
    fs::write(
        &hook,
        format!(
            "#!/bin/sh\n: > '{}'\nwhile [ ! -f '{}' ]; do sleep 0.01; done\n",
            entered.display(),
            release.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut command = a.inner.command(MULTI, a.repo());
    command
        .args(["install", "origin", "--json"])
        .env("AIGIT_NO_RUNNER", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut notice = String::new();
    let notice_before_push = match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(line) => {
            notice = line;
            true
        }
        Err(_) => false,
    };
    let deadline = Instant::now() + WAIT_LIMIT;
    while !entered.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let push_started = entered.exists();

    // Always release the temporary receiver, including when the notice regresses.
    fs::write(&release, "continue\n").unwrap();
    let output = child.wait_with_output().unwrap();
    reader.join().unwrap();
    a.stop_sync();

    assert!(
        push_started,
        "the first push never reached the gated receiver"
    );
    assert!(
        notice_before_push && notice.contains("正在做的内容") && notice.contains("会推到远端"),
        "the sharing notice must be available before the receiver is released: {notice:?}"
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .expect("--json stdout must contain only the final JSON object");
    assert_eq!(json["ok"], true);
    assert_eq!(json["notices"].as_array().unwrap().len(), 2);
}

#[test]
fn install_stops_at_each_error_step_with_exact_codes_and_step_numbers() {
    let cluster = Cluster::new("inst-err", &["a"]);
    let a = &cluster.machines[0];

    // 步骤 1：配置写坏时最先停下，什么都没写（F-28）。
    a.config("aigit-multi.pollInterval", "bad");
    let bad_cfg = a.multi(&["install", "origin", "--json"]);
    assert_ne!(bad_cfg.code, 0);
    assert_eq!(bad_cfg.json["error"], "config");
    assert!(bad_cfg.json["message"].as_str().unwrap().contains("步骤 1"));
    assert_eq!(
        a.inner
            .git_try(a.repo(), &["config", "--get", "aigit-multi.remote"])
            .code,
        1
    );
    a.config_unset("aigit-multi.pollInterval");

    // 步骤 2：给地址报 usage，未知远端名报 remote_not_found，连不上报 offline。
    let bad_url = a.multi(&["install", cluster.remote.to_str().unwrap(), "--json"]);
    assert_ne!(bad_url.code, 0);
    assert_eq!(bad_url.json["error"], "usage");
    assert!(bad_url.json["message"].as_str().unwrap().contains("步骤 2"));
    assert!(
        bad_url.json["message"]
            .as_str()
            .unwrap()
            .contains("git remote add")
    );

    let unknown = a.multi(&["install", "no_such_remote", "--json"]);
    assert_ne!(unknown.code, 0);
    assert_eq!(unknown.json["error"], "remote_not_found");
    assert!(unknown.json["message"].as_str().unwrap().contains("步骤 2"));

    a.inner.git(
        a.repo(),
        &["remote", "add", "broken", "/no/such/aigit/remote"],
    );
    let off = a.multi(&["install", "broken", "--json"]);
    assert_ne!(off.code, 0);
    assert_eq!(off.json["error"], "offline");
    assert!(off.json["message"].as_str().unwrap().contains("步骤 2"));
    assert_eq!(a.status_json()["installed"], false);

    // 步骤 3：历史不相干报 unrelated。
    let other_bare = make_unrelated_bare(&cluster, a);
    a.inner.git(
        a.repo(),
        &["remote", "add", "unrel", other_bare.to_str().unwrap()],
    );
    let unrel = a.multi(&["install", "unrel", "--json"]);
    assert_ne!(unrel.code, 0);
    assert_eq!(unrel.json["error"], "unrelated");
    assert!(unrel.json["message"].as_str().unwrap().contains("步骤 3"));
    assert_eq!(a.status_json()["installed"], false);

    // 步骤 5：远端不收 refs/aigit/*，由第一轮照常报 refs_refused，install 标出步骤 5。
    cluster.install_reject_aigit_refs_hook();
    let refused = a.multi(&["install", "origin", "--json"]);
    assert_ne!(refused.code, 0);
    assert_eq!(refused.json["error"], "refs_refused");
    assert!(refused.json["message"].as_str().unwrap().contains("步骤 5"));
    assert_eq!(
        a.status_json()["running"],
        true,
        "已登记的同步由常驻程序继续重试"
    );
    // 后台的同步程序也在跑自己的一轮，等它把结果写下。
    crate::common::wait_until("报出远端拒收", crate::common::WAIT_LIMIT, || {
        a.status_json()["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "refs_refused")
    });
}

#[test]
fn install_handles_stale_program_multivalue_global_versions_and_github_interval() {
    let cluster = Cluster::new("inst-edge", &["a"]);
    let a = &cluster.machines[0];

    // 1. 登记的程序路径失效 + 配置键多值：直接跑当前 aigit-multi install 应重新登记并成功（F-28）。
    a.config("aigit.multi.registered", "/no/such/deleted/aigit-multi");
    a.inner.git(
        a.repo(),
        &["config", "--add", "aigit-multi.remote", "origin"],
    );
    a.inner.git(
        a.repo(),
        &["config", "--add", "aigit-multi.remote", "origin"],
    );
    let aigit_exe = a.inner.aigit.to_string_lossy().into_owned();
    let fixed = a.inner.exec(
        MULTI,
        a.repo(),
        &["install", "origin", "--json"],
        &[("AIGIT_EXE", aigit_exe.as_str()), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(fixed.code, 0, "{} {}", fixed.out, fixed.err);
    let recorded = a.inner.git(a.repo(), &["config", "aigit.multi.registered"]);
    assert!(
        std::path::Path::new(&recorded).is_file(),
        "recorded={recorded}"
    );
    let expected_bin = a.inner.root.join("bin").join(if cfg!(windows) {
        "aigit-multi.exe"
    } else {
        "aigit-multi"
    });
    assert_eq!(
        std::path::Path::new(&recorded),
        expected_bin,
        "repairing stale program must keep PATH/symlink location instead of current_exe()"
    );

    // 2. 全局 aigit-multi.versions=false 时，不带 --main-only 安装照实报 versions: false（F-28）。
    a.inner
        .append_gitconfig("[aigit-multi]\n\tversions = false\n");
    let g_off = a.multi(&["install", "origin", "--json"]);
    assert_eq!(g_off.code, 0, "{} {}", g_off.out, g_off.err);
    assert_eq!(g_off.json["versions"], false);
    assert_eq!(a.status_json()["versions"], false);

    // 3. github.com 首次自动写 pushInterval=30，用户改 60 后重跑不覆盖（F-33）。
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

    a.config("aigit-multi.pushInterval", "60");
    let gh_again = a.multi(&["install", "gh", "--json"]);
    assert_eq!(gh_again.code, 0, "{} {}", gh_again.out, gh_again.err);
    assert!(gh_again.json["github_push_interval"].is_null());
    assert_eq!(
        a.inner
            .git(a.repo(), &["config", "aigit-multi.pushInterval"]),
        "60"
    );
}

#[test]
fn install_main_only_and_then_enable_versions() {
    let cluster = Cluster::new("main-only", &["a"]);
    let a = &cluster.machines[0];
    let wt = a.connect("w1");
    a.write(&wt, "README.md", "# edited\n");
    let cid = a.publish(&wt)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let inst = a.multi(&["install", "origin", "--main-only", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    assert_eq!(inst.json["versions"], false);
    assert!(inst.json["notices"].as_array().unwrap().is_empty());
    let refs = cluster.remote_refs();
    assert_eq!(refs.len(), 1, "only main should exist: {refs:?}");
    assert!(refs.contains_key("refs/heads/main"));

    let st = a.status_json();
    assert_eq!(st["versions"], false);
    assert!(!aigit_multi::status::render(&st).contains("台"));

    a.stop_sync();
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
}

#[test]
fn status_is_readonly_fast_and_never_touches_remote() {
    let repo = TestRepo::new("aigit-multi-ro", "uninit", MULTI);
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    assert!(!repo.data_dir().exists());

    // 未初始化中心、未安装：经 main 请求识别 not_initialized，不建 .git/aigit。
    let aigit_exe = repo.aigit.to_string_lossy().into_owned();
    let pre = repo.exec(
        MULTI,
        &repo.repo,
        &["status", "--json"],
        &[("AIGIT_EXE", aigit_exe.as_str())],
        None,
    );
    assert_eq!(pre.code, 0, "{} {}", pre.out, pre.err);
    assert_eq!(pre.json["ok"], true);
    assert_eq!(pre.json["installed"], false);
    assert!(pre.json["trunk"].is_null());
    assert!(!repo.data_dir().exists());

    // 已安装但远端不可达：0 次远端 git 调用、不新增文件。
    let cluster = Cluster::new("ro-offline", &["a"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.inner.git(
        a.repo(),
        &["remote", "set-url", "origin", "/no/such/path/nowhere"],
    );

    let before = list_files(&a.data_dir().join("multi"));
    let trace_dir = cluster.root.join("trace-status");
    fs::create_dir_all(&trace_dir).unwrap();
    let start = Instant::now();
    let st_out = a.multi_env(
        &["status", "--json"],
        &[("GIT_TRACE2_EVENT", trace_dir.to_str().unwrap())],
    );
    assert_eq!(st_out.code, 0, "{} {}", st_out.out, st_out.err);
    assert!(start.elapsed() < Duration::from_secs(15));
    assert_eq!(st_out.json["ok"], true);
    assert_eq!(st_out.json["installed"], true);
    assert_eq!(before, list_files(&a.data_dir().join("multi")));
    let gits = collect_git_trace(&trace_dir);
    assert!(
        !gits
            .iter()
            .any(|g| matches!(g.as_str(), "ls-remote" | "fetch" | "push")),
        "status must never run remote git commands: {gits:?}"
    );
}

#[test]
fn invalid_config_fails_with_config_error_code() {
    let cluster = Cluster::new("bad-cfg", &["a"]);
    let a = &cluster.machines[0];
    for (key, val) in [
        ("aigit-multi.remote", ""),
        ("aigit-multi.remote", "has space"),
        ("aigit-multi.paused", "maybe"),
        ("aigit-multi.versions", "sometimes"),
        ("aigit-multi.pollInterval", "-1"),
        ("aigit-multi.pushInterval", "2s"),
        ("aigit-multi.idleExit", "abc"),
        ("aigit-multi.keepDays", "-7"),
        ("aigit-multi.staleDays", "30d"),
        ("aigit-multi.alarmAfter", "-1"),
        ("aigit-multi.alarmAfter", "10m"),
        ("aigit-multi.remoteTimeout", "-1"),
        ("aigit-multi.remoteTimeout", "2m"),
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

    let (all_added, hook_added) = assert_install_config_and_events(a);
    assert_help_texts_match(a, &hook_added);
    assert_usage_doc_matches(&hook_added);

    let off = a.multi(&["uninstall", "--json"]);
    assert_eq!(off.code, 0, "{} {}", off.out, off.err);
    let after_uninst = aigit_plugin_kit::testing::local_config_keys(&a.inner);
    let leftover: Vec<&String> = all_added
        .iter()
        .filter(|k| after_uninst.contains(*k))
        .collect();
    assert!(leftover.is_empty(), "uninstall left keys: {leftover:?}");
}

fn assert_install_config_and_events(a: &common::Machine) -> (BTreeSet<String>, BTreeSet<String>) {
    let before = aigit_plugin_kit::testing::local_config_keys(&a.inner);
    let inst = a.multi(&["install", "origin", "--json"]);
    assert_eq!(inst.code, 0, "{} {}", inst.out, inst.err);
    let after = aigit_plugin_kit::testing::local_config_keys(&a.inner);

    let all_added: BTreeSet<String> = after.difference(&before).cloned().collect();
    let hook_added: BTreeSet<String> = all_added
        .iter()
        .filter(|k| {
            k.starts_with("aigit.") && *k != "aigit.multi.registered" && *k != "aigit.multi.events"
        })
        .cloned()
        .collect();
    assert_eq!(
        hook_added,
        ["aigit.onevent", "aigit.status", "aigit.daemon.multi"]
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
    (all_added, hook_added)
}

fn assert_help_texts_match(a: &common::Machine, hook_added: &BTreeSet<String>) {
    let top_help = a.inner.exec(MULTI, a.repo(), &["--help"], &[], None);
    assert_eq!(top_help.code, 0);
    assert!(top_help.out.contains("wait "));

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
    for option in ["--also", "--notify", "--main-only"] {
        assert!(install_help.out.contains(option), "{}", install_help.out);
    }
    assert_eq!(uninstall_help.code, 0);

    for text in [
        install_line,
        uninstall_line,
        &install_help.out,
        &uninstall_help.out,
    ] {
        let got = aigit_plugin_kit::testing::extract_config_keys(text, &["aigit."]);
        assert_eq!(&got, hook_added, "mismatch in help:\n{text}");
        let got_multi = aigit_plugin_kit::testing::extract_config_keys(text, &["aigit-multi."]);
        assert!(got_multi.contains("aigit-multi.remote"), "help:\n{text}");
    }
}

fn assert_usage_doc_matches(hook_added: &BTreeSet<String>) {
    let cmds = [
        "aigit multi install <远端> [--dry-run] [--moved] [--main-only]",
        "aigit multi uninstall [--json]",
    ];
    aigit_plugin_kit::testing::assert_doc_matches_install_config(
        "docs/multi/usage.md",
        &cmds,
        hook_added,
        &["aigit."],
    );
    let remote_only: BTreeSet<String> = ["aigit-multi.remote".to_string()].into_iter().collect();
    aigit_plugin_kit::testing::assert_doc_matches_install_config(
        "docs/multi/usage.md",
        &cmds,
        &remote_only,
        &["aigit-multi."],
    );
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap();
    let usage = fs::read_to_string(root.join("docs/multi/usage.md")).unwrap();
    for key in [
        "aigit-multi.remote",
        "aigit-multi.paused",
        "aigit-multi.versions",
        "aigit-multi.pollInterval",
        "aigit-multi.pushInterval",
        "aigit-multi.idleExit",
        "aigit-multi.keepDays",
        "aigit-multi.staleDays",
        "aigit-multi.alarmAfter",
        "aigit-multi.remoteTimeout",
    ] {
        assert!(usage.contains(key), "docs/multi/usage.md missing {key}");
    }
}

fn make_unrelated_bare(cluster: &Cluster, a: &common::Machine) -> std::path::PathBuf {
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
    other_bare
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
