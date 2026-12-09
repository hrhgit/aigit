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

fn write_tagged_fake_ssh(path: &std::path::Path, tag: &str, log: &std::path::Path) {
    write_exec(
        path,
        &format!(
            "#!/bin/sh\n\
             all=\"$*\"\n\
             while [ $# -gt 2 ]; do shift; done\n\
             printf '%s|%s|%s|%s\\n' '{tag}' \"$all\" \"$1\" \"$2\" >> '{}'\n\
             exec sh -c \"$2\"\n",
            log.display(),
        ),
    );
}

#[test]
fn git_ssh_command_env_is_used_by_install_control_channel_and_git_transfer() {
    let w = World::new("ssh-env-fallback");
    let log = w.root.join("ssh-env.log");
    let fake_env = w.root.join("bin").join("fake-env-ssh");
    write_tagged_fake_ssh(&fake_env, "ENV", &log);
    let env_cmd = format!("'{}' -i /fake/key", fake_env.display());

    // 造一个与服务器分叉的本机仓库，让 install 同时经过控制通道探针与初始分叉 git fetch。
    let repo = w.root.join("cli-env");
    w.git(
        &w.root,
        &["clone", "-q", w.server.to_str().unwrap(), "cli-env"],
    );
    w.git(&repo, &["config", "user.name", "T"]);
    w.git(&repo, &["config", "user.email", "t@t"]);
    w.ok(&repo, &["init"]);
    std::fs::write(repo.join("local_only.txt"), "diverge\n").unwrap();
    w.git(&repo, &["add", "local_only.txt"]);
    w.git(&repo, &["commit", "-q", "-m", "local diverge"]);
    let local_head = w.git(&repo, &["rev-parse", "HEAD"]);
    w.git(&repo, &["update-ref", common::MAIN, &local_head]);

    // 让服务器主干也前进一步，触发 install 分叉拉取。
    let srv_wt = w.root.join("srv-wt");
    w.ok(&w.server, &["connect", srv_wt.to_str().unwrap()]);
    std::fs::write(srv_wt.join("srv_only.txt"), "srv\n").unwrap();
    w.ok(&srv_wt, &["publish"]);
    w.ok(&srv_wt, &["land", "--no-wait"]);
    w.server_queue_run();

    // 不配 aigit-upstream.ssh，只把远端改成 ssh 地址并通过 GIT_SSH_COMMAND 传钥匙。
    let url = format!("serverhost:{}", w.server.display());
    w.git(&repo, &["remote", "set-url", "origin", &url]);

    let inst = w
        .cmd(std::path::Path::new(common::UPSTREAM), &repo)
        .args(["install", "--json"])
        .env("GIT_SSH_COMMAND", &env_cmd)
        .output()
        .unwrap();
    assert!(
        inst.status.success(),
        "未配 aigit-upstream.ssh 时 install 应走 GIT_SSH_COMMAND：{} {}",
        String::from_utf8_lossy(&inst.stdout),
        String::from_utf8_lossy(&inst.stderr),
    );
    let inst_json: serde_json::Value = serde_json::from_slice(&inst.stdout).unwrap();
    assert_eq!(
        inst_json["diverged"], true,
        "分叉拉取应成功检出：{inst_json}"
    );

    // 建工作目录写改动并经 GIT_SSH_COMMAND 同步，确认控制通道与 git push 均用同一个命令。
    let wt = w.root.join("cli-wt");
    w.ok(&repo, &["connect", wt.to_str().unwrap()]);
    std::fs::write(wt.join("new.txt"), "hello\n").unwrap();
    w.ok(&wt, &["publish"]);
    let sync = w
        .cmd(std::path::Path::new(common::UPSTREAM), &repo)
        .args(["--json"])
        .env("GIT_SSH_COMMAND", &env_cmd)
        .output()
        .unwrap();
    assert!(
        sync.status.success(),
        "同步应走 GIT_SSH_COMMAND：{} {}",
        String::from_utf8_lossy(&sync.stdout),
        String::from_utf8_lossy(&sync.stderr),
    );

    let said = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        said.lines()
            .any(|l| l.starts_with("ENV|-i /fake/key ") && l.contains("aigit-upstream serve")),
        "控制通道应走带参数的 GIT_SSH_COMMAND：{said}"
    );
    assert!(
        said.lines()
            .any(|l| l.starts_with("ENV|-i /fake/key ") && l.contains("git-upload-pack")),
        "install 分叉拉取应走 GIT_SSH_COMMAND：{said}"
    );
    assert!(
        said.lines()
            .any(|l| l.starts_with("ENV|-i /fake/key ") && l.contains("git-receive-pack")),
        "PipeLink 推送应走 GIT_SSH_COMMAND：{said}"
    );
}

#[test]
fn explicit_config_ssh_literal_overrides_git_ssh_command() {
    let w = World::new("ssh-explicit-literal");
    let a = w.machine("alpha");
    let log = w.root.join("ssh-explicit.log");
    let path_bin = w.root.join("path-bin");
    std::fs::create_dir_all(&path_bin).unwrap();
    let path_ssh = path_bin.join("ssh");
    let env_ssh = w.root.join("bin").join("env-ssh");
    write_tagged_fake_ssh(&path_ssh, "PATH_SSH", &log);
    write_tagged_fake_ssh(&env_ssh, "ENV_SSH", &log);

    let url = format!("serverhost:{}", w.server.display());
    w.git(&a.repo, &["remote", "set-url", "origin", &url]);
    // 显式配成字面量 "ssh"：必须覆盖环境变量里的 GIT_SSH_COMMAND（无论控制通道还是推拉）。
    w.git(&a.repo, &["config", "aigit-upstream.ssh", "ssh"]);
    w.edit(&a, "f0.txt", 1, "explicit ssh");

    let base_path = std::env::var("PATH").unwrap_or_default();
    let wrapped_path = format!("{}:{base_path}", path_bin.display());
    let sync = w
        .cmd(std::path::Path::new(common::UPSTREAM), &a.repo)
        .args(["--json"])
        .env("PATH", &wrapped_path)
        .env("GIT_SSH_COMMAND", env_ssh.to_str().unwrap())
        .output()
        .unwrap();
    assert!(
        sync.status.success(),
        "{} {}",
        String::from_utf8_lossy(&sync.stdout),
        String::from_utf8_lossy(&sync.stderr),
    );

    let said = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        said.lines()
            .any(|l| l.starts_with("PATH_SSH|") && l.contains("aigit-upstream serve")),
        "控制通道应走显式配的 ssh：{said}"
    );
    assert!(
        said.lines()
            .any(|l| l.starts_with("PATH_SSH|") && l.contains("git-receive-pack")),
        "推拉也应走显式配的 ssh 而非 GIT_SSH_COMMAND：{said}"
    );
    assert!(
        !said.contains("ENV_SSH|"),
        "显式配了 aigit-upstream.ssh=ssh 时不得落回 GIT_SSH_COMMAND：{said}"
    );
}
