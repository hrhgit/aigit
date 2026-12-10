//! 审计报告 F-21…F-25（seq 单调、StaleLease 分类、空远端、forget 补删、locale/只读仓）回归测试。

mod common;
use common::{Cluster, MULTI, Machine, WAIT_LIMIT, wait_until, write_manifest_commit};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};

fn spawn_paused(m: &Machine, args: &[&str], pause_spec: &str, extra: &[(&str, &str)]) -> Child {
    let mut cmd = m.inner.command(MULTI, m.repo());
    cmd.args(args)
        .env("AIGIT_EXE", &m.inner.aigit)
        .env("AIGIT_NO_RUNNER", "1")
        .env("AIGIT_TEST_PAUSE", pause_spec)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra {
        cmd.env(k, v);
    }
    cmd.spawn().expect("spawn paused aigit-multi")
}

fn batch_publish(m: &Machine, prefix: &str, count: usize) -> Vec<(String, String)> {
    let git = aigit_plugin_kit::platform::git_program();
    let base = m.main_commit();
    let base_tree = m
        .inner
        .git(m.repo(), &["rev-parse", &format!("{base}^{{tree}}")]);
    let mid = m.machine_id();
    let mut created = Vec::with_capacity(count);
    let mut reqs = String::new();
    for i in 0..count {
        let cid = format!("{prefix}{i:016x}");
        let cid = cid[..32.min(cid.len())].to_string();
        let msg = format!(
            "batch {prefix} {i}\n\nAigit-Change: {cid}\nAigit-Machine: {mid} {}\n",
            m.name
        );
        let c = m.inner.exec(
            git,
            m.repo(),
            &["commit-tree", base_tree.trim(), "-p", &base],
            &[],
            Some(msg.as_bytes()),
        );
        assert_eq!(c.code, 0, "commit-tree {i}: {}", c.err);
        let oid = c.out.trim().to_string();
        reqs.push_str(
            &json!({"protocol": 2, "op": "publish", "change": cid, "commit": oid, "dir": null})
                .to_string(),
        );
        reqs.push('\n');
        created.push((cid, oid));
    }
    let out = m.inner.aigit_plain(
        m.repo(),
        &["request", "--stream"],
        &[("AIGIT_NO_RUNNER", "1")],
        Some(reqs.as_bytes()),
    );
    assert_eq!(out.code, 0, "batch publish stream: {} {}", out.out, out.err);
    created
}

