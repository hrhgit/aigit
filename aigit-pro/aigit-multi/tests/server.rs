//! 用真实 Git 接收钩子检查快进、拒收后往前修、SSH 登记身份和卸载。
use crate::common::{Cluster, MULTI, Machine, has_alarm};
use aigit_plugin_kit::testing::{RunOut, build_bin};
use std::fs;
use std::path::Path;

fn server() -> std::path::PathBuf {
    build_bin(Path::new(MULTI), "aigit-server", "aigit-server")
}

fn setup(m: &Machine, dir: &Path, args: &[&str]) -> RunOut {
    let mut all = vec!["setup", dir.to_str().unwrap(), "--json"];
    all.extend_from_slice(args);
    m.inner.exec(server(), m.repo(), &all, &[], None)
}

#[test]
fn server_preview_create_repeat_protect_main_and_keep_edited_hooks() {
    let c = Cluster::new("server-setup", &["one"]);
    let m = &c.machines[0];
    let dir = c.root.join("new bare.git");
    let dry = setup(m, &dir, &["--dry-run"]);
    assert_eq!(dry.code, 0, "{dry:?}");
    assert_eq!(dry.json["create"], true);
    assert!(!dir.exists());
    let created = setup(m, &dir, &[]);
    assert_eq!(created.code, 0, "{created:?}");
    assert_eq!(created.json["changed"], true);
    assert_eq!(setup(m, &dir, &[]).json["changed"], false);
    m.set_remote_url(dir.to_str().unwrap());
    m.install_origin();
    let init = m.main_commit();
    let work = m.connect("change");
    m.write(&work, "a", "new\n");
    m.land(&work);
    m.run_once_ok();
    for spec in [
        format!("+{init}:refs/heads/main"),
        ":refs/heads/main".into(),
    ] {
        let reject = m.inner.git_try(m.repo(), &["push", "origin", &spec]);
        assert_ne!(reject.code, 0, "{reject:?}");
        assert!(reject.err.contains("AIGIT-REJECT "), "{reject:?}");
        assert_eq!(m.inner.git(&dir, &["rev-parse", "main"]), m.main_commit());
    }
    let removed = m.multi(&["uninstall", "--json"]);
    assert_eq!(removed.json["remote_cleaned"], true, "{removed:?}");
    let hook = dir.join("hooks/pre-receive");
    let body = fs::read(&hook).unwrap();
    fs::write(&hook, "# hand edited\n").unwrap();
    for args in [&[][..], &["--remove"][..]] {
        assert_eq!(setup(m, &dir, args).json["error"], "hook_conflict");
        assert_eq!(fs::read_to_string(&hook).unwrap(), "# hand edited\n");
    }
    fs::write(&hook, body).unwrap();
    assert_eq!(setup(m, &dir, &["--remove"]).code, 0);
    assert!(!hook.exists());
    assert_eq!(setup(m, &dir, &["--remove"]).json["changed"], false);
    assert_eq!(m.inner.git(&dir, &["rev-parse", "main"]), m.main_commit());
}

