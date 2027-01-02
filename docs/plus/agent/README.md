# 会话、送话和接入

`aigit setup` 一起登记 `agent`、`autoland`、`notice`、`delivery`、`who` 和 `run`。底座把宿主通知翻成事件，自动落地插件负责记版本、占目录和请求落地，来源说明由 notice 生成。检查失败由 fix 找人修。run 处理命令排队，who 按文件查作者。

```sh
aigit agent hosts --json
aigit agent sessions --json
aigit agent files --wrote --json
aigit agent say codex/会话号 '请核对这个改动' --when turn.end
aigit agent messages --json
aigit who src/lib.rs --json
```

[宿主能力](../../plan-agent/hosts.md) · [命令和事件](../../plan-agent/interface.md) · [送话、核实和撤回](../../plan-agent/messages.md) · [送话采样](../delivery.md) · [写入记录](who.md) · [接入其他宿主](../setup-extra-hosts.md)

## 真实机器切换

由主持方按机器安排，同机多个仓库共用全局宿主包，安排在同一批次。

1. 暂停派工，让各会话做完手里的一轮。每个仓库用旧程序执行 `aigit agent status --summary --json`，把每个 `dirs[].held[]` 的目录、收件人、键、原因和正文交给人核对。仍需办理的列入清单，由人重新发出。
2. 备份各仓库的 Git 配置、旧 `.git/aigit/agent/` 和宿主设置，记录原安装范围。用旧程序对原来的范围先做 `aigit setup --remove --host <家> --dry-run`，再去掉 `--dry-run` 卸下相应宿主。用旧 `aigit agent uninstall` 撤登记。保留原始记录和用户文件。
3. 主持方统一换同一构建的程序和四家包，核对 `aigit-agent`、`aigit-agent-hook` 和 `aigit-agent-scripts` 版本。各仓库按原范围运行 `aigit setup --dry-run`、`aigit setup`、`aigit setup --check --json`。检查统一设置和原有筛选项是否启用了新增插件。Codex 在 `/hooks` 重新信任十一项。桌面版要[完全退出并重新启动应用](../../plan-agent/hosts.md#怎么保证不坏)，再重开各宿主会话。
4. 核对 `aigit agent status --json` 的登记、`git config --get-all aigit.agent.events` 的 landed、noop、rejected、canceled、reverted，以及 `git config --get-all aigit-run.before.autoland` 只有一条 v1。用测试文件核对 who 的前后对象、主干实际内容、轮末送话和 messages 回执后恢复派工。

新服务把会话放在用户状态目录，仓库事件放在 `.git/aigit/agent-service/`。原有分组写入记录仍可用。跨机模型清单由 `aigit dispatch models --publish` 发布，用 `aigit dispatch models --all-machines` 查看。

换装核对完成后，把有用的旧记录迁到本机私有目录，核对条数和内容。按任务卡和回执清理已办完的旧通知、重复记录和可重建缓存。保留仍在用的 `.git/aigit/agent/who/`、无法识别的格式原件和用户文件。旧消息不批量导入新队列。
