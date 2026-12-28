---
status: open
area: aigit-test
seen: 2026-12-28 windows-wsl c082947e
---

# 整仓测试时好时坏，查不到是哪个用例失败

**现象：** 2026-12-28 主干上两次同一个提交先失败、再测通过：773446294（09:47 失败，跑了 184 秒）和 9ea21cc04（10:17 失败，跑了 97 秒）。同一候选里 10:15 的那次是另一件事，见 2026-12-28-compile-error-called-flaky。

**重现：** 没有固定步骤。aigit-test 状态库的 run_history 里能看到这两次，状态库的结果缓存里没找到对应的失败输出。

**影响：** 主干偶尔变红，又不知道该修哪个测试。

**已知原因：** 哪个用例失败没查出来。可能是已记下的几个偶发失败之一（2026-12-28 的 agy-wake-port-reuse、bigfile-remind-flake、follow-command-flake、disk-handoff-flake），没有证据。主干上的新版会保存每次测试的日志，装上后再出现时用 aigit test history 查用例名。
