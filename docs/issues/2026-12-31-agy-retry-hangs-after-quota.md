---
status: fixed
area: aigit-dispatch
seen: 2026-12-31 claude-code-dev 6dd8e9ad
---

# agy 额度用完后没有进入等额度，重试的那次几个小时没有动静，卡一直显示在跑

**现象：** 2026-12-30 卡 32d5a42a（agy，gemini-4-neon-xhigh，在 Mac 上）21:28 UTC 退出，报 RESOURCE_EXHAUSTED 429、Resets in 1h34m5s。派工没有转成等额度，21:30 用普通重试在原会话发了续做的话，之后到 02:49 请求记录里再没有新内容，卡仍是 active、running 为真、wait 为空，也没有警报。

**重现：** 没有另外重现。看 aigit card show 32d5a42a --recent 里 21:30 那条请求和它之后的空档。

**影响：** 额度约 23:04 就恢复了，这张卡多停了近四个小时，后面等它的卡也跟着等，要人问起才发现。绕过：card stop 再 card continue。

**已知原因：** 没查代码。退出信息里已有 429 和重置时间，要核对 agent stop-reason 对 agy 是否答得出 quota，以及 agy 续做时额度没恢复会不会一直挂着不退出。

**处理：** `agy` 适配器原来没有实现停止原因查询，派工拿到 `unknown` 后又查不到 agy 的额度，只能走普通重试。现在适配器从 agy CLI 日志读结束本轮的报错，有 `RESOURCE_EXHAUSTED (code 429)` 和 `Resets in <时长>` 就答 `quota` 和重置时间，派工等到重置点，不再提前续做。

本机没装 `agy`，只用样例验证过，行格式取自 [Magpie 记下的 agy 1.5.21 日志](https://github.com/yetone/magpie/blob/v0.1.7986/internal/provider/agy_acp_quota_test.go)。下面几项要在真实 `agy` 上核对：

- 打印模式的报错是否写进 `antigravity-cli/log/cli-*.log`，同一份日志里是否出现会话号。
- 额度报错时 `Stop` hook 是否触发。不触发的话请求记录缺结束行，下一轮的 `PreInvocation` 不会记新的开始，派工认不出新一轮，也就问不到停止原因。
- 重置点后实试时额度仍没恢复，`agy` 会退出还是一直挂着。原现象里挂了几个小时的原因没有查。
