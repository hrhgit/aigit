---
status: fixed
area: aigit-test
seen: 2026-12-30 claude-code-dev 86040ecd
---

# 占位续期失败一次，正在跑的测试就被结束

**现象：** aigit test exec 运行中每 5 秒续一次目录占位。续期命令只要失败一次，exec 就返回错误并结束测试进程组，测试本身没有出错。安装新版、机器很忙或中心暂时被占时都可能碰到，还没在真实使用中见过。

**重现：** 用 AIGIT_EXE 指向一个包装脚本，第一次 hold --for 15 照常转给真的 aigit，以后每次都回 busy 并退出 1。运行 aigit-test exec -- sh -c 'sleep 12; echo TEST-FINISHED'。约 5 秒时报错退出 2，不会打印 TEST-FINISHED。

**影响：** 长测试可能白跑，还会被当成测试失败。遇到时重跑即可。

**已知原因：** aigit-plus/aigit-test/src/owned.rs 的 wait 用 renew_if_due()? 把续期错误当成命令错误往外传。

**处理：** 续期失败只提醒一次，每秒重试，命令照常跑。占位因此断过，结束时说明目录可能变过，退出码不受影响。
