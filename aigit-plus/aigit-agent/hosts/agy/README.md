# agy 接入 AIGit

在仓库运行 `aigit setup --host agy`，然后运行 `aigit setup --check --host agy`。重新打开会话，核对 `aigit agent sessions` 和 `aigit agent events`。卸载用 `aigit setup --remove --host agy`。

Claude 和 agy 也支持 `--project`。

使用同目录的 `aigit-agent-hook agy`。通知和能力见[宿主实测](../../../../docs/plan-agent/hosts.md)。
