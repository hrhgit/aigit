//! 端到端测试（发现 3-1 与 4-4）：
//! 1. `aigit multi install` 在远端机器主分支名与本机不一致时动手前停下（含已有双分支、--main-only、--dry-run），
//!    不改配置、不留本地引用、不动远端；
//! 2. 已接上远端后出现主分支名不一致时，`aigit multi status` 与 `aigit status` 均报 `branch_mismatch` 警报，
//!    统一后自动消警；
//! 3. `aigit multi status` 的近期让路提示超过 24 小时窗口后不再常驻。

mod common;
use common::{Cluster, MULTI, TestRepo};
use serde_json::json;
use std::fs;

fn init_machine_on_branch(
    root: &std::path::Path,
    tag: &str,
    branch: &str,
    remote: &std::path::Path,
) -> TestRepo {
    let r = TestRepo::new(tag, branch, MULTI);
    // TestRepo::new 默认建了 main 分支且没提交；切到目标分支再初始提交。
    r.git(&r.repo, &["checkout", "-q", "-b", branch]);
    r.write(&r.repo, "f.txt", "base\n");
    r.git(&r.repo, &["add", "-A"]);
    r.git(&r.repo, &["commit", "-q", "-m", "init"]);
    r.git(
        &r.repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    r.init_aigit();
    let _ = root;
    r
}

#[test]
fn install_blocks_on_peer_branch_mismatch_even_when_both_branches_exist_and_leaves_no_trace() {
    let base = Cluster::new_with_remote_main("b31-multi-install", &["m1"], false);
    let remote = base.remote.clone();
    // 裸仓 HEAD 指向 main，模拟 git init --bare --initial-branch=main。
    base.machines[0]
        .inner
        .git(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"]);

    // 机器 1 在 master 上建仓并接入远端（写出含 branch: "master" 的现状单）。
    let m1 = init_machine_on_branch(&base.root, "b31-m1", "master", &remote);
    let aigit_exe = m1.aigit.to_string_lossy().into_owned();
    let inst1 = m1.exec(
        MULTI,
        &m1.repo,
        &["install", "origin", "--json"],
        &[("AIGIT_EXE", aigit_exe.as_str()), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(inst1.code, 0, "{} {}", inst1.out, inst1.err);
    let _ = m1.exec(
        MULTI,
        &m1.repo,
        &["stop", "--json"],
        &[("AIGIT_EXE", aigit_exe.as_str())],
        None,
    );
    let remote_before = base.remote_refs();
    assert!(remote_before.contains_key("refs/heads/master"));
    assert!(!remote_before.contains_key("refs/heads/main"));

    // 机器 2 在 main 上建仓并已初始化中心，尝试 --dry-run 和正式 install：均须在步骤 3 停下报 branch_mismatch。
    let m2 = init_machine_on_branch(&base.root, "b31-m2", "main", &remote);
    let aigit2 = m2.aigit.to_string_lossy().into_owned();
    let cfg_before = aigit_plugin_kit::testing::local_config_keys(&m2);
    let refs_before = m2.git(&m2.repo, &["for-each-ref"]);

    let dry = m2.exec(
        MULTI,
        &m2.repo,
        &["install", "origin", "--dry-run", "--json"],
        &[("AIGIT_EXE", aigit2.as_str()), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(dry.code, 0, "dry-run must fail: {} {}", dry.out, dry.err);
    assert_eq!(dry.json["error"], "branch_mismatch", "{}", dry.out);

    let fail = m2.exec(
        MULTI,
        &m2.repo,
        &["install", "origin", "--json"],
        &[("AIGIT_EXE", aigit2.as_str()), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(
        fail.code, 0,
        "install must block: {} {}",
        fail.out, fail.err
    );
    assert_eq!(fail.json["error"], "branch_mismatch", "{}", fail.out);
    let msg = fail.json["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("步骤 3")
            && msg.contains("远端上的机器用的是 master，本机是 main")
            && msg.contains("git checkout master"),
        "unexpected message: {msg}"
    );

    // 核对：机器 2 未写任何配置、未留本地多机引用、未建 multi/ 目录；远端未被改动。
    assert_eq!(
        aigit_plugin_kit::testing::local_config_keys(&m2),
        cfg_before
    );
    assert_eq!(m2.git(&m2.repo, &["for-each-ref"]), refs_before);
    assert!(!m2.data_dir().join("multi").exists());
    assert_eq!(base.remote_refs(), remote_before);

    // 即使远端上额外存在一个 refs/heads/main（例如被人手工推过），只要活跃对端现状单声明的是 master，仍须拦住。
    let m2_head = m2.git(&m2.repo, &["rev-parse", "HEAD"]);
    m2.git(
        &m2.repo,
        &[
            "push",
            "-q",
            "origin",
            &format!("{m2_head}:refs/heads/main"),
        ],
    );
    let fail_both = m2.exec(
        MULTI,
        &m2.repo,
        &["install", "origin", "--json"],
        &[("AIGIT_EXE", aigit2.as_str()), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(fail_both.code, 0);
    assert_eq!(
        fail_both.json["error"], "branch_mismatch",
        "{}",
        fail_both.out
    );
    assert!(
        fail_both.json["message"]
            .as_str()
            .unwrap_or("")
            .contains("远端上的机器用的是 master，本机是 main"),
        "{}",
        fail_both.out
    );

    let _ = m1.exec(
        MULTI,
        &m1.repo,
        &["uninstall", "--json"],
        &[("AIGIT_EXE", aigit_exe.as_str())],
        None,
    );
    base.stop_and_assert_clean();
}

#[test]
fn install_blocks_when_remote_only_has_other_branch_in_main_only_mode() {
    let base = Cluster::new_with_remote_main("b31-mainonly", &["m1"], false);
    let remote = base.remote.clone();

    // 机器 1 用 --main-only 推上 master（远端无现状单，只有 refs/heads/master）。
    let m1 = init_machine_on_branch(&base.root, "b31-mo-m1", "master", &remote);
    let aigit1 = m1.aigit.to_string_lossy().into_owned();
    let inst1 = m1.exec(
        MULTI,
        &m1.repo,
        &["install", "origin", "--main-only", "--json"],
        &[("AIGIT_EXE", aigit1.as_str()), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_eq!(inst1.code, 0, "{} {}", inst1.out, inst1.err);
    let _ = m1.exec(
        MULTI,
        &m1.repo,
        &["stop", "--json"],
        &[("AIGIT_EXE", aigit1.as_str())],
        None,
    );

    let m2 = init_machine_on_branch(&base.root, "b31-mo-m2", "main", &remote);
    let aigit2 = m2.aigit.to_string_lossy().into_owned();
    let fail = m2.exec(
        MULTI,
        &m2.repo,
        &["install", "origin", "--json"],
        &[("AIGIT_EXE", aigit2.as_str()), ("AIGIT_NO_RUNNER", "1")],
        None,
    );
    assert_ne!(fail.code, 0);
    assert_eq!(fail.json["error"], "branch_mismatch", "{}", fail.out);
    assert!(
        fail.json["message"]
            .as_str()
            .unwrap_or("")
            .contains("远端已有分支 master"),
        "{}",
        fail.out
    );

    let _ = m1.exec(
        MULTI,
        &m1.repo,
        &["uninstall", "--json"],
        &[("AIGIT_EXE", aigit1.as_str())],
        None,
    );
    base.stop_and_assert_clean();
}

#[test]
fn runtime_branch_mismatch_raises_alarm_in_multi_and_core_status_and_clears_when_aligned() {
    let cluster = Cluster::new("b31-runtime-alarm", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    // 正常状态：两台都在 main，现状单记录 branch="main"，无警报。
    let st_b0 = b.status_json();
    assert_eq!(st_b0["alarms"], json!([]), "{st_b0}");
    assert!(
        st_b0["machines"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["branch"] == "main"),
        "{st_b0}"
    );

    // 接上之后，甲被改成另一主分支 dev 并同步一轮。
    a.inner.git(a.repo(), &["checkout", "-q", "-b", "dev"]);
    a.config("aigit.main", "dev");
    a.run_once_ok();

    // 乙跑一轮拿到甲的新现状单 -> multi status 与 aigit status 均报 branch_mismatch。
    b.run_once_ok();
    let st_b1 = b.status_json();
    assert!(
        st_b1["alarms"].as_array().unwrap().iter().any(|x| {
            x["kind"] == "branch_mismatch"
                && x["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("dev") && t.contains("main"))
        }),
        "expected branch_mismatch alarm on beta: {st_b1}"
    );
    let core_b = b.inner.aigit(b.repo(), &["status", "--json"]);
    let has_core_alarm = core_b["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "multi")
        .and_then(|p| p["alarms"].as_array())
        .is_some_and(|arr| arr.iter().any(|x| x["kind"] == "branch_mismatch"));
    assert!(
        has_core_alarm,
        "aigit status must surface branch_mismatch alarm: {core_b}"
    );

    // 甲改回 main 并同步，乙拉回后警报自动消失。
    a.inner.git(a.repo(), &["checkout", "-q", "main"]);
    a.config("aigit.main", "main");
    a.run_once_ok();
    b.run_once_ok();
    let st_b2 = b.status_json();
    assert!(
        !st_b2["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["kind"] == "branch_mismatch"),
        "branch_mismatch alarm must clear after aligning: {st_b2}"
    );

    cluster.stop_and_assert_clean();
}

#[test]
fn recent_yield_hint_expires_after_window_and_renders_multiple_yields_concisely() {
    let cluster = Cluster::new("ux-recent-yield-expiry", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");
    a.write(&wa, "shared.txt", "alpha wins\nbase line 2\n");
    a.land(&wa);
    a.run_once_ok();

    b.write(&wb, "shared.txt", "beta loses\nbase line 2\n");
    b.land(&wb);
    let beta_landing = b.main_commit();
    assert_eq!(b.run_once_ok()["yielded"], true);
    assert_eq!(b.run_once_ok()["merged_main"], true);

    // 刚让路完：在 24 小时窗口内出现 1 条近期让路，文字只有一行“近期让路：...”。
    let st_now = b.status_json();
    let yields_now = st_now["recent_yields"].as_array().unwrap();
    assert_eq!(yields_now.len(), 1, "{st_now}");
    let yield_at = yields_now[0]["at"].as_i64().unwrap();
    let txt_now = aigit_multi::status::render(&st_now);
    assert_eq!(txt_now.matches("近期让路：").count(), 1, "{txt_now}");

    // 超过 24 小时窗口后不再常驻。
    let repo = aigit_multi::Repo::discover(b.repo()).unwrap();
    let mut center = aigit_multi::CenterConn::new(&repo.common_dir);
    let main_info = center.main_info(true).unwrap();
    let expired = aigit_multi::recent_yields::collect_within(
        &repo,
        &mut center,
        &main_info.machine,
        &main_info.main,
        yield_at + aigit_multi::recent_yields::RECENT_YIELD_WINDOW_SECS + 10,
        aigit_multi::recent_yields::RECENT_YIELD_WINDOW_SECS,
        true,
    )
    .unwrap();
    assert!(
        expired.is_empty(),
        "recent yields must expire past window: {expired:?}"
    );

    // 渲染多条近期让路时仍只占一行并带“等 N 次”和 git show。
    let mut multi_st = st_now.clone();
    multi_st["recent_yields"] = json!([
        {
            "landing": beta_landing,
            "yield_commit": "aaaa111122223333",
            "change": "cccc1111",
            "title": "t1",
            "dir": wb.to_string_lossy(),
            "at": yield_at
        },
        {
            "landing": "bbbb111122223333",
            "yield_commit": "aaaa111122223333",
            "change": "cccc2222",
            "title": "t2",
            "dir": null,
            "at": yield_at
        }
    ]);
    let multi_txt = aigit_multi::status::render(&multi_st);
    let yield_line = multi_txt
        .lines()
        .find(|l| l.starts_with("近期让路："))
        .unwrap_or_else(|| panic!("missing 近期让路 line:\n{multi_txt}"));
    assert!(
        yield_line.contains("等 2 次")
            && yield_line.contains(&format!("git show {}", &beta_landing[..8])),
        "{yield_line}"
    );
    assert_eq!(multi_txt.matches("近期让路：").count(), 1, "{multi_txt}");

    // 确认测试目录没有额外脏状态。
    assert!(fs::metadata(b.repo()).is_ok());
    cluster.stop_and_assert_clean();
}
