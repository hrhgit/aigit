//! 信箱执行、信件号字段统一与 `kit::tell` 跳过重复 `show` 的回归测试：
//! - 本机 `at` 与远端信箱共用一处目录命令执行：stdout JSON `ok:false` 但退出码为 0 时统一算 1，
//!   仅写进信箱时按 64 KiB 截断，本机 `at` 不截断；
//! - `at`、`mail_take`/`mail_done` 与 `status.alarms[]` 统一带 `id`（同时兼容旧字段 `mail`）；
//! - `kit::tell` 传给 `at --input-json` 已查到的 `machine`/`dir` 后，`at` 不再二次跑 `op:"show"`。

mod common;

use aigit_plugin_kit::tell::{
    TellAction, TellExec, TellOutcome, TellReq, TellTarget, send_tell_with,
};
use aigit_upstream::mail::MailBox;
use aigit_upstream::server::ConnSession;
use common::{World, aigit_bin, write_exec};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn prepend_path(w: &World, extra: &Path) -> String {
    let base_path = w
        .env
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    format!("{}:{base_path}", extra.display())
}

fn write_test_exec_plugins(root: &Path) -> PathBuf {
    let extra_bin = root.join("extra-bin");
    std::fs::create_dir_all(&extra_bin).unwrap();
    write_exec(
        extra_bin.join("aigit-jsonzero"),
        "#!/bin/sh\necho '{\"ok\":false,\"error\":\"boom\",\"message\":\"zero-exit-fail\"}'\nexit 0\n",
    );
    write_exec(
        extra_bin.join("aigit-bigfail"),
        "#!/bin/sh\nawk 'BEGIN { for (i=0; i<7200; i++) printf \"0123456789\" }'\nexit 2\n",
    );
    extra_bin
}

fn assert_alarm_has_id_and_mail(st: &Value, kind: &str, expect_id: i64) {
    let alarm = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["kind"] == kind)
        .unwrap_or_else(|| panic!("缺少 {kind}：{st}"));
    assert_eq!(alarm["id"].as_i64(), Some(expect_id), "{alarm}");
    assert_eq!(alarm["mail"].as_i64(), Some(expect_id), "{alarm}");
}

fn write_show_spy(root: &Path) -> (PathBuf, PathBuf) {
    let show_log = root.join("show-calls.log");
    let wrap = root.join("aigit-spy");
    write_exec(
        &wrap,
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"show\" ]; then\n\
               printf 'cli-show\\n' >> '{log}'\n\
             elif [ \"$1\" = \"request\" ]; then\n\
               while IFS= read -r body || [ -n \"$body\" ]; do\n\
               case \"$body\" in *'\"op\":\"show\"'*) printf 'req-show\\n' >> '{log}' ;; esac\n\
               printf '%s\\n' \"$body\"\n\
               done | exec '{real}' \"$@\"\n\
               exit $?\n\
             fi\n\
             exec '{real}' \"$@\"\n",
            log = show_log.display(),
            real = aigit_bin().display(),
        ),
    );
    (wrap, show_log)
}

#[test]
fn exec_mail_and_local_at_normalize_json_ok_false_and_only_mailbox_truncates() {
    let w = World::new("mb-exec-unify");
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    let extra_bin = write_test_exec_plugins(&w.root);
    let joined_path = prepend_path(&w, &extra_bin);

    // 1. 远端信箱跑 jsonzero（退出码 0 + JSON ok:false）与 bigfail（72 KiB 输出）。
    let q_zero = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "jsonzero"],
    );
    assert_eq!(q_zero.code, 0, "{} {}", q_zero.out, q_zero.err);
    let id_zero = q_zero.json["id"].as_i64().unwrap();

    let q_big = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "bigfail"],
    );
    assert_eq!(q_big.code, 0, "{} {}", q_big.out, q_big.err);
    let id_big = q_big.json["id"].as_i64().unwrap();

    let run_out = w
        .cmd(Path::new(common::UPSTREAM), &a.repo)
        .env("PATH", &joined_path)
        .args(["--json"])
        .output()
        .unwrap();
    assert!(
        run_out.status.success(),
        "{}",
        String::from_utf8_lossy(&run_out.stderr)
    );

    let show_zero = w.aigit(
        &w.server,
        &["upstream", "mail", "show", &id_zero.to_string(), "--json"],
    );
    assert_eq!(show_zero.json["state"], "failed");
    let zero_res = show_zero.json["result"].as_str().unwrap_or("");
    assert!(
        zero_res.starts_with("退出码 1："),
        "JSON ok:false 且退出码 0 时信箱结果应记退出码 1：{zero_res:?}"
    );

    let show_big = w.aigit(
        &w.server,
        &["upstream", "mail", "show", &id_big.to_string(), "--json"],
    );
    assert_eq!(show_big.json["state"], "failed");
    let big_res = show_big.json["result"].as_str().unwrap_or("");
    assert!(
        big_res.starts_with("退出码 2：")
            && big_res.contains("…（输出已截断）")
            && big_res.len() < 66 * 1024,
        "信箱写入超过 64 KiB 应截断：len={}",
        big_res.len()
    );

    // 2. 本机 at 跑 bigfail：不截断输出，并保留 data.* 与顶层兼容字段。
    let local_out = w
        .cmd(aigit_bin(), &a.repo)
        .env("PATH", &joined_path)
        .args(["upstream", "at", &ca, "--json", "--", "bigfail"])
        .output()
        .unwrap();
    assert_eq!(local_out.status.code(), Some(2));
    let local_json: Value = serde_json::from_slice(&local_out.stdout).unwrap();
    assert_eq!(local_json["ok"], false);
    assert_eq!(local_json["data"]["code"], 2);
    assert_eq!(local_json["code"], 2);
    assert_eq!(
        local_json["data"]["output"].as_str().map(str::len),
        Some(72_000)
    );
    assert_eq!(local_json["output"].as_str().map(str::len), Some(72_000));
}

