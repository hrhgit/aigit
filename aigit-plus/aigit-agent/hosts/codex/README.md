# codex 接入 AIGit

在仓库运行 `aigit setup --host codex`，然后运行 `aigit setup --check --host codex`。重新打开会话，核对 `aigit agent sessions` 和 `aigit agent events`。卸载用 `aigit setup --remove --host codex`。

安装范围是当前用户。

## 审阅和检查

在 /hooks 或 Settings → Hooks 重新审阅并信任 aigit-agent@aigit 的十一条命令。重开会话后再检查。

使用同目录的 `aigit-agent-hook codex`。通知和能力见[宿主实测](../../../../docs/plan-agent/hosts.md)。
