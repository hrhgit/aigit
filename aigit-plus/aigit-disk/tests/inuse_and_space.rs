//! 缓存使用信号、空间紧排序与停线、`low_space` / `clean_failed` 警报（方案第 4、5 条）。

use crate::common::{self, Lab, make_tagged_cache, set_tree_age};
use aigit_plugin_kit::platform::{self, ProcessGroupChild};
use std::fs;
use std::fs::File;
use std::process::{Command, Stdio};

struct ChildGuard(ProcessGroupChild);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill_tree();
    }
}

#[test]
fn hold_open_files_and_self_command_use_precise_cache_signals() {
    let lab = Lab::new("inuse");
    let wt = lab.connect("wt-use");
    lab.config_set("aigit-disk.idle", "10800");

    // 1. 刚写过 -> recent 挡住。
    let cache = make_tagged_cache(&wt, "target", 0, 8_192);
    let r1 = lab.disk(&["clean", "-n", "--json"]);
    assert_eq!(r1.code, 0, "{} {}", r1.out, r1.err);
    assert!(r1.json["cleaned"].as_array().unwrap().is_empty());
    assert_eq!(r1.json["kept"][0]["reason"], "recent");
    lab.config_unset("aigit-disk.idle");

    // 把缓存变旧，供占位与打开文件判断测试使用。
    set_tree_age(&cache, 20_000);

    // 2. hold 占着 -> held 挡住（连 --now 也挡住）。
    let h = lab.aigit(&wt, &["hold", "build-job", "--for", "600"]);
    assert_eq!(h["held"], true);
    let r2 = if platform::supports_process_table() {
        lab.disk(&["clean", "--now", "-n", "--json"])
    } else {
        lab.disk(&["clean", "-n", "--json"])
    };
    assert_eq!(r2.code, 0, "{} {}", r2.out, r2.err);
    assert!(r2.json["cleaned"].as_array().unwrap().is_empty());
    assert_eq!(r2.json["kept"][0]["reason"], "held");
    lab.aigit(&wt, &["hold", "--release", "build-job"]);

    if platform::supports_process_table() {
        // 3. 有进程开着缓存里的文件 -> open 挡住并列出 pid。
        let open_file = File::open(cache.join("debug/artifact.bin")).unwrap();
        let (prog, args) = platform::sleep_command(60);
        let mut holder_cmd = Command::new(&prog);
        holder_cmd
            .args(&args)
            .stdin(Stdio::from(open_file))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let holder = ChildGuard(ProcessGroupChild::spawn(&mut holder_cmd).unwrap());
        let holder_pid = holder.0.id();
        common::process_snapshot(&lab, &[holder_pid], 0);
        let r3 = lab.disk(&["clean", "--now", "-n", "--json"]);
        assert_eq!(r3.code, 0, "{} {}", r3.out, r3.err);
        assert!(r3.json["cleaned"].as_array().unwrap().is_empty());
        assert_eq!(r3.json["kept"][0]["reason"], "open");
        assert!(
            r3.json["kept"][0]["pids"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p.as_u64() == Some(u64::from(holder_pid))),
            "expected holder pid {holder_pid} in {:?}",
            r3.json["kept"][0]["pids"]
        );
        drop(holder);

        // 4. 进程只停在工作目录里、没有打开缓存文件 -> 不挡缓存清理。
        let (prog2, args2) = platform::sleep_command(60);
        let mut cwd_cmd = Command::new(&prog2);
        cwd_cmd
            .args(&args2)
            .current_dir(&wt)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let cwd_proc = ChildGuard(ProcessGroupChild::spawn(&mut cwd_cmd).unwrap());
        let cwd_pid = cwd_proc.0.id();
        common::process_snapshot(&lab, &[cwd_pid], 0);
        let r4 = lab.disk(&["clean", "--now", "-n", "--json"]);
        assert_eq!(r4.code, 0, "{} {}", r4.out, r4.err);
        assert_eq!(r4.json["cleaned"].as_array().unwrap().len(), 1);
        drop(cwd_proc);
        common::process_snapshot(&lab, &[], 0);
    }

    // 5. 在工作目录里运行 `aigit disk clean`，这条命令自己（及父进程）不算在用，照常清掉。
    let self_clean = lab.disk_in(&wt, &["clean", "--json"]);
    assert_eq!(self_clean.code, 0, "{} {}", self_clean.out, self_clean.err);
    assert_eq!(self_clean.json["cleaned"].as_array().unwrap().len(), 1);
    assert!(!cache.exists());
}

