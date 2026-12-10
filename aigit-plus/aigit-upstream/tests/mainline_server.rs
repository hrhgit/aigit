//! U3-03 服务器 `main_in`、trailer 一致性、提示统一与 `rewound_tips` 批量查询回归测试：
//! 1. `install::has_landing_trailers` 与内核规则一致，`git log` 失败向上报错；
//! 2. `server/main_in.rs` 对 `landing_outside` 统一提示 `aigit upstream reset`，对 `unrelated` 记 `apart:<机器>`；
//! 3. `rewound_tips` 保留被 GC 的行并用单次 `git cat-file --batch-check` 查 1000 行。

mod common;

use aigit_upstream::install::has_landing_trailers;
use aigit_upstream::run::Runner;
use aigit_upstream::server::{ConnSession, Server};
use aigit_upstream::server_state::ServerState;
use aigit_upstream::up::UPSTREAM_MAIN;
use common::{MAIN, Mach, World};
use serde_json::{Value, json};
use std::time::Instant;

fn commit_on_main(w: &World, m: &Mach, file: &str, text: &str, msg: &str) -> String {
    std::fs::write(m.repo.join(file), text).unwrap();
    w.git(&m.repo, &["add", file]);
    w.git(&m.repo, &["commit", "-q", "-m", msg]);
    w.git(&m.repo, &["rev-parse", "HEAD"])
}

