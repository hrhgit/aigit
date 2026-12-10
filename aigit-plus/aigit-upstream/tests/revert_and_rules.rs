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
    assert!(
        w.local_entries(&b)[0]["detail"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("upto_stale"),
        "过期 upto 拒绝原因应指出 upto_stale：{:?}",
        w.local_entries(&b)[0]
    );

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
    assert_eq!(
        w.local_entries(&b).last().unwrap()["state"],
        "landed",
        "服务器落了退回主干、本机跟上主干后条目应直接记成 landed：{:?}",
        w.local_entries(&b)
    );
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
    assert_eq!(last_state, "landed", "退回请求应为 landed：{last_state}");
    let body = w.git(&w.server, &["log", "-1", "--format=%B", &srv_main]);
    let beta_id = w.aigit(&b.repo, &["upstream", "status", "--json"]).json["machine"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(body.contains(&format!("Aigit-Rollback: {start}")), "{body}");
    assert!(
        body.contains(&format!("Aigit-Rollback-Upto: {l2}")),
        "{body}"
    );
    assert!(body.contains(&format!("Aigit-Revert: {l1}")), "{body}");
    assert!(body.contains(&format!("Aigit-Revert: {l2}")), "{body}");
    assert!(
        body.contains(&format!("Aigit-Machine: {beta_id} beta")),
        "{body}"
    );
    assert!(body.contains("Aigit-Agent: codex/rb9988"), "{body}");
}

struct RevertInterceptLink<'a> {
    server: &'a Server,
    session: aigit_upstream::server::ConnSession,
    local: Runner,
    server_url: String,
    inject_once: Option<serde_json::Value>,
}

impl aigit_upstream::link::Link for RevertInterceptLink<'_> {
    fn call(
        &mut self,
        req: serde_json::Value,
    ) -> aigit_upstream::link::LinkResult<serde_json::Value> {
        if req["op"] == "revert"
            && let Some(reply) = self.inject_once.take()
        {
            return Ok(reply);
        }
        Ok(self.server.handle_in_session(&mut self.session, &req))
    }

    fn pushes(&mut self) -> Vec<serde_json::Value> {
        vec![]
    }

    fn push(&mut self, refspecs: &[String]) -> aigit_upstream::link::LinkResult<()> {
        let mut args = vec!["push", "-q", &self.server_url];
        args.extend(refspecs.iter().map(String::as_str));
        self.local
            .git(&args)
            .map_err(|e| aigit_upstream::link::LinkError::Down(e.message))?;
        Ok(())
    }

    fn fetch(&mut self, refspecs: &[String]) -> aigit_upstream::link::LinkResult<()> {
        let mut args = vec!["fetch", "-q", &self.server_url];
        args.extend(refspecs.iter().map(String::as_str));
        self.local
            .git(&args)
            .map_err(|e| aigit_upstream::link::LinkError::Down(e.message))?;
        Ok(())
    }
}

