---
status: fixed
area: aigit-go-kit
seen: 2027-01-01 claude-code-dev a43f7994
seen: 2027-01-02 ruihuas-MacBook-Air.local 831282bc0
---

# 测试在带 GIT_DIR 的环境里运行会把空提交写进真仓库

**现象：** 主干上的 831282bc0 与 discover_test.go 建的空提交一致：标题 initial，作者 test <test@example.invalid>，没有改动文件。它在 2c4f94c92 之后进了主干并同步到各机。

**重现：** 先建一座一次性仓库，再运行 GIT_DIR=<一次性仓库>/.git go test ./aigit-plus/aigit-go-kit -run TestDiscoverLocalMatchesGit。测试失败，一次性仓库里多出 initial 提交。不要拿真仓库试。

**影响：** 主干混进无意义的提交。同一测试还会运行 worktree add 和 init --bare，可能在真仓库留下多余的工作树登记或改到 core.bare。

**已知原因：** 测试直接用 exec.Command 调 git，没有清掉继承来的 GIT_DIR 等变量，它们优先于 -C。

**2027-01-02 核对：** Mac 的 HEAD 记录显示 2027-01-01 19:18:10 UTC 写入 831282bc0。Codex 会话 01a2d24b-7d7d-72d3-8e25-6b57ad1a548c 在 19:17:53 至 19:18:11 运行 route_warm_go.py，脚本把共享 Git 目录作为 GIT_DIR 传给 Go 测试。19:18:27 的修改移除了这项设置。

Mac 真仓库当时还登记着 TestDiscoverLocalMatchesGit574735700/001/linked，指向 831282bc0，目录已消失。核对该登记的索引、HEAD 和日志后，用 git worktree remove 只移除了这条登记。随后 git worktree prune -n -v --expire now 没有列出残留。仓库配置 core.bare 为 false，core.worktree、user.name、user.email 未设置。831282bc0 与父提交的树相同，保留在历史中。正式回放使用独立临时仓库，测试进程清除继承的 Git 定位变量。

**修复：** 共用库五处测试调用统一经 IsolateEnv 清理环境。被测代码的 gitCommand 已通过 cleanEnv 清理仓库定位变量。agent-next 和 multi-kit 的测试已有独立环境。Mac 上用一次性仓库复现了误写和多余登记。修复后同一测试通过，外部仓库的提交、引用、工作树登记、配置和对象数量一致。