#[test]
fn tight_max_size_cleans_oldest_first_and_stops_within_limit() {
    let lab = Lab::new("maxsize");
    // 即使没有进程表，仍用 idle 规则支持的旧缓存验证容量处理。
    lab.config_set("aigit-disk.idle", "200");
    let wt1 = lab.connect("wt1");
    let wt2 = lab.connect("wt2");
    let wt3 = lab.connect("wt3");

    // 三块都在 idle 内（刚写过）、没人在用，按新旧拉开：wt1 最旧，wt2 居中，wt3 最新。
    let c1 = make_tagged_cache(&wt1, "target", 300, 65_536);
    let c2 = make_tagged_cache(&wt2, "target", 150, 65_536);
    let c3 = make_tagged_cache(&wt3, "target", 30, 65_536);
    let c1_path = c1.canonicalize().unwrap().to_string_lossy().into_owned();

    // 先量每块实际大小，把 maxSize 设在“两块之和”到“三块之和”之间：清掉最旧一块就够！
    let du = lab.disk(&["du", "--json"]).json;
    let total_caches = du["totals"]["caches"].as_u64().unwrap();
    let per_block = total_caches / 3;
    let limit = total_caches - (per_block / 2);
    lab.config_set("aigit-disk.maxSize", &limit.to_string());

    // 先验证 clean -n 预测只清最旧的一块 wt1。
    let dry = lab.disk(&["clean", "-n", "--json"]).json;
    assert_eq!(dry["cleaned"].as_array().unwrap().len(), 1, "{dry}");
    assert_eq!(dry["cleaned"][0]["path"], c1_path);
    assert_eq!(dry["kept"].as_array().unwrap().len(), 2);
    assert_eq!(dry["tight"], false);

    // 真跑 clean：只清 wt1，wt2 和 wt3 保留且原因是 recent。
    let res = lab.disk(&["clean", "--json"]).json;
    assert_eq!(res["cleaned"].as_array().unwrap().len(), 1, "{res}");
    assert_eq!(res["cleaned"][0]["path"], c1_path);
    assert_eq!(res["tight"], false);
    assert_eq!(res["exhausted"], false);
    assert!(!c1.exists());
    assert!(c2.exists());
    assert!(c3.exists());
    for k in res["kept"].as_array().unwrap() {
        assert_eq!(k["reason"], "recent");
    }

    // --now 会把剩下两块 recent 缓存也清掉，但无进程表的平台会明确拒绝。
    if platform::supports_process_table() {
        let now_res = lab.disk(&["clean", "--now", "--json"]).json;
        assert_eq!(now_res["cleaned"].as_array().unwrap().len(), 2, "{now_res}");
        assert!(!c2.exists());
        assert!(!c3.exists());
    } else {
        let now_res = lab.disk(&["clean", "--now", "--json"]);
        assert_ne!(now_res.code, 0, "{}", now_res.out);
        assert_eq!(now_res.json["error"], "unsupported", "{}", now_res.out);
        assert!(c2.exists());
        assert!(c3.exists());
    }
}

