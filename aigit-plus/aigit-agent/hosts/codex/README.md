# codex 接入 AIGit

在仓库运行 `aigit setup --host codex`，然后运行 `aigit setup --check --host codex`。重新打开会话，核对 `aigit agent sessions` 和 `aigit agent events`。卸载用 `aigit setup --remove --host codex`。

安装范围是当前用户。

## 审阅和检查

在 /hooks 或 Settings → Hooks 重新审阅并信任 aigit-agent@aigit 的十一条命令。桌面版升级后，等当前工作结束，完全退出并重新启动桌面应用。只开新会话可能继续用旧命令。

用 `aigit setup --check --host codex` 检查配置和信任。再在桌面版新会话里完成一轮，用 `aigit agent events --last 20 --json` 查该会话的 `session.start`、`turn.start` 和 `turn.end`。

使用同目录的 `aigit-agent-hook codex`。通知和能力见[宿主实测](../../../../docs/plan-agent/hosts.md)。
