---
status: open
area: aigit
seen: 2026-12-31 claude-code-dev 5efc7137
---

# 登记表里有一个旧格式的仓库，整次升级的核对就停下

**现象：** plugins apply 会先查登记表里每个仓库的常驻插件。有一个仓库是旧存储格式，就报“无法核对 multi”并以 1 退出，其余仓库都不对齐。2026-12-31 本机被 /tmp 下一个没清理的测试仓库挡住。

**重现：** 登记两个仓库，其中一个留旧格式（AIGITDB1），再用新版运行 aigit plugins apply。

**影响：** 程序仍可用 --no-repos 换上，但其他仓库要各自运行 aigit setup 核对。常驻的网页服务不会自己换版，要手动 stop 再 start。