#[test]
fn mailbox_id_field_unified_across_at_rpcs_and_alarms() {
    let w = World::new("mb-id-unify");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    w.git(&w.server, &["config", "aigit-upstream.alarmAfter", "60"]);
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);

    let put = w.aigit(
        &w.server,
        &["upstream", "at", &ca, "--json", "--", "status"],
    );
    assert_eq!(put.code, 0, "{} {}", put.out, put.err);
    let id1 = put.json["id"]
        .as_i64()
        .unwrap_or_else(|| panic!("at 放信成功应返回 id 字段：{}", put.out));
    assert_eq!(put.json["mail"].as_i64(), Some(id1));
    let box_id = put.json["mail_box"].as_str().unwrap().to_string();

    let id2 = w
        .aigit(
            &w.server,
            &["upstream", "at", &ca, "--json", "--", "no-such-cmd"],
        )
        .json["id"]
        .as_i64()
        .unwrap();
    let id3 = w
        .aigit(
            &w.server,
            &["upstream", "at", &ca, "--json", "--", "status"],
        )
        .json["id"]
        .as_i64()
        .unwrap();

    // 服务器 mail_take / mail_done 同时接受 id 或 mail，两者矛盾时报 usage。
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let srv = w.open_server();
    let mut sess = ConnSession::default();
    assert_eq!(
        srv.handle_in_session(
            &mut sess,
            &json!({"op": "hello", "machine": alpha_id, "since": null, "site": "h:/alpha"}),
        )["ok"],
        true
    );

    let conflict = srv.handle_in_session(
        &mut sess,
        &json!({"op": "mail_take", "id": id1, "mail": id2, "claim": "c-bad", "mail_box": box_id}),
    );
    assert_eq!(conflict["error"], "usage", "{conflict}");

    let take_by_id = srv.handle_in_session(
        &mut sess,
        &json!({"op": "mail_take", "id": id1, "claim": "c-id", "mail_box": box_id}),
    );
    assert_eq!(take_by_id["taken"], true, "{take_by_id}");

    let done_by_id = srv.handle_in_session(
        &mut sess,
        &json!({"op": "mail_done", "id": id1, "state": "failed", "result": "err", "mail_box": box_id}),
    );
    assert_eq!(done_by_id["changed"], true, "{done_by_id}");

    // 服务器 alarms（failed / stale / unknown）与客户端 alarms（local_mail）均同时含 id 与 mail。
    let old = aigit_plugin_kit::now() - 600;
    let conn = rusqlite::Connection::open(w.server.join("aigit/upstream/mail.db")).unwrap();
    conn.execute(
        "UPDATE mail SET created=?1 WHERE id=?2",
        rusqlite::params![old, id2],
    )
    .unwrap();
    conn.execute("UPDATE mail SET state='mystery' WHERE id=?1", [id3])
        .unwrap();
    drop(conn);

    let srv_st = w.aigit(&w.server, &["upstream", "status", "--json"]).json;
    assert_alarm_has_id_and_mail(&srv_st, &format!("mail:failed:{id1}"), id1);
    assert_alarm_has_id_and_mail(&srv_st, &format!("mail:stale:{id2}"), id2);
    assert_alarm_has_id_and_mail(&srv_st, &format!("mail:unknown:{id3}"), id3);

    let local_st = aigit_upstream::local::State::open(&a.repo.join(".git/aigit")).unwrap();
    local_st.mark_mail_taken(&box_id, id2).unwrap();
    drop(local_st);
    let cli_st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_alarm_has_id_and_mail(&cli_st, &format!("local_mail:taken:{id2}"), id2);
}

