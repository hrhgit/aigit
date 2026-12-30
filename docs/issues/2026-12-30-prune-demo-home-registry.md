---
status: fixed
area: aigit-disk
seen: 2026-12-30 claude-code-dev a84f3695
---

# prune_demo_host 六条测试断言家目录没被写，接入登记会写 repos.json

**现象：** aigit-disk 的 tests/prune_demo_host 六条测试失败：isolated HOME was written，多出 .local/aigit/repos.json 和 .repos.lock。

**重现：** cargo test -p aigit-disk --test all prune_demo_host

**影响：** 这组验证宿主配置随 prune 保留或删除的测试一直是红的，真出问题看不出来。

**已知原因：** 9baa76dd 起 aigit init 和 plugin add 会把仓库记进 ~/.local/aigit/repos.json，lab.rs 的 assert_home_untouched 还要求家目录完全为空。应改成只允许这两个文件。

**处理：** 测试改为列出家目录下所有文件，只放过 repos.json 和 .repos.lock，写了别的照样报。
