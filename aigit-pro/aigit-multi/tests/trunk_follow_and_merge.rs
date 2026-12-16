//! 端到端场景 1、2：主干落后跟上（含工作目录盘上内容更新与 `--main-only`）与并行无冲突分叉合并收敛。

mod common;
use common::Cluster;
use std::fs;

/// 场景 1：甲落地，乙一轮后主干到甲的落地，乙的工作目录跟上后盘上有甲的内容。
#[test]
fn scenario1_behind_advances_and_workdir_gets_content() {
    let cluster = Cluster::new("s1-behind", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");

    a.write(&wa, "from_alpha.txt", "hello from alpha\n");
    a.land(&wa);
    let alpha_main = a.main_commit();

    let ra = a.run_once_ok();
    assert_eq!(ra["pushed_main"], true);
    assert_eq!(ra["trunk_relation"], "same");

    // 乙跑一轮：本机在后 -> advance(shared: true) 直接跟上甲的落地。
    let rb = b.run_once_ok();
    assert_eq!(rb["advanced_main"], true, "{rb}");
    assert_eq!(rb["trunk_relation"], "same", "{rb}");
    assert_eq!(b.main_commit(), alpha_main);

    // 乙的工作目录跟上主干后，盘上有甲的内容。
    b.sync_workdir(&wb);
    assert_eq!(
        fs::read_to_string(wb.join("from_alpha.txt")).unwrap(),
        "hello from alpha\n"
    );

    // 核对 status JSON 与文字输出里的 relation 与 synced_shared。
    let st_b = b.status_json();
    assert_eq!(st_b["trunk"]["local"], alpha_main);
    assert_eq!(st_b["trunk"]["shared"], alpha_main);
    assert_eq!(st_b["trunk"]["synced_shared"], alpha_main);
    assert_eq!(st_b["trunk"]["relation"], "same");
    assert_eq!(st_b["trunk"]["unshared_landings"], 0);
    assert_eq!(
        st_b["trunk"]["pending_yield_rollbacks"],
        serde_json::json!([])
    );
    let text = aigit_multi::status::render(&st_b);
    assert!(text.contains("一样"), "{text}");
    assert!(text.contains("上次合上"), "{text}");

    // 现状单也带上 synced_shared。
    let am = cluster.remote_manifest_json(&a.machine_id());
    let bm = cluster.remote_manifest_json(&b.machine_id());
    assert_eq!(am["synced_shared"], alpha_main);
    assert_eq!(bm["synced_shared"], alpha_main);
}

/// 场景 1 补充：`--main-only` 模式下同样自动跟上主干并记录 `synced_shared`。
#[test]
fn scenario1_main_only_advances_when_behind() {
    let cluster = Cluster::new("s1-main-only", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    assert_eq!(
        a.multi(&["install", "origin", "--main-only", "--json"])
            .code,
        0
    );
    assert_eq!(
        b.multi(&["install", "origin", "--main-only", "--json"])
            .code,
        0
    );
    a.stop_sync();
    b.stop_sync();
    a.config("aigit-multi.pushInterval", "0");
    b.config("aigit-multi.pushInterval", "0");

    let wa = a.connect("wa");
    let wb = b.connect("wb");
    a.write(&wa, "only_main.txt", "main only payload\n");
    a.land(&wa);
    let alpha_main = a.main_commit();

    a.run_once_ok();
    let rb = b.run_once_ok();
    assert_eq!(rb["advanced_main"], true);
    assert_eq!(b.main_commit(), alpha_main);
    b.sync_workdir(&wb);
    assert_eq!(
        fs::read_to_string(wb.join("only_main.txt")).unwrap(),
        "main only payload\n"
    );
    assert_eq!(b.status_json()["trunk"]["synced_shared"], alpha_main);
}

/// 分支先经 git pull 拿到他机落地，保留原提交，等正常的共享主干推进。
#[test]
fn git_pull_then_sync_preserves_the_shared_landing_and_clears_the_alarm() {
    let c = Cluster::new("pull-shared", &["alpha", "beta"]);
    let (a, b) = (&c.machines[0], &c.machines[1]);
    a.install_origin();
    b.install_origin();
    let before = b.main_commit();
    let work = a.connect("work");
    a.write(&work, "pulled.txt", "remote\n");
    a.land(&work);
    a.run_once_ok();
    let shared = a.main_commit();
    b.inner
        .git(b.repo(), &["pull", "--ff-only", "origin", "main"]);
    let inspect = || {
        let result = b
            .inner
            .aigit_plain(b.repo(), &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(result.code, 0, "{result:?}");
        b.request(&serde_json::json!({"op":"main"}))
    };
    let pending = inspect();
    assert_eq!(pending["main"], before, "{pending}");
    assert_eq!(pending["mirror"]["at"], shared, "{pending}");
    assert_eq!(pending["mirror"]["reason"], "landing_outside");
    let why = pending["mirror"]["why"].as_str().unwrap();
    assert!(
        why.contains(&shared[..8]) && why.contains("共有主干"),
        "{why}"
    );
    assert!(!why.contains("改掉提交说明"), "{why}");
    b.run_once_ok();
    let caught_up = inspect();
    assert_eq!(caught_up["main"], shared);
    assert_eq!(caught_up["mirror"]["state"], "level", "{caught_up}");
    assert_eq!(b.inner.git(b.repo(), &["rev-parse", "HEAD"]), shared);
}

/// 场景 2：甲乙各落一个不冲突的，几轮后两台主干是同一个提交、第一父线上是甲的落地与并入、
/// 两边落地都在；之后两台不动再跑几轮不再产生新合并提交（收敛）。
#[test]
fn scenario2_diverged_non_conflicting_merges_and_converges() {
    let cluster = Cluster::new("s2-merge", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    a.install_origin();
    b.install_origin();

    let wa = a.connect("wa");
    let wb = b.connect("wb");

    a.write(&wa, "alpha_only.txt", "alpha content\n");
    a.land(&wa);
    let l_alpha = a.main_commit();

    b.write(&wb, "beta_only.txt", "beta content\n");
    b.land(&wb);
    let l_beta = b.main_commit();

    // 甲先推上共有主干。
    let ra1 = a.run_once_ok();
    assert_eq!(ra1["pushed_main"], true);
    assert_eq!(
        cluster
            .remote_refs()
            .get("refs/heads/main")
            .map(String::as_str),
        Some(l_alpha.as_str())
    );

    // 乙分叉且无冲突：建合并提交（第一父 l_alpha，第二父 l_beta），先推后 advance。
    let rb1 = b.run_once_ok();
    assert_eq!(rb1["merged_main"], true, "{rb1}");
    assert_eq!(rb1["pushed_main"], true, "{rb1}");
    assert_eq!(rb1["advanced_main"], true, "{rb1}");
    assert_eq!(rb1["trunk_relation"], "same", "{rb1}");

    let merged_sha = b.main_commit();
    assert_ne!(merged_sha, l_alpha);
    assert_ne!(merged_sha, l_beta);
    assert_eq!(
        cluster
            .remote_refs()
            .get("refs/heads/main")
            .map(String::as_str),
        Some(merged_sha.as_str())
    );

    // 核对合并提交的父提交顺序（第一父是共有主干 l_alpha，第二父是本机主干 l_beta）和提交说明。
    let parents = b
        .inner
        .git(b.repo(), &["show", "-s", "--format=%P", &merged_sha]);
    assert_eq!(parents, format!("{l_alpha} {l_beta}"));
    let subject = b
        .inner
        .git(b.repo(), &["show", "-s", "--format=%s", &merged_sha]);
    assert_eq!(subject, "并入 beta 的 1 次落地");

    // 甲再跑一轮：快进到 merged_sha，两台主干完全一致。
    let ra2 = a.run_once_ok();
    assert_eq!(ra2["advanced_main"], true, "{ra2}");
    assert_eq!(a.main_commit(), merged_sha);
    assert_eq!(b.main_commit(), merged_sha);

    // 共有主干第一父提交线上依次是 merged_sha -> l_alpha -> initial。
    let fp_log = a
        .inner
        .git(a.repo(), &["rev-list", "--first-parent", &merged_sha]);
    let fp: Vec<&str> = fp_log.lines().collect();
    assert_eq!(fp[0], merged_sha);
    assert_eq!(fp[1], l_alpha);

    // 两边落地内容都在两台主干和工作目录上。
    a.sync_workdir(&wa);
    b.sync_workdir(&wb);
    for wt in [&wa, &wb] {
        assert_eq!(
            fs::read_to_string(wt.join("alpha_only.txt")).unwrap(),
            "alpha content\n"
        );
        assert_eq!(
            fs::read_to_string(wt.join("beta_only.txt")).unwrap(),
            "beta content\n"
        );
    }

    // 收敛：两台都不动时，再跑几轮不产生任何新的合并提交。
    for _ in 0..3 {
        let ra = a.run_once_ok();
        let rb = b.run_once_ok();
        assert_eq!(ra["merged_main"], false, "{ra}");
        assert_eq!(rb["merged_main"], false, "{rb}");
        assert_eq!(a.main_commit(), merged_sha);
        assert_eq!(b.main_commit(), merged_sha);
    }
    assert_eq!(a.run_once_ok()["noop"], true);
    assert_eq!(b.run_once_ok()["noop"], true);
}