#[test]
fn kit_tell_passes_resolved_remote_target_so_at_skips_second_show() {
    let w = World::new("mb-tell-no-double-show");
    assert_eq!(
        w.aigit(&w.server, &["upstream", "install", "--server", "--json"])
            .code,
        0
    );
    let a = w.machine("alpha");
    w.edit(&a, "f0.txt", 1, "hi");
    let ca = w.change(&a);
    w.sync(&a);
    let alpha_id = w.aigit(&a.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    let alpha_dir = a.wt.canonicalize().unwrap().to_string_lossy().into_owned();
    let (wrap, show_log) = write_show_spy(&w.root);

    let paths = vec!["f0.txt".to_string()];
    let req = TellReq {
        target: TellTarget::Change(&ca[..8]),
        key: "k-test",
        action: TellAction::Say {
            to: aigit_plugin_kit::tell::TellRecipient::Responsible,
            text: "fix please",
            todo: true,
            paths: &paths,
            version: None,
            main: None,
        },
        allow_remote: true,
    };
    let report = send_tell_with(&w.server, &req, |cwd, args, input| {
        let mut cmd = if args.first() == Some(&"upstream") {
            let mut c = w.cmd(Path::new(common::UPSTREAM), cwd);
            c.args(&args[1..]);
            c
        } else {
            let mut c = w.cmd(&wrap, cwd);
            c.args(args);
            c
        };
        cmd.env("AIGIT_EXE", &wrap);
        let out = aigit_plugin_kit::aigit::output_result(&mut cmd, input).map_err(|e| e.message)?;
        Ok(TellExec {
            ok: out.code == 0,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    });
    let TellOutcome::Queued {
        mail_id,
        machine,
        dir,
        ..
    } = report.outcome
    else {
        panic!("应放进远端信箱，实际：{report:?}");
    };
    assert_eq!(machine, alpha_id);
    assert_eq!(dir, alpha_dir);

    let mb = MailBox::open_readonly(&w.server.join("aigit"))
        .unwrap()
        .unwrap();
    let rec = mb.show(mail_id).unwrap().expect("信件应已入箱");
    assert_eq!(rec.change, ca, "应写入完整改动号而非短前缀");
    assert_eq!(rec.machine, alpha_id);
    assert_eq!(rec.path, alpha_dir);

    let logged = std::fs::read_to_string(&show_log).unwrap_or_default();
    let lines: Vec<&str> = logged.lines().collect();
    assert_eq!(
        lines,
        vec!["cli-show"],
        "kit::tell 传了已查到的 machine/dir 后，at 不得再跑第二次 op:show：{lines:?}"
    );

    let bad = w.aigit_in(
        &w.server,
        &["upstream", "at", "--input-json", "--json"],
        Some(&json!({"change": ca, "args": ["status"], "machine": alpha_id}).to_string()),
    );
    assert_ne!(bad.code, 0, "{}", bad.out);
    assert_eq!(bad.json["error"], "usage", "{}", bad.out);
}

#[test]
fn local_status_surfaces_all_unreported_mail_states_with_unified_labels() {
    let w = World::new("mb-local-unreported-all");
    let a = w.machine("alpha");
    w.sync(&a);

    let data_dir = a.repo.join(".git/aigit");
    let st = aigit_upstream::local::State::open(&data_dir).unwrap();
    let box_id = "box-local-all";
    st.prepare_mail(box_id, 1).unwrap();
    st.mark_mail_taken(box_id, 2).unwrap();
    st.finish_mail(box_id, 3, "done", "ok-out").unwrap();
    st.finish_mail(box_id, 4, "failed", "cmd-boom").unwrap();
    st.finish_mail(box_id, 5, "aborted", "stopped-midway")
        .unwrap();
    st.finish_mail(box_id, 6, "dir_gone", "wt-removed").unwrap();
    st.finish_mail(box_id, 7, "mystery", "odd-state").unwrap();

    // `unreported_mail(Some(box_id))` 与 `unreported_mail(None)` 对同一信箱返回完全一致的全部 7 条。
    let by_box = st.unreported_mail(Some(box_id)).unwrap();
    let all = st.unreported_mail(None).unwrap();
    assert_eq!(by_box, all);
    assert_eq!(all.len(), 7);
    drop(st);

    let cli_st = w.aigit(&a.repo, &["upstream", "status", "--json"]);
    assert_eq!(cli_st.code, 0, "{} {}", cli_st.out, cli_st.err);

    // 等待回报的三态（new / taken / done）与出问题的四态（failed / aborted / dir_gone / unknown）全部出现。
    let cases = [
        (1, "local_mail:new:1", "new", "等着回报", "待领"),
        (2, "local_mail:taken:2", "taken", "等着回报", "已取"),
        (3, "local_mail:done:3", "done", "等着回报", "完成"),
        (4, "local_mail:failed:4", "failed", "出了问题", "失败"),
        (5, "local_mail:aborted:5", "aborted", "出了问题", "中断"),
        (
            6,
            "local_mail:dir_gone:6",
            "dir_gone",
            "出了问题",
            "目录没了",
        ),
        (7, "local_mail:unknown:7", "mystery", "出了问题", "mystery"),
    ];
    for (id, kind, state, group_word, label_word) in cases {
        assert_alarm_has_id_and_mail(&cli_st.json, kind, id);
        let alarm = cli_st.json["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["kind"] == kind)
            .unwrap();
        assert_eq!(alarm["state"], state, "{alarm}");
        let text = alarm["text"].as_str().unwrap_or("");
        assert!(
            text.contains(group_word) && text.contains(label_word),
            "{kind} 文案应含 {group_word} 与 {label_word}：{text}"
        );
    }
}