#[test]
fn f21_seq_never_regresses_after_rollback_or_reinstall() {
    let cluster = Cluster::new("f21", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let a_id = a.machine_id();
    let mref = format!("refs/aigit/machines/{a_id}");

    let wa = a.connect("wa");
    a.write(&wa, "a.txt", "v1\n");
    a.publish(&wa);
    a.run_once_ok();
    let m1_oid = cluster.remote_refs()[&mref].clone();
    let seq1 = cluster.remote_manifest_json(&a_id)["seq"].as_i64().unwrap();

    // 连续改名推高 seq，乙缓存高 seq。
    for i in 1..=4 {
        a.config("aigit.machineName", &format!("alpha-{i}"));
        a.run_once_ok();
    }
    let seq_high = cluster.remote_manifest_json(&a_id)["seq"].as_i64().unwrap();
    assert!(seq_high >= seq1 + 4);
    b.run_once_ok();

    // 远端回拨至同内容旧单 M1 且甲改回原名：甲不倒退 seq，直接写出更高 seq。
    a.inner
        .git(&cluster.remote, &["update-ref", &mref, &m1_oid]);
    a.config("aigit.machineName", "alpha");
    a.run_once_ok();
    let seq_after_rb = cluster.remote_manifest_json(&a_id)["seq"].as_i64().unwrap();
    assert!(
        seq_after_rb > seq_high,
        "seq regressed: {seq_after_rb} <= {seq_high}"
    );

    let wa2 = a.connect("wa2");
    a.write(&wa2, "c2.txt", "after rollback\n");
    let c2 = a.publish(&wa2)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    b.run_once_ok();
    assert!(b.open_changes().iter().any(|x| x["id"] == c2));

    // 后半：乙手里有高出 last_event 的旧时间 seq，甲卸载+远端换空+重装后用 Unix 秒，不倒退。
    let mut old_m = cluster.remote_manifest_json(&a_id);
    old_m["seq"] = json!(1_700_000_000i64);
    let old_oid = write_manifest_commit(b, &serde_json::to_vec(&old_m).unwrap());
    b.inner.git(
        b.repo(),
        &[
            "update-ref",
            &format!("refs/aigit/remote/origin/machines/{a_id}"),
            &old_oid,
        ],
    );
    b.inner.git(
        b.repo(),
        &[
            "update-ref",
            &format!("refs/aigit/remote/origin/seen/machines/{a_id}"),
            &old_oid,
        ],
    );
    assert_eq!(a.multi(&["uninstall", "--json"]).code, 0);
    cluster.replace_remote_with_empty();
    a.install_origin();
    assert!(cluster.remote_manifest_json(&a_id)["seq"].as_i64().unwrap() > 1_700_000_000i64);
    let wa3 = a.connect("wa3");
    a.write(&wa3, "c3.txt", "after reinstall\n");
    let c3 = a.publish(&wa3)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    a.run_once_ok();
    b.run_once_ok();
    assert!(b.open_changes().iter().any(|x| x["id"] == c3));
}

#[test]
fn f22_stale_lease_classifies_forgotten_format_and_fetch_error() {
    let cluster = Cluster::new("f22", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let a_id = a.machine_id();
    let mref = format!("refs/aigit/machines/{a_id}");

    // 1. StaleLease 时远端变成高版本 format=99 -> 报 format，不返 ok: true。
    let wa = a.connect("wa");
    a.write(&wa, "a.txt", "v1\n");
    a.publish(&wa);
    let p1 = cluster.root.join("p-fmt");
    fs::create_dir_all(&p1).unwrap();
    let ch1 = spawn_paused(
        a,
        &["run", "--once", "--json"],
        &format!("before_push:2={}", p1.display()),
        &[],
    );
    wait_until("f22 fmt pause", WAIT_LIMIT, || p1.join("reached").exists());
    let fut = json!({"format": 99, "machine": a_id, "seq": 9_999_999_999i64, "written": 1_700_000_000i64});
    let fut_oid = write_manifest_commit(a, &serde_json::to_vec(&fut).unwrap());
    a.inner.git(
        &cluster.remote,
        &["fetch", "-q", a.repo().to_str().unwrap(), &fut_oid],
    );
    a.inner
        .git(&cluster.remote, &["update-ref", &mref, &fut_oid]);
    fs::write(p1.join("go"), "").unwrap();
    let out1 = aigit_plugin_kit::testing::wait_child_output("f22 fmt", ch1, WAIT_LIMIT);
    assert!(!out1.status.success());
    let j1: Value = serde_json::from_slice(&out1.stdout).unwrap();
    assert_eq!(j1["error"], "format");
    assert!(
        a.status_json()["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "format")
    );

    // 2. 恢复正常单后，StaleLease 后拉远端失败（fetch:1=offline）-> 照实报 offline，不吞错。
    cluster.delete_remote_ref(&mref);
    a.run_once_ok();
    a.write(&wa, "a.txt", "v2\n");
    a.publish(&wa);
    let p2 = cluster.root.join("p-off");
    fs::create_dir_all(&p2).unwrap();
    let ch2 = spawn_paused(
        a,
        &["run", "--once", "--json"],
        &format!("before_push:2={}", p2.display()),
        &[("AIGIT_TEST_ERRORPOINT", "fetch:1=offline")],
    );
    wait_until("f22 off pause", WAIT_LIMIT, || p2.join("reached").exists());
    b.run_once_ok();
    assert_eq!(b.multi(&["forget", "alpha", "--json"]).code, 0);
    fs::write(p2.join("go"), "").unwrap();
    let out2 = aigit_plugin_kit::testing::wait_child_output("f22 off", ch2, WAIT_LIMIT);
    assert!(!out2.status.success());
    let j2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(
        j2["error"], "offline",
        "fetch error on StaleLease must report offline: {j2}"
    );
}

#[test]
fn f23_empty_remote_skips_expired_and_missing_object_landings() {
    let cluster = Cluster::new("f23", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();
    a.config("aigit-multi.keepDays", "5");
    let a_id = a.machine_id();

    let base = a.main_commit();
    let tree = a
        .inner
        .git(a.repo(), &["rev-parse", &format!("{base}^{{tree}}")]);
    let old_ts = "1500000000 +0000";
    let git = aigit_plugin_kit::platform::git_program();
    let old_landing = a.inner.exec(
        git,
        a.repo(),
        &["commit-tree", tree.trim(), "-p", &base],
        &[("GIT_AUTHOR_DATE", old_ts), ("GIT_COMMITTER_DATE", old_ts)],
        Some(b"old expired landing\n\nAigit-Change: 1111222233334444\n"),
    );
    assert_eq!(old_landing.code, 0, "{}", old_landing.err);
    a.inner.git(
        a.repo(),
        &["update-ref", "refs/aigit/main", old_landing.out.trim()],
    );

    let wa = a.connect("wa");
    a.write(&wa, "live.txt", "live\n");
    let c_live = a.publish(&wa)["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    cluster.replace_remote_with_empty();
    let r = a.run_once_ok();
    assert_eq!(r["pushed_main"], true);
    let m = cluster.remote_manifest_json(&a_id);
    assert!(m["changes"].get(&c_live).is_some());
    assert!(
        m["landed"].as_object().unwrap().is_empty(),
        "expired/unknown landings must not resurrect: {m}"
    );
}

#[test]
fn f24_forget_partial_delete_and_rerun_sweeps_remaining_refs() {
    let cluster = Cluster::new("f24", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let created = batch_publish(b, "ff00000000000001", 155);
    b.run_once_ok();
    a.run_once_ok();

    let blocked: Vec<String> = created[149..]
        .iter()
        .map(|(c, v)| format!("refs/aigit/v/{c}/{v}"))
        .collect();
    let mut script = String::from("#!/bin/sh\ncase \"$1\" in\n");
    for r in &blocked {
        script.push_str(&format!("  \"{r}\") echo \"deny delete\" >&2; exit 1 ;;\n"));
    }
    script.push_str("esac\nexit 0\n");
    let hook = cluster.remote.join("hooks").join("update");
    aigit_plugin_kit::testing::write_exec(&hook, &script);

    let fg1 = a.multi(&["forget", "beta", "--json"]);
    assert_eq!(fg1.code, 0, "{} {}", fg1.out, fg1.err);
    assert_eq!(fg1.json["already_forgotten"], false);
    assert_eq!(fg1.json["deleted_refs"], 149);

    fs::remove_file(&hook).unwrap();
    let fg2 = a.multi(&["forget", "beta", "--json"]);
    assert_eq!(fg2.code, 0, "{} {}", fg2.out, fg2.err);
    assert_eq!(fg2.json["already_forgotten"], true);
    assert_eq!(fg2.json["name"], "beta");
    assert_eq!(fg2.json["deleted_refs"], 6);
    assert!(
        !cluster
            .remote_refs()
            .keys()
            .any(|r| r.starts_with("refs/aigit/v/"))
    );
}

struct WritableGuard(Vec<PathBuf>);
impl Drop for WritableGuard {
    fn drop(&mut self) {
        for p in self.0.iter().rev() {
            if let Ok(m) = fs::metadata(p) {
                let mut perms = m.permissions();
                perms.set_readonly(false);
                let _ = fs::set_permissions(p, perms);
            }
        }
    }
}

fn set_tree_readonly(root: &Path, guard: &mut WritableGuard) {
    let mut dirs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        dirs.push(d.clone());
        if let Ok(rd) = fs::read_dir(&d) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    stack.push(e.path());
                }
            }
        }
    }
    for d in dirs.into_iter().rev() {
        if let Ok(m) = fs::metadata(&d) {
            let mut perms = m.permissions();
            perms.set_readonly(true);
            let _ = fs::set_permissions(&d, perms);
            guard.0.push(d);
        }
    }
}

#[test]
fn f25_locale_zh_cn_readonly_bare_and_main_hook_reject() {
    let cluster = Cluster::new("f25", &["alpha"]);
    let a = &cluster.machines[0];
    a.install_origin();

    // 1. 中文 locale 下远端命令依然按英文分类。
    let bad_dir = cluster.root.join("missing.git");
    a.inner.git(
        a.repo(),
        &["remote", "set-url", "origin", bad_dir.to_str().unwrap()],
    );
    let zh = a.multi_env(
        &["run", "--once", "--json"],
        &[("LC_ALL", "zh_CN.UTF-8"), ("LANG", "zh_CN.UTF-8")],
    );
    assert_ne!(zh.code, 0);
    assert_eq!(zh.json["error"], "offline");
    a.inner.git(
        a.repo(),
        &[
            "remote",
            "set-url",
            "origin",
            cluster.remote.to_str().unwrap(),
        ],
    );

    // 2. 只读裸仓：versions=true 与 --main-only 均报 auth（非 refs_refused / ok）。
    let wa = a.connect("wa");
    a.write(&wa, "ro.txt", "ro\n");
    a.publish(&wa);
    {
        let mut guard = WritableGuard(Vec::new());
        set_tree_readonly(&cluster.remote.join("objects"), &mut guard);
        set_tree_readonly(&cluster.remote.join("refs"), &mut guard);
        let ro_ver = a.run_once();
        assert_ne!(ro_ver.code, 0);
        assert_eq!(ro_ver.json["error"], "auth");
        assert!(
            a.status_json()["alarms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x["kind"] == "auth")
        );
    }
    a.land(&wa);
    a.config("aigit-multi.versions", "false");
    {
        let mut guard = WritableGuard(Vec::new());
        set_tree_readonly(&cluster.remote.join("objects"), &mut guard);
        set_tree_readonly(&cluster.remote.join("refs"), &mut guard);
        let ro_main = a.run_once();
        assert_ne!(ro_main.code, 0);
        assert_eq!(ro_main.json["error"], "auth");
    }

    // 3. --main-only 下远端 pre-receive 钩子拒收 main：报 remote_error，不吞成 ok: true。
    let hook = cluster.remote.join("hooks").join("pre-receive");
    aigit_plugin_kit::testing::write_exec(
        &hook,
        "#!/bin/sh\necho \"branch protected\" >&2\nexit 1\n",
    );
    let rej = a.run_once();
    assert_ne!(rej.code, 0);
    assert_eq!(rej.json["error"], "remote_error");
}