#[test]
fn rollback_transient_main_moved_retries_next_pass_while_legacy_upto_denies() {
    let w = World::new("rollback-main-moved-split");
    let a = w.machine("alpha");
    let start = w.main_of(&w.server);
    let l1 = land_to_server(&w, &a, "f0.txt", 1, "first");
    assert_eq!(w.main_of(&a.repo), l1);

    // 1. 退回主干遇到瞬时 `main_moved`（不带 data.upto）：本机保持 waiting，下一轮照常送到服务器落地。
    w.ok(&a.repo, &["revert", "--to", &start, "--no-wait"]);
    w.local_queue_run(&a);
    let srv = w.open_server();
    {
        let mut m = w.open_machine(&a);
        let mut link = RevertInterceptLink {
            server: &srv,
            session: Default::default(),
            local: m.run.clone(),
            server_url: w.server.to_string_lossy().into_owned(),
            inject_once: Some(serde_json::json!({
                "ok": false,
                "error": "main_moved",
                "message": "主干一直在动，再试一次",
            })),
        };
        m.pass(&mut link).unwrap();
    }
    w.local_queue_run(&a);
    let entries = w.local_entries(&a);
    let rb = entries.last().unwrap();
    assert_eq!(rb["kind"], "rollback", "最后一条应是退回请求：{entries:?}");
    assert_eq!(
        rb["state"], "waiting",
        "瞬时 main_moved 不得永久拒掉退回请求：{entries:?}"
    );
    // 下一轮正常送达并落地。
    w.sync(&a);
    w.server_queue_run();
    w.sync(&a);
    w.local_queue_run(&a);
    assert_ne!(w.main_of(&w.server), l1, "重试后应在服务器落地退回提交");
    assert_eq!(w.main_of(&a.repo), w.main_of(&w.server));

    // 2. 兼容旧服：退回主干遇到带 data.upto 的 `main_moved`，经 compat 归为 upto_stale 并拒掉本机条目。
    let l2 = land_to_server(&w, &a, "f1.txt", 1, "second");
    let before_legacy = w.main_of(&w.server);
    assert_eq!(before_legacy, l2);
    w.ok(&a.repo, &["revert", "--to", &start, "--no-wait"]);
    w.local_queue_run(&a);
    {
        let mut m = w.open_machine(&a);
        let mut link = RevertInterceptLink {
            server: &srv,
            session: Default::default(),
            local: m.run.clone(),
            server_url: w.server.to_string_lossy().into_owned(),
            inject_once: Some(serde_json::json!({
                "ok": false,
                "error": "main_moved",
                "message": "主干已经不在旧提交，在最新提交",
                "data": {"upto": l1, "main": l2},
            })),
        };
        m.pass(&mut link).unwrap();
    }
    w.local_queue_run(&a);
    let entries = w.local_entries(&a);
    let last = entries.last().unwrap();
    assert_eq!(
        last["state"], "rejected",
        "旧服带 data.upto 的 main_moved 应拒掉本机退回请求：{last}"
    );
    assert!(
        last["detail"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("upto_stale"),
        "{last}"
    );
}

#[test]
fn land_rejected_main_moved_with_infra_is_not_permanently_denied() {
    let w = World::new("land-main-moved-infra");
    let a = w.machine("alpha");
    w.sync(&a);

    // 服务器 pre-land 每次被问都推进 refs/aigit/main，让落地条目打满 MAX_ATTEMPTS=20 结束为
    // state=rejected, reason=main_moved, detail.infra=true。
    let hooks = w.server.join("aigit").join("hooks");
    common::write_exec(
        hooks.join("pre-land"),
        r#"#!/bin/sh
cat > /dev/null
main=$(git rev-parse refs/aigit/main)
tree=$(git rev-parse "$main^{tree}")
n=0
if [ -f "$AIGIT_DIR/moved-count" ]; then
  n=$(cat "$AIGIT_DIR/moved-count")
fi
n=$((n + 1))
echo "$n" > "$AIGIT_DIR/moved-count"
commit=$(echo "busy $n" | git commit-tree "$tree" -p "$main")
git update-ref refs/aigit/main "$commit" "$main"
exit 0
"#,
    );

    w.edit(&a, "f0.txt", 1, "keep-waiting");
    w.ok(&a.wt, &["land", "--no-wait"]);
    w.local_queue_run(&a);
    w.sync(&a);
    w.server_queue_run();

    let srv_entries = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(srv_entries.len(), 1, "{srv_entries:?}");
    assert_eq!(srv_entries[0]["state"], "rejected", "{srv_entries:?}");
    assert_eq!(srv_entries[0]["reason"], "main_moved", "{srv_entries:?}");
    assert_eq!(srv_entries[0]["detail"]["infra"], true, "{srv_entries:?}");

    // 客户端同步并跑本机队列：服务器的 main_moved+infra 不得变成客户端永久拒绝。
    w.sync(&a);
    w.local_queue_run(&a);
    let local = w.local_entries(&a);
    assert_eq!(local.len(), 1, "{local:?}");
    assert_eq!(
        local[0]["state"], "waiting",
        "服务器 rejected/main_moved 带 infra: true 时本机条目不得被永久拒掉：{local:?}"
    );
    let m = w.open_machine(&a);
    assert!(
        m.state.alarms().unwrap().is_empty(),
        "瞬时基础设施退回不应记同步警报：{:?}",
        m.state.alarms().unwrap()
    );
}

#[test]
fn rollback_landed_on_server_marks_local_entry_landed_even_after_later_landing() {
    let w = World::new("rollback-landed-then-more");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let start = w.main_of(&w.server);
    let l1 = land_to_server(&w, &a, "f0.txt", 1, "first");
    w.sync(&b);
    assert_eq!(w.main_of(&b.repo), l1);

    w.ok(&b.repo, &["revert", "--to", &start, "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    w.server_queue_run();
    let rb = w.main_of(&w.server);
    assert_ne!(rb, l1);

    // 退回之后主干又落了同一行的新改动：本机同步仍应直接把退回条目记成 landed（不拒、不冲突）。
    w.sync(&a);
    w.ok(&a.wt, &["sync"]);
    let l2 = land_to_server(&w, &a, "f0.txt", 1, "after-rollback");
    assert_ne!(l2, rb);
    w.sync(&b);
    assert_eq!(w.main_of(&b.repo), l2);
    let entries = w.local_entries(&b);
    let last = entries.last().unwrap();
    assert_eq!(last["kind"], "rollback", "{entries:?}");
    assert_eq!(
        last["state"], "landed",
        "服务器落了 rollback 且之后又有新落地，本机跟上后条目仍应为 landed：{entries:?}"
    );
    let m = w.open_machine(&b);
    assert!(
        m.state.alarms().unwrap().is_empty(),
        "{:?}",
        m.state.alarms()
    );
}

#[test]
fn legacy_server_rollback_without_upto_settles_via_compat() {
    let w = World::new("rollback-legacy-server-compat");
    let a = w.machine("alpha");
    let b = w.machine("beta");
    let start = w.main_of(&w.server);
    let l1 = land_to_server(&w, &a, "f0.txt", 1, "first");
    w.sync(&b);
    assert_eq!(w.main_of(&b.repo), l1);

    w.ok(&b.repo, &["revert", "--to", &start, "--no-wait"]);
    w.local_queue_run(&b);
    w.sync(&b);
    let srv_entries = w.ok(&w.server, &["queue", "ls", "--all"])["entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let srv_rb = srv_entries
        .iter()
        .find(|e| e["kind"] == "rollback")
        .expect("server rollback entry");
    let srv_rb_id = srv_rb["entry"].as_i64().unwrap();

    // 模拟旧内核服务器：退回提交只有 Aigit-Rollback、缺少 Aigit-Rollback-Upto。
    let start_tree = w.git(&w.server, &["rev-parse", &format!("{start}^{{tree}}")]);
    let legacy_msg = format!("legacy rollback\n\nAigit-Rollback: {start}\nAigit-Revert: {l1}\n");
    let legacy_commit = w.git(
        &w.server,
        &["commit-tree", &start_tree, "-p", &l1, "-m", &legacy_msg],
    );
    rusqlite::Connection::open(w.server.join("aigit/state.db"))
        .unwrap()
        .execute(
            "UPDATE queue SET candidate=?1, state='landing' WHERE id=?2",
            rusqlite::params![legacy_commit, srv_rb_id],
        )
        .unwrap();
    w.git(&w.server, &["update-ref", common::MAIN, &legacy_commit]);
    w.ok(&w.server, &["ls"]);

    // 之后主干重新落回同样修改（避免本机重跑时走 noop）：本机条目必须由 compat 写入拒绝并干净收尾，不卡在 waiting。
    w.sync(&a);
    w.ok(&a.wt, &["sync"]);
    let l2 = land_to_server(&w, &a, "f0.txt", 1, "first");
    assert_ne!(l2, legacy_commit);
    w.sync(&b);
    w.local_queue_run(&b);
    assert_eq!(w.main_of(&b.repo), l2);
    let entries = w.local_entries(&b);
    let last = entries.last().unwrap();
    assert_eq!(last["kind"], "rollback", "{entries:?}");
    assert_eq!(
        last["state"], "rejected",
        "旧服缺 Aigit-Rollback-Upto 时应经 compat 收尾，不卡在 waiting：{entries:?}"
    );
    assert!(
        last["detail"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("服务器已经完成了这次退回主干"),
        "{last}"
    );
}