#[test]
fn gate_checks_the_proposed_tip_inside_quarantine_and_accepts_a_later_fix() {
    let c = Cluster::new("gate", &["one", "two"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    let check = c.root.join("check tip");
    a.inner.write_exec(&check,r#"#!/usr/bin/env python3
import json, subprocess, sys
req=json.load(sys.stdin)
assert req["op"]=="check" and req["protocol"]==1
sha=req["commit"]
files=subprocess.check_output(["git","ls-tree","--name-only",sha]).splitlines()
print(json.dumps({"protocol":1,"commit":sha,"allow":b"broken" not in files,"message":"repair the build"}))
"#);
    let out = setup(a, &c.remote, &["--check", check.to_str().unwrap()]);
    assert_eq!(out.code, 0, "{out:?}");
    a.install_origin();
    b.install_origin();
    let base = a.main_commit();
    let w = a.connect("one");
    a.write(&w, "broken", "oops\n");
    a.land(&w);
    let local = a.main_commit();
    assert_ne!(local, base);
    let denied = a.run_once();
    assert_eq!(denied.json["error"], "gate", "{denied:?}");
    assert!(
        denied.json["message"]
            .as_str()
            .unwrap()
            .contains("repair the build")
    );
    assert!(has_alarm(&a.status_json(), "gate"));
    assert_eq!(a.main_commit(), local);
    assert_eq!(c.remote_refs()["refs/heads/main"], base);
    b.run_once_ok();
    assert_eq!(b.main_commit(), base);
    fs::remove_file(w.join("broken")).unwrap();
    a.write(&w, "fixed", "ok\n");
    a.land(&w);
    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(a.main_commit(), b.main_commit());
    assert!(!has_alarm(&a.status_json(), "gate"));
    assert_eq!(
        a.inner
            .git_try(
                a.repo(),
                &["merge-base", "--is-ancestor", &local, &a.main_commit()]
            )
            .code,
        0
    );
}

/// 在传输程序边界模拟 SSH 已按密钥选中强制命令，stdin/stdout 仍跑真实 Git 协议。
fn connect_as(m: &mut Machine, remote: &Path, identity: &str, email: &str) {
    let wrapper = m.inner.root.join("ssh");
    let path = m.inner.link_bin(server(), "aigit-server");
    m.inner.write_exec(
        &wrapper,
        &format!(
            r#"#!/bin/sh
for last do :; done
export SSH_ORIGINAL_COMMAND="$last"
exec '{}' serve '{}' --machine '{}' --name tester --email '{}'
"#,
            path.display(),
            remote.display(),
            identity,
            email
        ),
    );
    m.inner
        .set_env("GIT_SSH_COMMAND", wrapper.to_str().unwrap());
    m.inner.set_env("GIT_SSH_VARIANT", "ssh");
    m.set_remote_url("user@host:project.git");
}

#[test]
fn a_server_only_ssh_install_can_stream_notifications() {
    let c = Cluster::new("server-notify", &["client"]);
    let m = &c.machines[0];
    let server_path = c
        .root
        .join(format!("aigit-server{}", std::env::consts::EXE_SUFFIX));
    aigit_plugin_kit::testing::copy_bin(server(), &server_path);
    let out = m.inner.exec(
        &server_path,
        m.repo(),
        &[
            "serve",
            c.remote.to_str().unwrap(),
            "--machine",
            &m.machine_id(),
            "--name",
            "tester",
            "--email",
            "tester@example.invalid",
        ],
        &[(
            "SSH_ORIGINAL_COMMAND",
            "aigit-multi wait --connected -- 'project.git'",
        )],
        Some(b""),
    );
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json, serde_json::json!({"protocol":1,"event":"ready"}));
    c.stop_and_assert_clean();
}

#[test]
fn identity_binds_the_machine_sheet_versions_landings_and_cleanup() {
    let mut c = Cluster::new("ssh", &["alpha", "beta"]);
    let result = setup(&c.machines[0], &c.remote, &["--identity"]);
    assert_eq!(result.code, 0, "{result:?}");
    let a_id = c.machines[0].machine_id();
    let b_id = c.machines[1].machine_id();
    let untrusted = c.machines[0].multi(&["install", "origin", "--json"]);
    assert_eq!(untrusted.json["error"], "auth", "{untrusted:?}");
    connect_as(
        &mut c.machines[0],
        &c.remote,
        &a_id,
        "tester@example.invalid",
    );
    connect_as(
        &mut c.machines[1],
        &c.remote,
        &b_id,
        "tester@example.invalid",
    );
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    b.install_origin();
    let w = a.connect("alpha");
    a.write(&w, "draft", "content\n");
    let id = a.publish_id(&w);
    a.run_once_ok();
    b.run_once_ok();
    assert!(b.open_changes().iter().any(|ch| ch["id"] == id));
    let changed = c.remote_refs();
    let draft = changed
        .keys()
        .find(|k| k.starts_with("refs/aigit/v/"))
        .unwrap();
    let other = format!("refs/aigit/machines/{a_id}");
    for refspec in [format!(":{draft}"), format!("+HEAD:{other}")] {
        let denied = b.inner.git_try(b.repo(), &["push", "origin", &refspec]);
        assert_ne!(denied.code, 0, "{denied:?}");
    }
    assert_eq!(changed, c.remote_refs());
    a.land(&w);
    connect_as(
        &mut c.machines[0],
        &c.remote,
        &a_id,
        "other@example.invalid",
    );
    let denied = c.machines[0].run_once();
    assert_eq!(denied.json["error"], "auth", "{denied:?}");
    connect_as(
        &mut c.machines[0],
        &c.remote,
        &a_id,
        "tester@example.invalid",
    );
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.run_once_ok();
    b.run_once_ok();
    assert_eq!(a.main_commit(), b.main_commit());
    let clean = a.multi(&["uninstall", "--json"]);
    assert_eq!(clean.json["remote_cleaned"], true, "{clean:?}");
    assert!(!c.remote_refs().contains_key(draft));
    c.stop_and_assert_clean();
}
