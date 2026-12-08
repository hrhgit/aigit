//! 测试在进程里建图时不受外面的 `AIGIT_DIR` 影响：`Repo::open` 用明确给出的数据目录，
//! 正式命令用的 `Repo::discover` 照旧认 `AIGIT_DIR`。
//!
//! 进程里改环境变量会影响同时跑的别的测试，所以把自己再起一遍、只在子进程里设 `AIGIT_DIR`。

mod common;

use aigit_graph::{Graph, Repo};
use common::Lab;
use std::process::Command;

const CHILD: &str = "AIGIT_GRAPH_HERMETIC_CHILD";

#[test]
fn open_ignores_outer_aigit_dir() {
    if std::env::var_os(CHILD).is_some() {
        child();
        return;
    }
    let outer =
        std::env::temp_dir().join(format!("aigit-graph-hermetic-outer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outer);
    std::fs::create_dir_all(&outer).unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["open_ignores_outer_aigit_dir", "--exact", "--nocapture"])
        .env(CHILD, "1")
        .env("AIGIT_DIR", &outer)
        .output()
        .unwrap();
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
    let _ = std::fs::remove_dir_all(&outer);
    assert!(
        written.is_empty(),
        "outer AIGIT_DIR was written: {written:?}"
    );
}

/// 子进程里：外面设了 `AIGIT_DIR`。
fn child() {
    let outer = std::path::PathBuf::from(std::env::var_os("AIGIT_DIR").unwrap());
    let lab = Lab::new("hermetic");
    let commit = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);

    let repo = lab.graph_repo();
    assert_eq!(repo.cache_dir(), lab.cache_dir());
    let g = Graph::build(&repo, &commit).unwrap();
    assert!(g.stats.parsed_blobs > 0, "{:?}", g.stats);
    assert!(!lab.cache_files().is_empty());

    let default = Repo::open_default(&lab.repo()).unwrap();
    assert_eq!(default.cache_dir(), lab.cache_dir());

    // 正式的命令照 git 认 `GIT_DIR` 的做法，在它自己的仓库里运行时仍认 `AIGIT_DIR`
    // （`aigit_plugin_kit::git::Git::discover`：目标就是当前目录所在的仓库时才用）。
    // 子进程里只跑这一个测试，改当前目录不影响别的测试。
    std::env::set_current_dir(lab.repo()).unwrap();
    let discovered = Repo::discover(&lab.repo()).unwrap();
    assert_eq!(discovered.cache_dir(), outer.join("graph"));
}
