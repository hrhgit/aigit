# dsh 接入 AIGit

在仓库运行 `aigit setup --host dsh`，然后运行 `aigit setup --check --host dsh`。重新打开会话，核对 `aigit agent sessions` 和 `aigit agent events`。卸载用 `aigit setup --remove --host dsh`。

安装范围是当前用户。

随包的 lib/index.js 把本进程通知交给安装时选定的程序，空闲时接收发给这个会话的话。

使用同目录的 `aigit-agent-hook dsh`。通知和能力见[宿主实测](../../../../docs/plan-agent/hosts.md)。
