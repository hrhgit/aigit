//! 端到端场景 3：抢输让路（单笔冲突 + aigit-agent 通知、多笔只退到最早冲突落地、两步退到 merge-base）。

use crate::common::{Cluster, Machine, multi_bin, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn agent_bin() -> std::path::PathBuf {
    aigit_test_kit::build_bin(Path::new(multi_bin()), "aigit-agent", "aigit-agent")
}

fn install_rules(m: &Machine) {
    for name in ["autoland", "notice"] {
        let bin = format!("aigit-{name}");
        let program = aigit_test_kit::build_bin(Path::new(multi_bin()), &bin, &bin);
        m.inner.link_bin(program, &bin);
        let out = m.inner.aigit_raw(
            m.repo(),
            &[name, "install"],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(out.code, 0, "{out:?}");
    }
}

fn run_agent_hook(m: &Machine, agent: &Path, event: &str, payload: &Value) -> Value {
    let base = m
        .inner
        .bin_dir
        .join(format!("aigit-agent{}", std::env::consts::EXE_SUFFIX));
    let out = m.inner.exec(
        agent,
        Path::new(payload["cwd"].as_str().unwrap()),
        &[
            if m.inner
                .git_try(
                    m.repo(),
                    &["config", "--get", "aigit-agent.host.codex.path"],
                )
                .code
                == 0
            {
                "codex"
            } else {
                "claude"
            },
        ],
        &[("AIGIT_AGENT_BIN", base.to_str().unwrap())],
        Some(payload.to_string().as_bytes()),
    );
    assert_eq!(out.code, 0, "hook {event}: {} {}", out.out, out.err);
    let trimmed = out.out.trim();
    if trimmed.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(trimmed).expect("hook output JSON")
    }
}

/// 场景 3：甲乙断开各落改同一行；后推的乙自动让路退回（带 `Aigit-Multi-Yield`），
/// 最终主干一致且保留甲的内容；乙的 `aigit-agent` 照平常转述撤回说明一次。
#[test]
fn scenario3_yield_rollback_converges_and_notifies_aigit_agent() {
    check_yield_notification("claude");
}

#[test]
fn scenario3_yield_notifies_codex_once() {
    check_yield_notification("codex");
}

fn check_yield_notification(host: &str) {
    let cluster = Cluster::new(&format!("s3-yield-{host}"), &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    b.inner.link_bin(&b.inner.aigit, "aigit");
    b.inner.link_bin(agent_bin(), "aigit-agent");
    let bin = "aigit-agent-hook".to_owned();
    let adapter = aigit_test_kit::build_bin(Path::new(multi_bin()), "aigit-agent-hook", &bin);
    let agent = b.inner.link_bin(adapter, &bin);
    b.config(
        &format!("aigit-agent.host.{host}.path"),
        agent.to_str().unwrap(),
    );

    a.install_origin();

    // 在乙上安装 aigit-agent，使撤回事件照平常送给写它的目录。
    let inst_agent = b.inner.aigit_plain(
        b.repo(),
        &["agent", "install", "--json"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(
        inst_agent.code, 0,
        "agent install: {} {}",
        inst_agent.out, inst_agent.err
    );
    install_rules(b);

    let wa = a.connect("wa");
    let wb = b.connect("wb");

    // 乙断开时开启 agent 会话、改 shared.txt 并经回合结束落地。
    let beta_landing =
        land_via_agent_session(b, &agent, &wb, "s-beta", "beta line 1\nbase line 2\n");

    // 甲同时改了 shared.txt 同一行并先推上共有主干。
    a.write(&wa, "shared.txt", "alpha winner\nbase line 2\n");
    a.land(&wa);
    assert_eq!(a.run_once_ok()["pushed_main"], true);

    // 乙接入远端（install 的第一轮同步发现分叉冲突 -> 自动排入让路退回，不等它落）。
    b.install_origin();
    b.config("aigit-multi.idleExit", "1");

    // 核验：在合并进共有主干之前，aigit status 的 reverted[] 能看到刚退回的 beta_landing。
    let st_after_yield = b
        .inner
        .aigit_raw(&wb, &["status"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(st_after_yield.code, 0, "{}", st_after_yield.err);
    assert!(
        st_after_yield.json["reverted"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|r| r["landing"] == beta_landing)),
        "reverted after yield before merge: {}",
        st_after_yield.json
    );

    // 投递事件（aigit-agent 收到 reverted 事件记下撤回附注；同时 aigit-multi on-event 可能已拉起后台完成合并）。
    wait_for("aigit plugin run delivers revert", || {
        let out = b.inner.aigit_raw(
            b.repo(),
            &["plugin", "run"],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        out.code == 0 && out.json["running"] == false
    });

    // 确保乙合并进共有主干并让甲跟上，检查两台主干一致、保留甲内容与带 Aigit-Multi-Yield 的历史。
    // 后台那一轮可能已经并完：这一轮就空转（不报两边关系），并没并上由下面比对主干来查。
    let rb2 = b.run_once_ok();
    assert!(
        rb2["noop"] == true || rb2["trunk_relation"] == "same",
        "{rb2}"
    );
    a.run_once_ok();
    let final_main = a.main_commit();
    assert_yield_history_and_contents(a, b, &cluster, &final_main, &beta_landing);

    // 工作目录跟上主干，验证 aigit-agent 在 messages 和下一轮开始时照平常转述撤回说明一次。
    b.sync_workdir(&wb);
    assert_eq!(
        fs::read_to_string(wb.join("shared.txt")).unwrap(),
        "alpha winner\nbase line 2\n"
    );
    assert_agent_delivered_yield_revert_once(b, &agent, &wb, "s-beta", &beta_landing);
}

fn land_via_agent_session(
    m: &Machine,
    agent: &Path,
    wt: &Path,
    session_id: &str,
    content: &str,
) -> String {
    run_agent_hook(
        m,
        agent,
        "SessionStart",
        &json!({
            "cwd": wt,
            "session_id": session_id,
            "hook_event_name": "SessionStart",
            "source": "startup",
        }),
    );
    run_agent_hook(
        m,
        agent,
        "UserPromptSubmit",
        &json!({"cwd":wt,"session_id":session_id,"hook_event_name":"UserPromptSubmit","prompt":"edit"}),
    );
    m.write(wt, "shared.txt", content);
    run_agent_hook(
        m,
        agent,
        "PostToolUse",
        &json!({
            "cwd": wt,
            "session_id": session_id,
            "hook_event_name": "PostToolUse",
            "tool_name": "Edit",
            "tool_input": {"file_path": wt.join("shared.txt")},
        }),
    );
    let stop_land = run_agent_hook(
        m,
        agent,
        "Stop",
        &json!({
            "cwd": wt,
            "session_id": session_id,
            "hook_event_name": "Stop",
            "stop_hook_active": false,
            "background_tasks": [],
        }),
    );
    assert!(stop_land.is_null(), "clean land stop: {stop_land}");
    m.sync_workdir(wt);
    let landing = m.main_commit();
    assert_eq!(
        m.inner
            .git(m.repo(), &["show", &format!("{landing}:shared.txt")]),
        content.trim_end_matches('\n')
    );
    landing
}

fn assert_yield_history_and_contents(
    a: &Machine,
    b: &Machine,
    cluster: &Cluster,
    final_main: &str,
    beta_landing: &str,
) {
    assert_eq!(b.main_commit(), final_main);
    assert_eq!(
        cluster
            .remote_refs()
            .get("refs/heads/main")
            .map(String::as_str),
        Some(final_main)
    );
    let log_all = b
        .inner
        .git(b.repo(), &["log", "--format=%B%x1e", final_main]);
    let yield_marker = format!("Aigit-Multi-Yield: {}", b.machine_id());
    let yield_msg = log_all
        .split('\x1e')
        .find(|m| m.contains(&yield_marker))
        .unwrap_or_else(|| panic!("missing {yield_marker} in history:\n{log_all}"));
    assert!(
        yield_msg.contains("让路：和共有主干上先到的落地改了同一处（shared.txt）"),
        "{yield_msg}"
    );
    assert!(
        !yield_msg.contains("git show") && !yield_msg.contains("内容没丢"),
        "yield commit must not duplicate recovery wording:\n{yield_msg}"
    );
    let merge_subject = b
        .inner
        .git(b.repo(), &["show", "-s", "--format=%s", final_main]);
    assert_eq!(merge_subject, "并入 beta 的让路退回");
    assert!(yield_msg.contains("Aigit-Rollback:"), "{yield_msg}");
    assert!(
        yield_msg.contains(&format!("Aigit-Revert: {beta_landing}")),
        "{yield_msg}"
    );
    for m in [a, b] {
        assert_eq!(
            m.inner
                .git(m.repo(), &["show", &format!("{final_main}:shared.txt")]),
            "alpha winner\nbase line 2"
        );
    }
    assert_eq!(
        b.inner
            .git(b.repo(), &["show", &format!("{beta_landing}:shared.txt")]),
        "beta line 1\nbase line 2"
    );
}

fn assert_agent_delivered_yield_revert_once(
    b: &Machine,
    agent: &Path,
    wb: &Path,
    session_id: &str,
    beta_landing: &str,
) {
    let agent_st = b.inner.aigit_plain(
        wb,
        &["agent", "messages", "--json"],
        &[("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(
        agent_st.code, 0,
        "agent status: {} {}",
        agent_st.out, agent_st.err
    );
    let held = agent_st.json["messages"]
        .as_array()
        .expect("messages array");
    let show = format!("git show {}", &beta_landing[..12]);
    let notices: Vec<_> = held
        .iter()
        .filter(|m| {
            m["from"] == "autoland" && m["text"].as_str().is_some_and(|t| t.contains(&show))
        })
        .collect();
    assert_eq!(notices.len(), 1, "{held:?}");
    let notice = notices[0];
    assert_eq!(notice["need"], "read");
    assert_eq!(notice["when"][0]["type"], "turn.start");
    assert!(
        notice["to"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/{session_id}"))
    );
    let undo = notice["key"]
        .as_str()
        .unwrap()
        .strip_prefix("reverted/")
        .unwrap();
    let reason = b.inner.git(wb, &["show", "-s", "--format=%B", undo]);
    assert!(
        reason.contains("让路：和共有主干上先到的落地改了同一处（shared.txt）"),
        "{reason}"
    );
    let status = b.inner.aigit_raw(wb, &["agent", "status"], &[], None);
    assert_eq!(status.json["alarms"], json!([]), "{status:?}");
    let prompt = |text: &str| {
        run_agent_hook(
            b,
            agent,
            "UserPromptSubmit",
            &json!({
                "cwd":wb,"session_id":session_id,"hook_event_name":"UserPromptSubmit","prompt":text
            }),
        )
    };
    let first = prompt("continue");
    let said = first["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert!(
        said.contains("被撤回了") && said.contains("shared.txt") && said.contains(&show),
        "{first}"
    );
    let stop = run_agent_hook(
        b,
        agent,
        "Stop",
        &json!({"cwd":wb,"session_id":session_id,"hook_event_name":"Stop","stop_hook_active":false}),
    );
    assert!(stop.is_null(), "{stop}");
    assert!(prompt("again").is_null());
}

/// 场景 3 补充：本机连续落 3 笔（L1 不冲突、L2 改冲突文件、L3 压在后面），
/// 抢输只退到 L2 的父提交（L1），保留 L1 并入共有主干，仅撤下 L2 和 L3。
#[test]
fn scenario3_partial_yield_keeps_earlier_non_conflicting_landing() {
    let cluster = Cluster::new("s3-partial", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    a.write(&wa, "shared.txt", "alpha shared\nbase line 2\n");
    a.land(&wa);
    a.run_once_ok();

    let wb = b.connect("wb");
    b.write(&wb, "keep.txt", "must stay\n");
    b.land(&wb);
    let l1_keep = b.main_commit();

    b.write(&wb, "shared.txt", "beta conflict\nbase line 2\n");
    b.land(&wb);
    let l2_conflict = b.main_commit();

    b.write(&wb, "drop.txt", "after conflict\n");
    b.land(&wb);
    let l3_after = b.main_commit();

    let rb1 = b.run_once_ok();
    assert_eq!(rb1["yielded"], true, "{rb1}");
    let rb_commit = b.main_commit();
    let rb_msg = b
        .inner
        .git(b.repo(), &["show", "-s", "--format=%B", &rb_commit]);
    assert!(
        rb_msg.contains(&format!("Aigit-Rollback: {l1_keep}")),
        "{rb_msg}"
    );
    assert!(
        rb_msg.contains(&format!("Aigit-Revert: {l2_conflict}")),
        "{rb_msg}"
    );
    assert!(
        rb_msg.contains(&format!("Aigit-Revert: {l3_after}")),
        "{rb_msg}"
    );
    assert!(
        !rb_msg.contains(&format!("Aigit-Revert: {l1_keep}")),
        "{rb_msg}"
    );

    assert!(
        rb_msg.contains(&format!(
            "从 {} 到 {} 共撤下 2 次落地",
            aigit_multi::short_id(&l2_conflict),
            aigit_multi::short_id(&l3_after)
        )),
        "{rb_msg}"
    );
    let rb2 = b.run_once_ok();
    assert_eq!(rb2["merged_main"], true, "{rb2}");
    a.run_once_ok();

    let final_main = a.main_commit();
    assert_eq!(b.main_commit(), final_main);
    assert_eq!(
        a.inner
            .git(a.repo(), &["show", &format!("{final_main}:keep.txt")]),
        "must stay"
    );
    assert_eq!(
        a.inner
            .git(a.repo(), &["show", &format!("{final_main}:shared.txt")]),
        "alpha shared\nbase line 2"
    );
    assert_ne!(
        a.inner
            .git_try(
                a.repo(),
                &["cat-file", "-e", &format!("{final_main}:drop.txt")]
            )
            .code,
        0,
        "drop.txt must have been rolled back"
    );
}

/// 共享过的落地也改过冲突文件，但它已经是共同起点；只撤本机末尾的那笔。
#[test]
fn last_conflict_keeps_shared_landing_and_local_prefix() {
    let cluster = Cluster::new("s3-last", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let wb = b.connect("wb");
    b.write(&wb, "shared.txt", "already shared\nbase line 2\n");
    b.land(&wb);
    let shared_base = b.main_commit();
    assert_eq!(b.run_once_ok()["pushed_main"], true);
    a.run_once_ok();
    assert_eq!(a.main_commit(), shared_base);

    let wa = a.connect("wa");
    a.write(&wa, "shared.txt", "alpha\nbase line 2\n");
    a.land(&wa);
    a.run_once_ok();

    b.write(&wb, "shared.txt.keep", "similarly named\n");
    b.land(&wb);
    let keep = b.main_commit();
    b.write(&wb, "shared.txt", "beta\nbase line 2\n");
    b.land(&wb);
    let withdrawn = b.main_commit();

    assert_eq!(b.run_once_ok()["yielded"], true);
    let rollback = b.main_commit();
    let git = |args: &[&str]| b.inner.git(b.repo(), args);
    let msg = git(&["show", "-s", "--format=%B", &rollback]);
    use aigit_plugin_kit::git::trailers;
    assert_eq!(
        trailers(&msg, "Aigit-Rollback"),
        std::slice::from_ref(&keep)
    );
    assert_eq!(
        trailers(&msg, "Aigit-Revert"),
        std::slice::from_ref(&withdrawn)
    );
    assert_eq!(git(&["rev-parse", &format!("{rollback}^1")]), withdrawn);
    assert_eq!(
        git(&["rev-parse", &format!("{rollback}^{{tree}}")]),
        git(&["rev-parse", &format!("{keep}^{{tree}}")])
    );
    assert_eq!(b.run_once_ok()["merged_main"], true);
    let final_main = b.main_commit();
    for ancestor in [&shared_base, &keep, &withdrawn, &rollback] {
        git(&["merge-base", "--is-ancestor", ancestor, &final_main]);
    }
    assert_eq!(
        git(&["show", &format!("{final_main}:shared.txt.keep")]),
        "similarly named"
    );
}

/// 场景 3 补充：第一轮只退到 L1 后若共有主干又在 L1 改的文件上新增冲突，
/// 第二轮自动直接退到 merge-base，第三轮干净合入。
#[test]
fn scenario3_second_conflict_falls_back_to_merge_base() {
    let cluster = Cluster::new("s3-fallback-base", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();
    let merge_base = a.main_commit();

    let wa = a.connect("wa");
    a.write(&wa, "shared.txt", "alpha shared\nbase line 2\n");
    a.land(&wa);
    a.run_once_ok();

    let wb = b.connect("wb");
    b.write(&wb, "README.md", "# beta readme\nline2\nline3\n");
    b.land(&wb);
    let l1_readme = b.main_commit();

    b.write(&wb, "shared.txt", "beta shared\nbase line 2\n");
    b.land(&wb);

    // 乙第 1 轮只退到 l1_readme（因为此时共有主干只改了 shared.txt）。
    assert_eq!(b.run_once_ok()["yielded"], true);
    let r1 = b.main_commit();
    assert!(
        b.inner
            .git(b.repo(), &["show", "-s", "--format=%B", &r1])
            .contains(&format!("Aigit-Rollback: {l1_readme}"))
    );

    // 在乙第 2 轮之前，甲又落了一个改 README.md 的提交上共有主干。
    a.write(&wa, "README.md", "# alpha readme\nline2\nline3\n");
    a.land(&wa);
    a.run_once_ok();

    // 乙第 2 轮看到本机段已有本机让路退回且依然冲突 -> 直接退到 merge_base。
    assert_eq!(b.run_once_ok()["yielded"], true);
    let r2 = b.main_commit();
    assert!(
        b.inner
            .git(b.repo(), &["show", "-s", "--format=%B", &r2])
            .contains(&format!("Aigit-Rollback: {merge_base}"))
    );

    // 乙第 3 轮干净合入共有主干。
    let rb3 = b.run_once_ok();
    assert_eq!(rb3["merged_main"], true, "{rb3}");
    a.run_once_ok();
    assert_eq!(a.main_commit(), b.main_commit());
    assert_eq!(
        b.inner.git(
            b.repo(),
            &["show", &format!("{}:README.md", b.main_commit())]
        ),
        "# alpha readme\nline2\nline3"
    );
}

/// 两端都先在本机打开，再收到对方的同文件版本。只在一台机器的编辑结果里说一次。
#[test]
fn two_centers_track_conflicting_drafts_without_interrupting_either_author() {
    let c = Cluster::new("peer-order", &["alpha", "beta"]);
    let agent = agent_bin();
    let host = aigit_test_kit::build_bin(Path::new(multi_bin()), "aigit-agent", "aigit-agent-hook");
    let mut work = Vec::new();
    for m in &c.machines {
        m.inner.link_bin(&m.inner.aigit, "aigit");
        m.inner.link_bin(&agent, "aigit-agent");
        let adapter = m.inner.link_bin(&host, "aigit-agent-hook");
        m.config("aigit-agent.host.claude.path", adapter.to_str().unwrap());
        m.install_origin();
        let installed = m.inner.aigit_plain(
            m.repo(),
            &["agent", "install", "--json"],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        assert_eq!(installed.code, 0, "{installed:?}");
        install_rules(m);
        let wt = m.connect(&m.name);
        run_agent_hook(
            m,
            &adapter,
            "SessionStart",
            &json!({"cwd":wt,"session_id":m.name,"hook_event_name":"SessionStart","source":"startup"}),
        );
        run_agent_hook(
            m,
            &adapter,
            "UserPromptSubmit",
            &json!({"cwd":wt,"session_id":m.name,"hook_event_name":"UserPromptSubmit","prompt":"edit"}),
        );
        m.write(&wt, "shared.txt", &format!("{}\nbase line 2\n", m.name));
        let edit = json!({"cwd":wt,"session_id":m.name,"hook_event_name":"PostToolUse","tool_name":"Edit","tool_input":{"file_path":wt.join("shared.txt")}});
        run_agent_hook(m, &adapter, "PostToolUse", &edit);
        let id = m.open_changes()[0]["id"].as_str().unwrap().to_string();
        work.push((wt, adapter, edit, id));
    }
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.run_once_ok();
    b.run_once_ok();
    a.run_once_ok();
    for (i, m) in c.machines.iter().enumerate() {
        let (wt, adapter, edit, id) = &work[i];
        m.run_queue();
        m.write(
            wt,
            "shared.txt",
            &format!("{} again\nbase line 2\n", m.name),
        );
        let response = run_agent_hook(m, adapter, "PostToolUse", edit);
        let text = response["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default();
        let status =
            m.inner
                .aigit_plain(wt, &["status", "--json"], &[("AIGIT_NO_RUNNER", "1")], None);
        let changes = m.open_changes();
        let draft = changes.iter().find(|c| c["id"] == *id).unwrap();
        assert_eq!(draft["conflicts"][0]["with"], work[1 - i].3, "{draft}");
        assert_eq!(draft["conflicts"][0]["paths"], json!(["shared.txt"]));
        assert!(
            text.is_empty(),
            "{response} {} {:?}",
            status.out,
            m.open_changes()
        );
    }
    c.stop_and_assert_clean();
}