#[test]
fn has_landing_trailers_matches_kernel_and_propagates_git_errors() {
    let dir = std::env::temp_dir().join(format!(
        "aigit-up-install-trailers-{}-{}",
        std::process::id(),
        aigit_plugin_kit::now()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut run = Runner::new(&dir);
    for (k, v) in [
        ("GIT_AUTHOR_NAME", "tester"),
        ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
        ("GIT_COMMITTER_NAME", "tester"),
        ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
    ] {
        run.envs.push((k.into(), v.into()));
    }
    run.git_ok(&["init", "-q", "-b", "main"]).unwrap();
    let commit = |file: &str, msg: &str| -> String {
        std::fs::write(dir.join(file), msg).unwrap();
        run.git_ok(&["add", file]).unwrap();
        run.git_ok(&["commit", "-q", "-m", msg]).unwrap();
        run.git_ok(&["rev-parse", "HEAD"]).unwrap()
    };

    let base = commit("0.txt", "base\n");
    commit("1.txt", "body quote\n\nAigit-Change: c1\n\nmore text\n");
    commit("2.txt", "indented\n\n  Aigit-Change: c2\n");
    commit("3.txt", "lower\n\naigit-change: c3\n");
    let tip_clean = commit("4.txt", "nospace\n\nAigit-Change:c4\n");
    assert!(
        !has_landing_trailers(&run, &base, &tip_clean).unwrap(),
        "末段以外、缩进、小写、冒号后缺空格都不算落地说明行"
    );

    commit("5.txt", "real landing\n\nAigit-Change: real1234\n");
    let tip_after = commit("6.txt", "follow-up normal commit\n");
    assert!(
        has_landing_trailers(&run, &base, &tip_after).unwrap(),
        "多提交范围里较早提交末段的真落地说明行也必须按 -z 逐条认出"
    );

    let tip_rb_upto = commit("7.txt", "forged rb upto\n\nAigit-Rollback-Upto: deadbeef\n");
    assert!(
        has_landing_trailers(&run, &tip_after, &tip_rb_upto).unwrap(),
        "Aigit-Rollback-Upto 也必须被视作落地说明行"
    );

    let err = has_landing_trailers(&run, "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef", &tip_after)
        .expect_err("git log 失败必须向上报错，不得悄悄返回 Ok(false)");
    assert_eq!(err.code, "git", "{err:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn install_trailer_check_matches_kernel_and_distinguishes_real_landing() {
    let w = World::new("u3-install-trailers");
    let repo = w.root.join("cli");
    let url = w.server.to_string_lossy().into_owned();
    w.git(&w.root, &["clone", "-q", &url, "cli"]);
    w.ok(&repo, &["init"]);

    for (file, msg) in [
        (
            "t1.txt",
            "quote\n\nAigit-Change: c1\n\ntrailing paragraph\n",
        ),
        ("t2.txt", "indent\n\n  Aigit-Change: c2\n"),
        ("t3.txt", "lower\n\naigit-change: c3\n"),
        ("t4.txt", "nospace\n\nAigit-Change:c4\n"),
    ] {
        std::fs::write(repo.join(file), msg).unwrap();
        w.git(&repo, &["add", file]);
        w.git(&repo, &["commit", "-q", "-m", msg]);
    }
    w.ok(&repo, &["status"]);

    let inst_clean = w.aigit(&repo, &["upstream", "install", "--json"]);
    assert_eq!(inst_clean.code, 0, "{} {}", inst_clean.out, inst_clean.err);
    assert_eq!(inst_clean.json["diverged"], false, "{}", inst_clean.out);
    let st_clean = w.aigit(&repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st_clean["alarms"], json!([]), "{st_clean}");

    std::fs::write(repo.join("t5.txt"), "real\n").unwrap();
    w.git(&repo, &["add", "t5.txt"]);
    w.git(
        &repo,
        &["commit", "-q", "-m", "real\n\nAigit-Change: real1234\n"],
    );
    let tip = w.git(&repo, &["rev-parse", "HEAD"]);
    w.git(&repo, &["update-ref", MAIN, &tip]);
    let inst_div = w.aigit(&repo, &["upstream", "install", "--json"]);
    assert_eq!(inst_div.code, 0, "{} {}", inst_div.out, inst_div.err);
    assert_eq!(inst_div.json["diverged"], true, "{}", inst_div.out);
    assert!(
        inst_div.json["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s.contains("aigit upstream reset")),
        "{}",
        inst_div.out
    );
}

#[test]
fn server_main_in_landing_outside_guides_reset_and_unrelated_records_apart() {
    let w = World::new("u3-mainin-apart");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let a = w.machine("alpha");
    w.sync(&a);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();

    let c_marked = commit_on_main(
        &w,
        &a,
        "forged.txt",
        "x\n",
        "forged\n\nAigit-Change: 0123456789abcdef0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567\n",
    );
    let spec = format!("+{c_marked}:refs/aigit/upstream/in/{alpha_id}");
    w.git(&a.repo, &["push", "-q", "origin", &spec]);

    let mut srv_run = Runner::new(&w.server);
    srv_run.envs = w.env.clone();
    srv_run.exe = Some(common::aigit_bin().into());
    let srv = Server::open_with(&w.server, srv_run).unwrap();
    let mut sess = ConnSession::default();
    let hello = json!({"op": "hello", "machine": alpha_id, "since": null, "site": "h:/a", "instance": "i1"});
    assert_eq!(srv.handle_in_session(&mut sess, &hello)["ok"], true);

    let rep_lo = srv.handle_in_session(
        &mut sess,
        &json!({"op": "main_in", "commit": c_marked, "machine": alpha_id}),
    );
    assert_eq!(rep_lo["error"], "landing_outside", "{rep_lo}");
    let lo_msg = rep_lo["message"].as_str().unwrap_or("");
    assert!(
        lo_msg.contains("aigit upstream reset")
            && !lo_msg.contains("再把本机 main 退到服务器的主干"),
        "landing_outside 提示应统一为 aigit upstream reset：{lo_msg}"
    );

    let srv_st = ServerState::open(&w.server.join("aigit")).unwrap();
    srv_st.clear_alarm(&format!("apart:{alpha_id}")).unwrap();
    let tree = w.git(&a.repo, &["rev-parse", "HEAD^{tree}"]);
    let orphan = w.git(&a.repo, &["commit-tree", &tree, "-m", "orphan root"]);
    let orphan_spec = format!("+{orphan}:refs/aigit/upstream/in/{alpha_id}");
    w.git(&a.repo, &["push", "-q", "origin", &orphan_spec]);

    let rep_unrel = srv.handle_in_session(
        &mut sess,
        &json!({"op": "main_in", "commit": orphan, "machine": alpha_id}),
    );
    assert_eq!(rep_unrel["error"], "unrelated", "{rep_unrel}");
    let srv_alarms = srv_st.alarms().unwrap();
    assert!(
        srv_alarms
            .iter()
            .any(|(k, t, _)| k == &format!("apart:{alpha_id}") && t.contains("unrelated")),
        "main_in 遇 unrelated 必须记服务器 apart:<机器> 警报：{srv_alarms:?}"
    );
}

#[test]
fn rewound_tips_batch_check_handles_1000_rows_fast_and_keeps_gced_rows() {
    let w = World::new("u3-rewound-1000");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let start = w.main_of(&w.server);
    w.sync(&a);
    w.sync(&b);

    let c_real = commit_on_main(&w, &a, "real_rewound.txt", "r\n", "real rewound");
    w.ok(&a.repo, &["status"]);
    w.sync(&a);
    assert_eq!(w.main_of(&w.server), c_real);
    w.git(&a.repo, &["update-ref", UPSTREAM_MAIN, &start]);

    w.git(&w.server, &["update-ref", "refs/heads/main", &start]);
    w.git(&w.server, &["update-ref", MAIN, &start]);
    assert_eq!(
        w.aigit_in(&w.server, &["request"], Some(r#"{"op":"main"}"#))
            .code,
        0
    );

    let srv_st = ServerState::open(&w.server.join("aigit")).unwrap();
    let fake_tips: Vec<String> = (0..999).map(|i| format!("{i:040x}")).collect();
    srv_st.note_rewound(&fake_tips, None).unwrap();

    let c_clean = commit_on_main(&w, &b, "clean.txt", "ok\n", "clean push");
    w.ok(&b.repo, &["status"]);
    let b_id = w.aigit(&b.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let b_spec = format!("+{c_clean}:refs/aigit/upstream/in/{b_id}");
    w.git(&b.repo, &["push", "-q", "origin", &b_spec]);

    let mut srv_run = Runner::new(&w.server);
    srv_run.envs = w.env.clone();
    srv_run.exe = Some(common::aigit_bin().into());
    let srv = Server::open_with(&w.server, srv_run).unwrap();
    let mut sess = ConnSession::default();
    let hello =
        json!({"op": "hello", "machine": b_id, "since": null, "site": "h:/b", "instance": "ib"});
    assert_eq!(srv.handle_in_session(&mut sess, &hello)["ok"], true);

    let t0 = Instant::now();
    let rep_clean = srv.handle_in_session(
        &mut sess,
        &json!({"op": "main_in", "commit": c_clean, "machine": b_id, "base": start}),
    );
    let clean_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(rep_clean["ok"], true, "{rep_clean}");

    let tips_after = srv_st.rewound_tips().unwrap();
    assert_eq!(tips_after.len(), 1000);

    let t_batch = Instant::now();
    let present = srv.run.existing_commits(&tips_after).unwrap();
    let batch_ms = t_batch.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(present.iter().filter(|x| x.is_some()).count(), 1);

    let a_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let c_bad = commit_on_main(&w, &a, "on_real.txt", "bad\n", "carries rewound");
    let a_spec = format!("+{c_bad}:refs/aigit/upstream/in/{a_id}");
    w.git(&a.repo, &["push", "-q", "origin", &a_spec]);
    let mut sess_a = ConnSession::default();
    let hello_a =
        json!({"op": "hello", "machine": a_id, "since": null, "site": "h:/a", "instance": "ia"});
    assert_eq!(srv.handle_in_session(&mut sess_a, &hello_a)["ok"], true);

    let t1 = Instant::now();
    let rep_bad = srv.handle_in_session(
        &mut sess_a,
        &json!({"op": "main_in", "commit": c_bad, "machine": a_id, "base": start}),
    );
    let bad_ms = t1.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(rep_bad["error"], "rewound", "{rep_bad}");

    eprintln!(
        "rewound_tips 1000 rows benchmark: existing_commits={batch_ms:.1}ms, clean_main_in={clean_ms:.1}ms, rewound_main_in={bad_ms:.1}ms"
    );
    assert!(batch_ms < 5000.0, "{batch_ms:.1}ms");
}
