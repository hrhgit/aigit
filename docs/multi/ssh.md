# 经 SSH 的远端

先按 [上手](usage.md) 选好远端，通知和登录身份见 [自建远端](server.md)。

经 SSH 连远端时，未开复用前每条远端 git 命令都要单独握手（实测可达 4–5 秒）；另外 `ServerAliveInterval` 只在登录完成后生效，握手中途被网络丢掉的连接它管不到，需同时配 `ConnectTimeout`（以及 `aigit-multi.remoteTimeout` 兜底）。

建议在 `~/.ssh/config` 给远端主机加上：

```sshconfig
Host your-git-host
    ConnectTimeout 15
    ServerAliveInterval 15
    ServerAliveCountMax 3
    # 以下三行仅 Linux / macOS：复用连接，一轮只握手一次
    ControlMaster auto
    ControlPath ~/.ssh/cm-%C
    ControlPersist 10m
```

**Windows 注意**：Windows 自带的 OpenSSH 不支持 `ControlMaster` 复用连接，不要写上述三行 `Control*` 配置（仍建议保留 `ConnectTimeout` 与 `ServerAliveInterval`）。

只使用主远端、打开草稿、未启用候选检查时，各场景执行的远端 git 命令次数（未开连接复用时即 SSH 连接数）：

| 场景 | 远端命令次数与序列 |
|---|---|
| 空转一轮 | 1：`ls-remote` |
| 拿到一次落地的一轮 | 3：`ls-remote`、`fetch`、`push` |
| 推一次版本的一轮（新变动 v1 / 更新 v1→v2） | 3：`ls-remote`、`push`、`push` / 4：`ls-remote`、`push`、`push`、`push` |
| 推一次落地的一轮 | 3：`ls-remote`、`push`、`push` |
| 收 1 台或 2 台对端新版（无主干变化） | 3：`ls-remote`、`fetch`、`fetch` |
| 收 2 台对端新版 + 1 次落地 | 4：`ls-remote`、`fetch`、`push`、`fetch` |
| 首次 `install`（第 1 台 / 第 2 台，已有克隆） | 3：`ls-remote`、`push`、`ls-remote` / 4：`ls-remote`、`fetch`、`push`、`ls-remote` |
