//! `install` / `uninstall`、事件订阅、`--help` 一致性、只读 `status`（第 10 条）与非法配置报错。

use crate::common::{self, DISK, Lab, TestRepo};
use aigit_plugin_kit::platform;
use serde_json::json;

#[test]
fn install_uninstall_idempotent_and_subscribes_events() {
    let lab = Lab::new("install");

    // 没装时 status 给 installed: false，且不写任何文件。
    let pre = lab.disk(&["status", "--json"]);
    assert_eq!(pre.code, 0, "{} {}", pre.out, pre.err);
    assert_eq!(pre.json["ok"], true);
    assert_eq!(pre.json["installed"], false);
    assert_eq!(pre.json["auto"]["on"], false);
    assert!(pre.json["auto"]["why"].is_string());
    assert_eq!(pre.json["alarms"], json!([]));
    assert_eq!(pre.json["held"], json!([]));
    assert!(!lab.data_dir().join("disk").exists());

    // 首次安装。
    let inst = lab.install();
    assert_eq!(inst["installed"], true);
    assert_eq!(inst["changed"], true);

    // 幂等重装。
    let again = lab.install();
    assert_eq!(again["installed"], true);
    assert_eq!(again["changed"], false);

    assert_eq!(
        lab.git(&lab.repo(), &["config", "--get-all", "aigit.onEvent"]),
        "disk"
    );
    assert_eq!(
        lab.git(&lab.repo(), &["config", "--get-all", "aigit.status"]),
        "disk"
    );
    let mut events: Vec<String> = lab
        .git(&lab.repo(), &["config", "--get-all", "aigit.disk.events"])
        .lines()
        .map(str::to_string)
        .collect();
    events.sort();
    assert_eq!(events, ["closed", "dir_connected", "landed", "version"]);

    let st = lab.disk(&["status", "--json"]).json;
    assert_eq!(st["installed"], true);
    if platform::supports_process_table() {
        assert_eq!(st["auto"]["on"], true);
        assert!(st["auto"]["why"].is_null());
    } else {
        assert_eq!(st["auto"]["on"], false);
        assert!(st["auto"]["why"].as_str().unwrap().contains("进程"));
    }

    // 卸载后全部撤干净。
    let off = lab.disk(&["uninstall", "--json"]);
    assert_eq!(off.code, 0, "{} {}", off.out, off.err);
    assert_eq!(off.json["installed"], false);
    assert_eq!(off.json["changed"], true);
    let off2 = lab.disk(&["uninstall", "--json"]);
    assert_eq!(off2.json["changed"], false);
    assert_ne!(
        lab.git_try(&lab.repo(), &["config", "--get-all", "aigit.disk.events"])
            .code,
        0
    );
    assert_eq!(lab.disk(&["status", "--json"]).json["installed"], false);

    // `--json` 写在插件名前面也能交给插件。
    let r = lab.run(&lab.repo(), &["--json", "disk", "install"], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["changed"], true);

    // 只撤掉 aigit.status：status 必须报登记不全并指出缺少 aigit.status 与补齐命令。
    lab.aigit(&lab.repo(), &["plugin", "remove", "disk", "--status"]);
    let partial = lab.disk(&["status", "--json"]).json;
    assert_eq!(partial["installed"], false, "{partial}");
    assert_eq!(partial["registration"]["any"], true, "{partial}");
    assert_eq!(
        partial["registration"]["missing"],
        json!(["aigit.status"]),
        "{partial}"
    );
    let partial_txt = lab.disk(&["status"]).out;
    assert!(
        partial_txt.contains("登记不全")
            && partial_txt.contains("aigit.status")
            && partial_txt.contains("aigit disk install"),
        "{partial_txt}"
    );
}

