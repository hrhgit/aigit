//! Section 3 (F-05) 主干防退回、`main_in` 错误分级与 `reset` 回归测试：
//! - 客户端只保留 `refs/aigit/upstream/main` 单引用，升级时自动清理旧 `refs/aigit/upstream/seen`；
//! - `carries_from` 遇对象缺失/git 错向上报错，不再吞成 `false`；
//! - `main_in` 的瞬时错误（`busy`/`main_moved`/`stale_session`/`aigit`）不记 `main_conflict`/`apart`，
//!   真分叉无 `paths` 时警报正文不出现字面 `null`；
//! - `reset` 对 `aigit.main` 去首尾空白，且按 `-z` 列工作树并跳过 `bare`/`prunable`。

mod common;

use aigit_plugin_kit::git::{Git, MAIN_REF};
use aigit_upstream::link::{Link, LinkResult};
use aigit_upstream::machine::Machine;
use aigit_upstream::mainline;
use aigit_upstream::up::UPSTREAM_MAIN;
use common::World;
use serde_json::{Value, json};

struct FakeMainInLink {
    server_main: String,
    reply: Value,
}

impl Link for FakeMainInLink {
    fn call(&mut self, req: Value) -> LinkResult<Value> {
        match req["op"].as_str().unwrap_or("") {
            "main_in" => Ok(self.reply.clone()),
            other => panic!("unexpected op {other}: {req}"),
        }
    }
    fn pushes(&mut self) -> Vec<Value> {
        vec![]
    }
    fn push(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        Ok(())
    }
    fn fetch(&mut self, _refspecs: &[String]) -> LinkResult<()> {
        let _ = &self.server_main;
        Ok(())
    }
}

#[test]
fn single_ref_cleans_legacy_seen_and_propagates_carries_from_errors() {
    let w = World::new("wire-ml-single-ref");
    let a = w.machine("alpha");
    w.sync(&a);

    // 1. 正常同步后只有 refs/aigit/upstream/main，不再创建 refs/aigit/upstream/seen。
    let m = Machine::from_git(Git::discover(&a.repo, false).unwrap()).unwrap();
    assert!(m.run.rev(UPSTREAM_MAIN).unwrap().is_some());
    assert!(
        m.run.rev("refs/aigit/upstream/seen").unwrap().is_none(),
        "客户端只应保留单个引用 refs/aigit/upstream/main，不应再建 seen 引用"
    );

    // 2. 模拟升级前残留的 refs/aigit/upstream/seen：下次同步应在一处清掉。
    let cur = m.run.rev(UPSTREAM_MAIN).unwrap().unwrap();
    w.git(&a.repo, &["update-ref", "refs/aigit/upstream/seen", &cur]);
    w.sync(&a);
    assert!(
        m.run.rev("refs/aigit/upstream/seen").unwrap().is_none(),
        "升级同步后应清掉旧的 refs/aigit/upstream/seen"
    );

    // 3. carries_from 遇无效提交对象（退出码 128）必须返回 Err，不得吞成 Ok(false)。
    let res = mainline::carries_from(
        &m.run,
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
        &cur,
        &cur,
    );
    assert!(
        res.is_err(),
        "carries_from 查不存在对象应报 git 错，不得吞成 Ok(false)：{res:?}"
    );
}