#[test]
fn low_space_alarm_triggers_when_exhausted_and_clears_when_condition_gone() {
    let lab = Lab::new("low-space");
    lab.install();
    let wt = lab.connect("wt-hold");
    let _c = make_tagged_cache(&wt, "target", 20_000, 32_768);

    // minFree=100% 让空间必紧；hold 占着唯一缓存让无可清理。
    lab.config_set("aigit-disk.minFree", "100%");
    lab.aigit(&wt, &["hold", "busy", "--for", "600"]);

    let res = lab.disk(&["clean", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["tight"], true);
    assert_eq!(res.json["exhausted"], true);
    assert!(res.json["cleaned"].as_array().unwrap().is_empty());

    // status --json 报 low_space 警报（不含插件名），且 aigit status --json 也汇总到。
    let st = lab.disk(&["status", "--json"]).json;
    let alarms = st["alarms"].as_array().unwrap();
    assert_eq!(alarms.len(), 1, "{st}");
    assert_eq!(alarms[0]["kind"], "low_space");
    let text = alarms[0]["text"].as_str().unwrap();
    assert!(
        !text.starts_with("aigit-disk"),
        "text must not repeat plugin name prefix: {text}"
    );
    assert!(text.contains("100%") && text.contains("target"), "{text}");
    assert!(alarms[0]["since"].as_i64().unwrap() > 0);

    let core_st = lab.aigit(&lab.repo(), &["status"]);
    let disk_entry = core_st["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "disk")
        .expect("disk in aigit status plugins");
    assert_eq!(disk_entry["ok"], true, "{disk_entry}");
    assert_eq!(disk_entry["alarm_count"], 1, "{disk_entry}");

    // 去掉紧条件（minFree=0%）：不重跑 clean，status 现算即撤掉 low_space。
    lab.config_set("aigit-disk.minFree", "0%");
    let st2 = lab.disk(&["status", "--json"]).json;
    assert_eq!(st2["alarms"].as_array().unwrap().len(), 0, "{st2}");
}

#[cfg(unix)]
#[test]
fn clean_failed_alarm_after_three_consecutive_failures_and_clears_after_fix() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let lab = Lab::new("clean-failed");
    let wt = lab.connect("wt-ro");
    // 在 sub/ 下放一个被跟踪文件，使 git 把 sub/target/ 当作被忽略候选目录。
    lab.write(&wt, "sub/keep.txt", "tracked\n");
    lab.git(&wt, &["add", "sub/keep.txt"]);
    let sub = wt.join("sub");
    let cache = make_tagged_cache(&wt, "sub/target", 20_000, 8_192);

    fs::set_permissions(&sub, fs::Permissions::from_mode(0o555)).unwrap();
    struct RestorePerm(std::path::PathBuf);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }
    let _guard = RestorePerm(sub.clone());

    // 若当前用户可绕过 0555（例如 root），跳过此权限模拟。
    if fs::File::create(sub.join("probe")).is_ok() {
        let _ = fs::remove_file(sub.join("probe"));
        return;
    }

    // 第 1、2 圈失败：还没到 3 圈，不出 clean_failed。
    for round in 1..=2 {
        let r = lab.disk(&["clean", "--json"]).json;
        assert_eq!(
            r["failed"].as_array().unwrap().len(),
            1,
            "round {round}: {r}"
        );
        let st = lab.disk(&["status", "--json"]).json;
        assert!(
            !st["alarms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["kind"] == "clean_failed"),
            "round {round} should not alarm yet: {st}"
        );
    }

    // 第 3 圈失败：出 clean_failed 且带 dir。
    let r3 = lab.disk(&["clean", "--json"]).json;
    assert_eq!(r3["failed"].as_array().unwrap().len(), 1, "{r3}");
    let st3 = lab.disk(&["status", "--json"]).json;
    let cf = st3["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "clean_failed")
        .expect("clean_failed alarm after 3 failures");
    assert!(cf["dir"].as_str().unwrap().ends_with("wt-ro"), "{cf}");
    assert!(cache.exists());

    // 恢复权限后再清一圈：删成功，clean_failed 警报撤掉。
    fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
    let r4 = lab.disk(&["clean", "--json"]).json;
    assert_eq!(r4["cleaned"].as_array().unwrap().len(), 1, "{r4}");
    assert!(!cache.exists());
    let st4 = lab.disk(&["status", "--json"]).json;
    assert!(
        !st4["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "clean_failed"),
        "clean_failed should clear after deletion: {st4}"
    );
}

#[test]
fn low_space_alarm_distinguishes_budget_pressure_from_free_space() {
    let lab = Lab::new("alarm-triggers");
    let wt = lab.connect("held");
    make_tagged_cache(&wt, "target", 20_000, 8192);
    lab.aigit(&wt, &["hold", "busy", "--for", "600"]);
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.maxSize", "1k");
    let clean = lab.disk(&["clean", "--json"]);
    assert_eq!(clean.json["exhausted"], true, "{}", clean.out);
    let log = fs::read_to_string(lab.data_dir().join("disk/sweep.log")).unwrap();
    let record: serde_json::Value = serde_json::from_str(log.trim()).unwrap();
    assert_eq!(record["kept"]["held"], 1);
    assert_eq!(record["cleaned"], 0);
    assert_eq!(record["freed"], 0);
    assert!(record["elapsed_ms"].is_u64());

    let state_path = lab.data_dir().join("disk/state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["last"]["time"] = serde_json::json!(state["last"]["time"].as_i64().unwrap() - 3600);
    fs::write(state_path, state.to_string()).unwrap();

    for (min_free, max_size, triggers) in [
        ("0%", "1k", serde_json::json!(["max_size"])),
        ("100%", "1k", serde_json::json!(["min_free", "max_size"])),
        ("100%", "1g", serde_json::json!(["min_free"])),
    ] {
        lab.config_set("aigit-disk.minFree", min_free);
        lab.config_set("aigit-disk.maxSize", max_size);
        let row = &lab.disk(&["status", "--json"]).json["alarms"][0];
        assert_eq!(row["kind"], "low_space", "{row}");
        assert_eq!(row["triggers"], triggers, "{row}");
        let text = row["text"].as_str().unwrap();
        assert_eq!(text.contains("磁盘空间不足"), min_free == "100%", "{text}");
        assert_eq!(text.contains("缓存合计"), max_size == "1k", "{text}");
        assert!(text.contains("剩余") && text.contains("前看到"), "{text}");
    }
}
