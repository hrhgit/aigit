---
status: fixed
area: aigit-agent
seen: 2027-01-01 claude-code-dev 3512d8cb
---

# Claude 空闲时自动压缩上下文后被标成忙，派工结果叫不醒它

**现象：** 发卡的 Claude 会话 19:06:11 正常停下。20:01:11 Claude Code 在空闲时自动压缩了上下文。20:16:05 派工卡 `1759dece` 做完，结果记进该会话的收件箱，但没有叫醒。到次日 04:07 用户来问，中间约八小时没有动静。

**重现：** 依次送 SessionStart、UserPromptSubmit、Stop，再送一次 `source` 为 `compact` 的 SessionStart，然后 `aigit agent tell --to <会话> --todo`。

**影响：** 空闲压缩以后，派工结果、落地被拒等待办都不再主动送达。话不会丢，下一轮结束时会交出。用户来问的那次发话时也没有带出来。

**已知原因：** `aigit-plus/aigit-agent/src/core/session/mod.rs` 的 `touch_hook` 收到主会话的任何 hook 都标成忙。压缩会补发一次会话开始，但不开新回合，之后没有 Stop 把它标回空闲。和[子 agent 收尾的那次](2026-12-29-claude-idle-lost-after-subagent-stop.md)是同一类。

**处理：** 压缩补发的会话开始不改空闲标记。回合中途压缩的仍是忙。