#[test]
fn main_in_transient_errors_never_alarm_and_divergence_omits_null_paths() {
    let w = World::new("wire-ml-mainin-err");
    let a = w.machine("alpha");
    w.sync(&a);
    let srv_main = w.main_of(&w.server);

    // 在 alpha main 分支做一个本地提交，确保 up::main 会发 main_in。
    std::fs::write(a.repo.join("local.txt"), "local\n").unwrap();
    w.git(&a.repo, &["add", "local.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "local"]);
    w.ok(&a.repo, &["status"]);

    let mut m = Machine::from_git(Git::discover(&a.repo, false).unwrap()).unwrap();
    m.run.exe = Some(common::aigit_bin().into());
    m.run.envs = w.env.clone();
    m.server_main = Some(srv_main.clone());

    // 1. 一时的错误（busy / main_moved / stale_session / aigit）不记警报。
    for code in ["busy", "main_moved", "stale_session", "aigit"] {
        let mut link = FakeMainInLink {
            server_main: srv_main.clone(),
            reply: json!({"ok": false, "error": code, "message": format!("transient {code}"), "data": null}),
        };
        aigit_upstream::up::main(&mut m, &mut link).unwrap();
        let alarms = m.state.alarms().unwrap();
        assert!(
            alarms.is_empty(),
            "瞬时错误 {code} 不得记成 main_conflict 或其他警报：{alarms:?}"
        );
    }

    // 2. 真分叉（conflict）且 data.paths 缺失/null 时，记 main_conflict，正文不含字面 "null"。
    let mut link_no_paths = FakeMainInLink {
        server_main: srv_main.clone(),
        reply: json!({"ok": false, "error": "conflict", "message": "主干冲突", "data": null}),
    };
    aigit_upstream::up::main(&mut m, &mut link_no_paths).unwrap();
    let alarms = m.state.alarms().unwrap();
    let (_, text, _) = alarms
        .iter()
        .find(|(k, _, _)| k == "main_conflict")
        .unwrap_or_else(|| panic!("conflict 应记 main_conflict：{alarms:?}"));
    assert!(
        !text.contains("null"),
        "无 paths 时警报正文不得出现字面 null：{text}"
    );

    // 3. 真分叉且带 paths 数组时，正文列出路径。
    m.state.clear_alarm("main_conflict").unwrap();
    let mut link_paths = FakeMainInLink {
        server_main: srv_main,
        reply: json!({"ok": false, "error": "conflict", "message": "主干冲突", "data": {"paths": ["a.txt", "b.txt"]}}),
    };
    aigit_upstream::up::main(&mut m, &mut link_paths).unwrap();
    let alarms2 = m.state.alarms().unwrap();
    let (_, text2, _) = alarms2
        .iter()
        .find(|(k, _, _)| k == "main_conflict")
        .unwrap();
    assert!(
        text2.contains("a.txt") && text2.contains("b.txt"),
        "带 paths 时警报正文应包含路径：{text2}"
    );
}

#[test]
fn reset_trims_aigit_main_and_skips_prunable_worktree() {
    let w = World::new("wire-ml-reset");
    let a = w.machine("alpha");
    w.sync(&a);
    let srv_main = w.main_of(&w.server);

    // 制造一个已删目录的 prunable 工作树，并把 aigit.main 设成带首尾空白的 "  main  "。
    let gone_wt = w.root.join("alpha-prunable");
    w.git(
        &a.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "tmp-gone",
            gone_wt.to_str().unwrap(),
        ],
    );
    std::fs::remove_dir_all(&gone_wt).unwrap();

    // 在 alpha 主工作目录（检出 main）上做一个本地提交，再设带空格的 aigit.main。
    std::fs::write(a.repo.join("dirty_main.txt"), "x\n").unwrap();
    w.git(&a.repo, &["add", "dirty_main.txt"]);
    w.git(&a.repo, &["commit", "-q", "-m", "ahead"]);
    let ahead = w.git(&a.repo, &["rev-parse", "HEAD"]);
    w.git(&a.repo, &["update-ref", MAIN_REF, &ahead]);
    w.git(&a.repo, &["config", "aigit.main", "  main  "]);

    let r = w.aigit(&a.repo, &["upstream", "reset", "--json"]);
    assert_eq!(r.code, 0, "reset 应去空白并成功：{} {}", r.out, r.err);
    assert_eq!(r.json["branch"], "main", "{}", r.out);
    assert_eq!(w.git(&a.repo, &["rev-parse", "HEAD"]), srv_main);
    assert_eq!(w.main_of(&a.repo), srv_main);
}