#[test]
fn status_is_strictly_readonly_without_data_dir_or_lock() {
    let repo = TestRepo::new("aigit-disk-it", "status-ro", DISK);
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    assert!(!repo.data_dir().exists());

    let r = repo.exec(DISK, &repo.repo, &["status", "--json"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true);
    assert_eq!(r.json["installed"], false);
    assert!(r.json["free"].as_array().is_some_and(|a| !a.is_empty()));
    assert!(
        !repo.data_dir().exists(),
        "readonly status must not create .git/aigit"
    );

    // 即使 .git/aigit 已存在，也不得建 disk/ 目录或锁文件。
    std::fs::create_dir_all(repo.data_dir()).unwrap();
    let r2 = repo.exec(DISK, &repo.repo, &["status", "--json"], &[], None);
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert_eq!(std::fs::read_dir(repo.data_dir()).unwrap().count(), 0);
}

#[test]
fn help_hides_sweep_and_matches_install_config() {
    let repo = TestRepo::new("aigit-disk-it", "help-reg", DISK);
    repo.link_bin(DISK, "aigit-disk");
    repo.write(&repo.repo, "README.md", "# demo\n");
    repo.git(&repo.repo, &["add", "-A"]);
    repo.git(&repo.repo, &["commit", "-q", "-m", "init"]);
    repo.init_aigit();

    let help = repo.exec(DISK, &repo.repo, &["--help"], &[], None);
    assert_eq!(help.code, 0);
    assert!(
        !help.out.contains("sweep"),
        "内部命令 sweep 不应出现在 --help 中:\n{}",
        help.out
    );
    assert!(
        !help.out.contains("dedup"),
        "未实现的 dedup 不应留空壳命令:\n{}",
        help.out
    );
    assert!(
        help.out.contains("prune"),
        "prune 命令应出现在 --help 中:\n{}",
        help.out
    );

    let added = aigit_plugin_kit::testing::assert_help_matches_install_config(
        &repo,
        DISK,
        Some("disk"),
        &["aigit."],
    );
    aigit_plugin_kit::testing::assert_doc_matches_install_config(
        "docs/plus/disk/README.md",
        &["aigit disk install"],
        &added,
        &["aigit."],
    );
}

#[test]
fn invalid_config_fails_with_config_error_code() {
    let lab = Lab::new("bad-cfg");
    for (key, val) in [
        ("aigit-disk.idle", "not-a-number"),
        ("aigit-disk.interval", "-5"),
        ("aigit-disk.minFree", "150%"),
        ("aigit-disk.maxSize", "10tb"),
        ("aigit-disk.auto", "sometimes"),
        ("aigit-disk.pruneExpire", "not-a-duration"),
    ] {
        lab.config_set(key, val);
        let r = lab.disk(&["status", "--json"]);
        assert_ne!(r.code, 0, "{key}={val} should fail");
        assert_eq!(r.json["ok"], false, "{key}={val}: {}", r.out);
        assert_eq!(r.json["error"], "config", "{key}={val}: {}", r.out);
        let msg = r.json["message"].as_str().unwrap_or("");
        assert!(
            msg.to_ascii_lowercase().contains(&key.to_ascii_lowercase()) && msg.contains(val),
            "error must name key and value: {msg}"
        );
        lab.config_unset(key);
    }
}

#[test]
fn du_hides_skipped_procs_note_by_default_and_keeps_it_in_verbose_and_json() {
    let lab = Lab::new("du-verbose");
    common::process_snapshot(&lab, &[], 3);
    let plain = lab.disk(&["du"]);
    assert_eq!(plain.code, 0, "{} {}", plain.out, plain.err);
    assert!(
        !plain.out.contains("信息未能完整读取"),
        "默认 du 文本不应打印进程表部分缺项提示：\n{}",
        plain.out
    );

    let verbose = lab.disk(&["du", "--verbose"]);
    assert_eq!(verbose.code, 0, "{} {}", verbose.out, verbose.err);
    let json_res = lab.disk(&["du", "--json"]);
    assert_eq!(json_res.code, 0, "{} {}", json_res.out, json_res.err);
    assert!(json_res.json["notes"].is_array(), "{}", json_res.out);
    if cfg!(debug_assertions) && platform::supports_process_table() {
        assert_eq!(json_res.json["skipped_procs"], 3);
    }
    if let Some(n) = json_res.json["skipped_procs"].as_u64()
        && n > 0
    {
        assert!(
            json_res.json["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str().is_some_and(|s| s.contains("信息未能完整读取"))),
            "--json 的 notes 应照实带出进程表部分缺项数：{}",
            json_res.out
        );
        assert!(
            verbose.out.contains("信息未能完整读取"),
            "--verbose 文本应照实打印进程表部分缺项数：\n{}",
            verbose.out
        );
    }
}
