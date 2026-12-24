//! 同一路径下重放小型多机测试。上一轮的磁盘改动不能带到下一轮。
mod common;

use common::Cluster;
use std::fs;

#[test]
fn replay_restores_remote_centers_and_linked_worktrees_together() {
    let cluster = Cluster::new("replay", &["alpha", "beta"]);
    let (a, b) = (&cluster.machines[0], &cluster.machines[1]);
    let work = a.connect("work");
    let original = a.main_commit();
    let remote = cluster.remote_refs();
    let ids = [a.machine_id(), b.machine_id()];
    let config = fs::read(&b.inner.gitconfig).unwrap();
    let extra = b.data_dir().join("previous/marker");
    let empty = cluster.root.join("empty");
    fs::create_dir(&empty).unwrap();
    let script = cluster.root.join("script");
    a.inner.write_exec(&script, "#!/bin/sh\nexit 0\n");
    let original_script = fs::metadata(&script).unwrap();
    let mut visited = Vec::new();

    // 两次重放都要拿到最初的内容，包括已删除的文件、空目录和工作树的反向指针。
    cluster.replay_from_here(0..3, |i| {
        visited.push(i);
        let restored = fs::metadata(&script).unwrap();
        assert_eq!(restored.permissions(), original_script.permissions());
        assert_eq!(
            restored.modified().unwrap(),
            original_script.modified().unwrap()
        );
        assert_eq!(cluster.remote_refs(), remote);
        assert_eq!([a.machine_id(), b.machine_id()], ids);
        assert_eq!(fs::read(&b.inner.gitconfig).unwrap(), config);
        assert_eq!(a.main_commit(), original);
        assert!(a.open_changes().is_empty());
        assert_eq!(a.inner.git(&work, &["rev-parse", "HEAD"]), original);
        assert_eq!(
            a.inner.read(&work, "shared.txt"),
            "base line 1\nbase line 2\n"
        );
        assert_eq!(
            b.inner.read(b.repo(), "README.md"),
            "# demo\nline2\nline3\n"
        );
        assert!(!extra.exists());
        assert!(empty.is_dir());

        a.write(&work, "shared.txt", &format!("round {i}\n"));
        a.publish(&work);
        assert_eq!(a.open_changes().len(), 1);
        cluster.delete_remote_ref("refs/heads/main");
        b.inner.append_gitconfig("[test]\n\tround = changed\n");
        fs::remove_file(b.repo().join("README.md")).unwrap();
        fs::create_dir(extra.parent().unwrap()).unwrap();
        fs::write(&extra, "previous").unwrap();
        fs::remove_dir(&empty).unwrap();
        fs::remove_file(&script).unwrap();
    });
    assert_eq!(visited, [0, 1, 2]);

    let roots = cluster.all_roots();
    cluster.stop_and_assert_clean();
    for root in roots {
        assert_eq!(root.exists(), std::env::var_os("AIGIT_TEST_KEEP").is_some());
    }
}
