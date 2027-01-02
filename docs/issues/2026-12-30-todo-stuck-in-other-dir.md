---
status: fixed
area: aigit-agent
seen: 2026-12-30 claude-code-dev cd46dcf8
---

# 派工结果记在一个目录名下，收件会话在别的目录，一直送不到

**现象：** `/home/herh/aigit-disk-tight` 有 3 条派工结果（c2a559c3、449a74de、9eb73ea4），收件会话都是 cdf88254。这个会话还活着，但登记在 `/home/herh/aigit` 名下，aigit-disk-tight 的会话列表是空的，`agent` 也是空。三条的 `reason` 一直是 `waiting`，等了约 3 小时，只在状态里报“有要它办的事等了 N 分钟还没能交给 agent”。

主检出另有 10 条派工结果，收件会话 338f70e5 和 c6302910 都已结束，等了 15 小时以上，这边连警报都没有。

**影响：** 派工做完或做不下去，派出去的会话不知道。绕过办法是自己运行 `aigit card ls` 看结果。

**已知原因：** 从 `aigit agent status --json` 看，待办按目录存放，送话也按目录找会话，收件会话不在这个目录就没人取。没有读代码核实，也没核实会话是中途换了目录还是一开始就在主检出。收件会话已结束时该转给谁，还没定。

**新底座：** `aigit-agent-next` 把话记在会话名下，换目录和换仓库都收得到，用例是 `TestFollowsTheSessionAcrossDirectories`。会话结束时没送的会丢弃并告诉发送者。旧底座没有改，换过去以后再把这一条改成已修好。

**处理：** 按完整会话地址投递，TestFollowsTheSessionAcrossDirectories 覆盖跨目录接收。
