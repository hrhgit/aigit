---
status: open
area: aigit-run
seen: 2026-12-31 claude-code-dev d05be993
---

# Windows 上一轮测试结束时，它启动的后台进程会跟着被收掉

**现象：** aigit test run、快检、补查和后台测试现在整轮由 aigit-run 启动。Windows 上 aigit-run 把命令放进作业，结束时关掉作业，作业里的后代全部终止。这一轮叫醒的后台测试、补查和派出去修主干的会话也在里面。读代码得出，没有 Windows 机器实跑

**重现：** Windows 上配好会失败的 aigit-test.cmd 和 aigit-test.fixer，运行 aigit test run，看派出去的会话在命令返回后是否还在

**影响：** Windows 上主干坏了以后自动派人修可能中途断掉，后台测试要等下一次事件或常驻程序再叫。macOS 和 Linux 上后台进程自成一组，不受影响

**已知原因：** aigit-go-kit/process_windows.go 的 groupFor 只设了 KILL_ON_JOB_CLOSE。可以再设 BREAKAWAY_OK，让两边共用库的 detach 用 CREATE_BREAKAWAY_FROM_JOB 启动。外层作业不许脱离时这样启动会失败，要退回原来的启动方式
