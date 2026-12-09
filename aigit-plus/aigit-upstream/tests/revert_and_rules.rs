//! 回归 #38（插件侧）：`Server::open` 通过 `op: "main"` 验初始化、单段/混段落地说明行拦截、
//! `merge_rules` 指纹比对警报、以及带 `who` 的 `revert` / `revert --to` 经服务器排队转发。

mod common;
use aigit_upstream::run::Runner;
use aigit_upstream::server::Server;
use common::{DENY_TEXT, Mach, World, aigit_bin};
use std::path::Path;

fn runner(w: &World, cwd: &Path) -> Runner {
    let mut r = Runner::new(cwd);
    r.envs = w.env.clone();
    r.exe = Some(aigit_bin().into());
    r
}

fn land_to_server(w: &World, m: &Mach, file: &str, line: usize, text: &str) -> String {
    w.edit(m, file, line, text);
    w.ok(&m.wt, &["land", "--no-wait"]);
    w.local_queue_run(m);
    w.sync(m);
    w.server_queue_run();
    w.sync(m);
    w.main_of(&w.server)
}

#[test]
fn server_open_rejects_uninitialized_repo_even_when_aigit_dir_exists() {
    let w = World::new("srv-uninit");
    let bare = w.root.join("plain.git");
    w.git(
        &w.root,
        &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
    );
    // 只有空的 aigit/ 目录（没有 aigit init）也必须拒掉，不能只看目录在不在。
    std::fs::create_dir_all(bare.join("aigit")).unwrap();
    let err = match Server::open_with(&bare, runner(&w, &bare)) {
        Ok(_) => panic!("未 init 的仓库必须报错"),
        Err(e) => e,
    };
    assert_eq!(err.code, "not_a_center", "{}", err.message);

    // 补上一次提交并 aigit init 之后可以打开。
    let tmp = w.root.join("seed");
    std::fs::create_dir_all(&tmp).unwrap();
    w.git(&tmp, &["init", "-q", "-b", "main"]);
    std::fs::write(tmp.join("a.txt"), "hi\n").unwrap();
    w.git(&tmp, &["add", "a.txt"]);
    w.git(&tmp, &["commit", "-q", "-m", "seed"]);
    w.git(&tmp, &["push", "-q", bare.to_str().unwrap(), "main:main"]);
    w.ok(&bare, &["init"]);
    assert!(Server::open_with(&bare, runner(&w, &bare)).is_ok());
}

#[test]
fn single_and_mixed_paragraph_landing_trailers_are_refused() {
    let cases = [
        (
            "single-para",
            "looks normal\nAigit-Change: 0123456789abcdef0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567",
        ),
        (
            "mixed-para",
            "subject\n\nline 1\nline 2\nline 3\nline 4\nline 5\nAigit-Change: 0123456789abcdef0123456789abcdef\nAigit-Version: 0123456789abcdef0123456789abcdef01234567",
        ),
    ];
    for (tag, msg) in cases {
        let w = World::new(tag);
        let a = w.machine("alpha");
        let before = w.main_of(&w.server);
        std::fs::write(a.repo.join("forged.txt"), "x\n").unwrap();
        w.git(&a.repo, &["add", "forged.txt"]);
        w.git(&a.repo, &["commit", "-q", "-m", msg]);
        let st = w.ok(&a.repo, &["status"]);
        w.sync(&a);
        assert_eq!(w.main_of(&a.repo), before, "{tag}: 本机主干不能收下");
        assert_eq!(st["mirror"]["state"], "apart", "{tag}: {st}");
        assert_eq!(st["mirror"]["reason"], "landing_outside", "{tag}: {st}");
        assert_eq!(st["mirror"]["alarm"], true, "{tag}: {st}");
        assert_eq!(w.main_of(&w.server), before, "{tag}: 服务器主干不能收下");
        assert!(w.server_landings().is_empty(), "{tag}: 不能产生落地记录");
        let up_st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
        assert_eq!(
            up_st["alarms"],
            serde_json::json!([]),
            "{tag}: 本机已拒收，upstream 不应送上服务器：{up_st}"
        );
        let machine = up_st["machine"].as_str().unwrap();
        let pushed = w
            .cmd(std::path::Path::new("git"), &w.server)
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/aigit/upstream/in/{machine}"),
            ])
            .status()
            .unwrap();
        assert!(
            !pushed.success(),
            "{tag}: upstream 不应把被拒提交推上服务器"
        );
    }
}

#[test]
fn merge_rules_mismatch_alarms_and_clears_when_aligned() {
    let w = World::new("merge-rules");
    let a = w.machine("alpha");
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(st["alarms"], serde_json::json!([]), "{st}");
    assert_eq!(st["merge_rules"], st["upstream_merge_rules"], "{st}");
    assert!(st["merge_rules"].is_string(), "{st}");

    // 本机改 merge.default，和服务器不同 -> 同步后报警，状态页给出两边指纹。
    w.git(&a.repo, &["config", "merge.default", "custom-driver"]);
    w.sync(&a);
    let st = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_ne!(st["merge_rules"], st["upstream_merge_rules"], "{st}");
    assert!(
        st["alarms"]
            .as_array()
            .is_some_and(|l| l.iter().any(|x| x["kind"] == "merge_rules_mismatch")),
        "规则不同应记 merge_rules_mismatch：{st}"
    );

    // 本机撤掉自定义 merge.default：不等下次同步，status 现查即可清警；同步后库里警报也清除。
    w.git(&a.repo, &["config", "--unset", "merge.default"]);
    let live = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(live["merge_rules"], live["upstream_merge_rules"], "{live}");
    assert_eq!(live["alarms"], serde_json::json!([]), "{live}");
    w.sync(&a);
    let after = w.aigit(&a.repo, &["upstream", "status", "--json"]).json;
    assert_eq!(after["alarms"], serde_json::json!([]), "{after}");
}

