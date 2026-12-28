---
status: open
area: aigit-message
seen: 2026-12-28 windows-wsl 0.4.0 (c612f3a0)
---

# 连续发跨机器消息很慢，一条约一分钟

**现象：** 给 Mac 上的指定会话连发 15 条、每条约 30 KB 的消息，平均一分钟左右才返回一条。

**重现：** 用 `aigit message send <机器号> --to-agent codex --to-session <会话号>` 连续发。当时后台同步的一轮要 5 到 14 秒。

**影响：** 调用的一方容易超时。超时时消息可能已经存下，直接重发会发出两份，只能自己去翻 `state.json` 核对。

**已知原因：** `send` 指定会话时，发送前后各跑一次 `aigit multi run --once`，还可能要等后台正在进行的那一轮。各段分别花了多久没有量。
