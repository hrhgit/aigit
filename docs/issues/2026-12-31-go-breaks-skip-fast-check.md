---
status: open
area: aigit-test
seen: 2026-12-31 claude-code-dev 0bdbec96
---

# Go 插件编译不过时，落地后的快速检查查不出，停放也不会启动

**现象：** 仓库配置里全仓 fastCmd 只有 cargo check。block.go 没有自己的 fastCmd，它的 go vet 和 go test 要等整套测试，而整套测试跑完一轮至少歇 6 小时。从配置读出，还没有用真实的 Go 错误试过。

**重现：** 在副本仓库落地一处 Go 编译错误，看落地后的快速检查结果和 aigit park status。

**影响：** card、web、files 等插件都已迁到 Go。它们把主干弄坏时，可能几个小时才发现，期间别的目录会跟着并入坏代码。

**已知原因：** 加 Go 测试块时没有配对应的快速命令。快速检查能否按 Go 的报错找到来源，还没有查。