#[test]
fn revert_from_client_forwards_who_and_respects_server_pre_land() {
    let w = World::new("revert-who");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let landing = land_to_server(&w, &a, "f0.txt", 1, "from-alpha");
    w.sync(&b);

    // 1. 服务器 pre-land 拒绝时，本机撤回请求应照抄服务器原因退回，主干不动。
    w.deny(true);
    let r = w.aigit(&b.repo, &["revert", &landing, "--no-wait", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    w.sync(&b);
    w.local_queue_run(&b);
    let entries = w.local_entries(&b);
    assert_eq!(entries[0]["state"], "rejected", "{entries:?}");
    let msg = entries[0]["detail"]["message"].as_str().unwrap_or("");
    assert!(msg.contains(DENY_TEXT), "应照抄服务器拒绝原因：{entries:?}");
    assert_eq!(w.main_of(&w.server), landing);

    // 2. 服务器 pre-land 放行：带着 beta 的三段 who 在服务器落地撤回提交。
    w.deny(false);
    let mut cmd = w.cmd(aigit_bin(), &b.repo);
    let out = cmd
        .args(["--json", "revert", &landing, "--no-wait", "-m", "撤回测试"])
        .env("AIGIT_AGENT", "claude/rev12345")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    w.sync(&b);

    let srv_main = w.main_of(&w.server);
    assert_ne!(srv_main, landing, "服务器应产生撤回提交");
    assert_eq!(w.main_of(&b.repo), srv_main, "本机主干跟上服务器");
    let entries = w.local_entries(&b);
    assert_eq!(entries.last().unwrap()["state"], "landed", "{entries:?}");

    let author = w.git(&w.server, &["log", "-1", "--format=%an", &srv_main]);
    let body = w.git(&w.server, &["log", "-1", "--format=%B", &srv_main]);
    let beta_id = w.aigit(&b.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(author, "beta", "撤回提交作者应保留发起人：{body}");
    assert!(
        body.contains(&format!("Aigit-Revert: {landing}")),
        "应含 Aigit-Revert：{body}"
    );
    assert!(
        body.contains(&format!("Aigit-Machine: {beta_id} beta")),
        "应保留发起机器：{body}"
    );
    assert!(
        body.contains("Aigit-Agent: claude/rev12345"),
        "应保留发起 agent：{body}"
    );
}

#[test]
fn rollback_to_from_client_forwards_who_and_guards_stale_upto() {
    let w = World::new("rollback-who");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let start = w.main_of(&w.server);
    let l1 = land_to_server(&w, &a, "f0.txt", 1, "first");
    w.sync(&b);
    assert_eq!(w.main_of(&b.repo), l1);

    // 场景 A：alpha 又落了 l2，beta 还没同步就发起 revert --to start -> 拒绝，免得误退 l2。
    let l2 = land_to_server(&w, &a, "f1.txt", 1, "second");
    w.ok(&b.repo, &["revert", "--to", &start, "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.local_queue_run(&b);
    assert_eq!(w.main_of(&w.server), l2, "未同步的 --to 不能误退 l2");
    assert_eq!(w.local_entries(&b)[0]["state"], "rejected");

    // 场景 B：beta 同步到 l2 后发起 revert --to start -> 带 beta 的 who 在服务器落地，本机干净收尾。
    w.sync(&b);
    assert_eq!(w.main_of(&b.repo), l2);
    let out = w
        .cmd(aigit_bin(), &b.repo)
        .args(["--json", "revert", "--to", &start, "--no-wait"])
        .env("AIGIT_AGENT", "codex/rb9988")
        .output()
        .unwrap();
    assert!(out.status.success());
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    w.sync(&b);
    w.local_queue_run(&b);

    let srv_main = w.main_of(&w.server);
    assert_ne!(srv_main, l2);
    assert_eq!(w.main_of(&b.repo), srv_main);
    let last_state = w.local_entries(&b).last().unwrap()["state"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        matches!(last_state.as_str(), "landed" | "noop"),
        "退回请求应在本地干净收尾：{last_state}"
    );
    let body = w.git(&w.server, &["log", "-1", "--format=%B", &srv_main]);
    let beta_id = w.aigit(&b.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(body.contains(&format!("Aigit-Rollback: {start}")), "{body}");
    assert!(body.contains(&format!("Aigit-Revert: {l1}")), "{body}");
    assert!(body.contains(&format!("Aigit-Revert: {l2}")), "{body}");
    assert!(
        body.contains(&format!("Aigit-Machine: {beta_id} beta")),
        "{body}"
    );
    assert!(body.contains("Aigit-Agent: codex/rb9988"), "{body}");
}
