//! 测试在进程里建图时不受外面的 `AIGIT_DIR` 影响：`Repo::discover` 与 `Repo::open` 都不读
//! 环境变量 `AIGIT_DIR`，数据目录固定为 `<git 公共目录>/aigit`（或 `Repo::open` 显式给的目录）。
//!
//! 进程里改环境变量会影响同时跑的别的测试，所以把自己再起一遍、只在子进程里设 `AIGIT_DIR`。

mod common;

use aigit_graph::{Graph, Repo};
use aigit_plugin_kit::testing::{WAIT_LIMIT, run_output_timeout, test_path};
use common::Lab;
use std::process::Command;

const CHILD: &str = "AIGIT_GRAPH_HERMETIC_CHILD";

#[test]
fn open_ignores_outer_aigit_dir() {
    if std::env::var_os(CHILD).is_some() {
        child();
        return;
    }
    let scratch =
        std::env::temp_dir().join(format!("aigit-graph-hermetic-outer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let outer = scratch.join("aigit-dir");
    let home = scratch.join("home");
    let gitconfig = scratch.join("gitconfig");
    std::fs::create_dir_all(&outer).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(&gitconfig, "").unwrap();

    let mut cmd = Command::new(std::env::current_exe().unwrap());
    aigit_plugin_kit::aigit::clear_detached_env(&mut cmd);
    cmd.args(["open_ignores_outer_aigit_dir", "--exact", "--nocapture"])
        .env(CHILD, "1")
        .env("AIGIT_DIR", &outer)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_GLOBAL", &gitconfig)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("PATH", test_path([]));
    let out = run_output_timeout("aigit-graph hermetic child", &mut cmd, WAIT_LIMIT);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "child failed: {text}");
    assert!(
        text.contains("1 passed"),
        "child did not run the test: {text}"
    );
    // 外面那个数据目录一点没被写。
    let written: Vec<_> = std::fs::read_dir(&outer).unwrap().collect();
    let _ = std::fs::remove_dir_all(&scratch);
    assert!(
        written.is_empty(),
        "outer AIGIT_DIR was written: {written:?}"
    );
}

/// 子进程里：外面设了 `AIGIT_DIR`。
fn child() {
    let _outer = std::path::PathBuf::from(std::env::var_os("AIGIT_DIR").unwrap());
    let lab = Lab::new("hermetic");
    let commit = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);

    let repo = lab.graph_repo();
    assert_eq!(repo.cache_dir(), lab.cache_dir());
    let g = Graph::build(&repo, &commit).unwrap();
    assert!(g.stats.parsed_blobs > 0, "{:?}", g.stats);
    assert!(!lab.cache_files().is_empty());

    // 即使在目标仓库目录里设了外部 `AIGIT_DIR`，`Repo::discover` 也始终用 `<git 公共目录>/aigit`。
    std::env::set_current_dir(lab.repo()).unwrap();
    let discovered = Repo::discover(&lab.repo()).unwrap();
    assert_eq!(
        std::fs::canonicalize(discovered.cache_dir()).unwrap(),
        std::fs::canonicalize(lab.cache_dir()).unwrap()
    );
}
