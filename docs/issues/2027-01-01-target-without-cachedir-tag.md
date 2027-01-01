---
status: fixed
area: aigit-disk
seen: 2027-01-01 claude-code-dev 9d0b74d3
---

# 编译目录没有 CACHEDIR.TAG 就不算缓存，空间再紧也不会自动清

**现象：** claude-code-dev 上两个 target（派工目录 1 有 8.8 GB，migration-acceptance 有 3.6 GB）里没有 CACHEDIR.TAG，aigit disk du 把它们算进“其它忽略”。两处都有 target/go。原因已实测确认：先建 target/go 再跑 cargo build，就没有这个标记。

**重现：** 在没有 target 的工作目录先跑会建 target/go 的 Go 测试，再跑 cargo build，看 target/CACHEDIR.TAG 在不在，再运行 aigit disk du。

**影响：** 共 12.4 GB 不会被自动清，空间紧时也一样，du 的“可清”也不准。

**修法：** 仓库用 `.aigit/files/cache` 声明 `/target/`，`aigit-disk` 按声明认缓存，有没有标记都能清。别的仓库遇到同样情况也加这一行。
