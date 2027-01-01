---
status: open
area: aigit-go-kit
seen: 2027-01-01 claude-code-dev a43f7994
---

# 测试在带 GIT_DIR 的环境里运行会把空提交写进真仓库

**现象：** 主干上的 831282bc0 与 discover_test.go 建的空提交一致：标题 initial，作者 test <test@example.invalid>，没有改动文件。它在 2c4f94c92 之后进了主干并同步到各机。

**重现：** 先建一座一次性仓库，再运行 GIT_DIR=<一次性仓库>/.git go test ./aigit-plus/aigit-go-kit -run TestDiscoverLocalMatchesGit。测试失败，一次性仓库里多出 initial 提交。不要拿真仓库试。

**影响：** 主干混进无意义的提交。同一测试还会运行 worktree add 和 init --bare，可能在真仓库留下多余的工作树登记或改到 core.bare，出事的那台机器还没核对。

**已知原因：** 测试直接用 exec.Command 调 git，没有清掉继承来的 GIT_DIR 等变量，它们优先于 -C。当时是谁带着这个变量运行的，还没查到。可以改用会隔离环境的 IsolateEnv。
