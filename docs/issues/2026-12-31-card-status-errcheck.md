---
status: fixed
area: aigit-card
seen: 2026-12-31 claude-code-dev 5baf1f31
---

# 全仓 errcheck 因状态查询的预取写法报错

**现象：** go tool errcheck ./... 在 aigit-plus/aigit-card/register.go:175 和 176 报两处没处理的错误，退出码 1

**重现：** 在仓库根运行 go tool errcheck ./...

**影响：** 全仓静态检查不过，会盖住别处新出现的报错；暂时只对改动的包单独跑

**已知原因：** status 用 go registration() 预取、defer registration() 等它结束，两处都丢掉了返回值；结果另有一处正常读取，显式写成丢弃即可

**修复（2026-12-31）：** 预取和收尾两处都显式写成丢弃返回值，结果仍由后面那次读取处理。
