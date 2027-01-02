---
status: open
area: aigit-run
seen: 2027-01-02 ruihuas-MacBook-Air.local 332524f8
---

# 取消命令后偶尔还看得到后台子进程

**现象：** Mac 全仓 Go 回归中 TestACancelledCommandReapsItsGroupAndScratch 在 holds_test.go:223 失败一次，停止返回后 ProcessAlive(pid) 仍为 true。同一命令整组复跑通过。

**重现：** aigit run -- go test -count=1 -p 2 -parallel 2 ./...，同时有 Rust 跨插件测试在跑。

**影响：** 取消和进程回收的回归偶发失败。尚未核实是短暂可见还是有进程继续工作。
