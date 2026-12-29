---
status: fixed
area: aigit-agent
seen: 2026-12-29 claude-code-dev f7bf2e01
---

# Claude 会话停下后又来一次 SubagentStop，就被标成忙，派工结果叫不醒它

**现象：** 发卡的 Claude 会话 18:10:39 正常停下。18:13:41 Claude Code 自动生成离开期间摘要（away_summary），同一秒 aigit 记到该会话名下有子 agent 结束。18:20:00 派工卡的结果已挂到该会话，但没有叫醒，到 18:35 用户再次发话、那一轮结束时才由 Stop hook 送出。

**重现：** 隔离仓库里装 aigit-agent，用 aigit-agent-claude hook 依次送 SessionStart、UserPromptSubmit、Stop（background_tasks 为空），再送一次带 agent_id 的 SubagentStop，然后 aigit agent tell --to 该会话 --todo。会话登记为 idle，收件套接字正常，但收不到消息，agent status 里 idle 为空。去掉 SubagentStop 就能叫醒。同目录有没有第二个会话不影响结果。

**影响：** 用户离开几分钟后，派工结果、落地被拒等待办都不再主动送达，只能等用户下次发话。话不会丢。绕过办法：回来后随便发一句，或用 aigit card show 查。

**已知原因：** aigit-plus/aigit-agent/src/core/session/mod.rs：enter_subagent 调 touch_hook，把主会话的 idle 改成 Busy；turn.rs 的 finish_helper 收尾不恢复，之后也没有主会话的 Stop，于是一直是忙。可考虑子 agent 的 hook 不改主会话的空闲标记：Claude 叫醒前本来就会核对会话登记里的 status。不核对空闲的宿主（agy）要另看。

**范围：** 出错的是各家共用的核心代码。隔离重放同一顺序，Codex 也会从闲着变成忙；agy 和 dsh 走同一段代码，未实测。实际使用中目前只在 Claude Code 上见过。

**处理：** 子 agent 的 hook 与收尾不再改动主会话空闲标记；对不核对空闲的宿主（如 agy），叫醒前检查该主会话名下无未结束子 agent
