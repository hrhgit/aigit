---
status: fixed
area: aigit-card
seen: 2026-12-29 claude-code-dev d7436659
seen: 2026-12-29 claude-code-dev d7436659
---

# 离线机器留下旧格式任务卡快照，别的机器一直报未接收

**现象：** aigit status 和 aigit multi status 反复报“机器 762910304361ff1ffbff1b5eb1e432d4 的 card 未接收：不支持的任务卡事实格式”。警报只有机器编号，没有机器名，也没说要在那台机器上升级 aigit。

**重现：** 一台机器用任务卡格式 2 之前的版本发布现状单后离线，其余机器升级到 0734dfd1 或更新版本再同步。

**影响：** 拒收旧格式本身符合约定，但那台机器不上线，警报就一直在，本机没有能做的事，容易盖住别的警报。那台机器的任务卡在本机也看不到最新内容。

**已知原因：** 任务卡格式 2 由 0734dfd1（2026-12-29 10:48 UTC）引入，windows-wsl 最后一次发布现状单是 2026-12-28 21:32 UTC，早于这次改动。检查在 aigit-plus/aigit-card/src/facts.rs 的 parse，警报文字在 aigit-pro/aigit-multi/src/facts.rs。3e028f72（ruihuas-MacBook-Air.local）也报过同样的错，现在已不报，推测是升级后重新发布过，没有核实。

**修复：** 2026-12-31。警报写出机器名和短号；插件返回 `error: format` 时提示到那台机器上升级。那台机器超过 `aigit-multi.staleDays`（默认 30 天）没换现状单或已注销时，只在 `aigit multi status` 里列出，不进警报。拒收旧格式的行为不变。
