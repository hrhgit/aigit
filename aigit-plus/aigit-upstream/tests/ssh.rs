//! 经 ssh 的远端：`aigit-upstream.ssh` 换成一个本地的假 ssh（照 `GIT_SSH_COMMAND`），
//! 远端地址写成 `主机:路径`。连服务器那条线和 git 的推拉都经过它。

mod common;
use common::{World, write_exec};

#[test]
fn an_ssh_remote_goes_through_the_ssh_command() {
    let w = World::new("ssh");
    let a = w.machine("alpha");
    let log = w.root.join("ssh.log");
    let fake = w.root.join("bin").join("fake-ssh");
    // 最后两个参数是主机和要在那边运行的命令；前面的选项（端口、-o …）不管。
    write_exec(
        &fake,
        &format!(
            "#!/bin/sh\nwhile [ $# -gt 2 ]; do shift; done\necho \"$1 $2\" >> '{}'\nexec sh -c \"$2\"\n",
            log.display()
        ),
    );
    let url = format!("serverhost:{}", w.server.display());
    w.git(&a.repo, &["remote", "set-url", "origin", &url]);
    w.git(
        &a.repo,
        &["config", "aigit-upstream.ssh", fake.to_str().unwrap()],
    );
    w.edit(&a, "f0.txt", 1, "over ssh");
    w.sync(&a);
    let change = w.change(&a);
    assert_eq!(
        w.aigit(&w.server, &["show", &change, "--json"]).code,
        0,
        "版本送到了服务器"
    );
    let said = std::fs::read_to_string(&log).unwrap();
    assert!(
        said.lines()
            .any(|l| l.starts_with("serverhost aigit-upstream serve '")),
        "{said}"
    );
    assert!(
        said.lines().any(|l| l.contains("git-receive-pack")),
        "git 推也经它：{said}"
    );
}
