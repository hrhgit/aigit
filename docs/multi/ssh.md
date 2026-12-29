# 经 SSH 的远端

在[自建远端](server.md)开放订阅后，用 `aigit multi install origin --notify` 接入。同步程序负责建连和保活，无需修改 SSH 配置。`aigit multi status` 可查看每个来源的连接状态。

- 默认 OpenSSH 每条订阅启用 `ServerAliveInterval=15`。非零的 `aigit-multi.remoteTimeout` 同时给出握手时限。订阅可以持续运行，单条远端 Git 命令仍各自计时。
- Linux 和 macOS 上，主远端的推拉地址相同时，等待进程持有专用的 `ControlMaster` 连接，推送通过本次连接的 `ControlPath` 借用。推送超时只终止该命令的进程组。停止同步时关闭等待进程并清理控制套接字。
- Windows 自带 OpenSSH 使用普通推送。用户指定的 `GIT_SSH_COMMAND`、`core.sshCommand`、`GIT_SSH` 按 Git 的优先顺序用于订阅，推送沿用 Git 的设置。配置 `aigit-multi.waitCommand` 时由该命令负责订阅传输。
- 已订阅的来源直接发引用差异和缺少的 Git 对象。正常接收主干或草稿时无需再执行 `ls-remote` 和 `fetch`，有本机回执要发布时仍会推送。校验失败、断线或推送竞争需要重查时由 Git 向远端重新取数。

## 普通轮询、手动单轮和首次安装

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
