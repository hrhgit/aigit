---
status: fixed
area: aigit-agent-next
seen: 2027-01-01 192.168.0.14 fdaf4ac763ca0442e5803a61bba899e072e65406
seen: 2027-01-02 ruihuas-MacBook-Air.local 17c6c032
---

# Mac 上临时目录过长时 Codex 中断测试无法监听本地套接字

**现象：** 共享版 fdaf4ac76 和历史合并候选均在 appserver_test.go 第 27 行报 bind: invalid argument，两个用到 Codex 模拟服务的测试失败。

**重现：** Mac 上将 TMPDIR 设为长度超过 70 字节的现有临时目录，再运行 go test -count=1 -run TestCodexInterruptStopsItsCommands ./aigit-plus/aigit-agent-next。

**影响：** 历史对照误报，给测试子进程单独设置 /tmp 下的短临时目录后，候选的七个 Go 包通过。

**已知原因：** newScene 在 TMPDIR 下建目录，解析真实路径后再拼接 codex/app-server-control/app-server-control.sock，超过本地套接字路径上限。

**处理：** macOS 用短路径创建服务测试目录，TestCodexInterruptStopsItsCommands 与整包测试通过。
