---
status: open
area: aigit-plugin-kit
seen: 2026-12-31 claude-code-dev 8fd9883b
---

# 常驻的多机后台读过的 Git 对象一直留在内存里

**现象：** 8fd9883b7 起，Rust 共用库 git/objects.rs 把按完整对象号读到的内容存进进程内的表，只在进程退出时清空。aigit-multi 的后台在同一个进程里循环，每次同步读一份新的 manifest.json（本仓库约 14 KB），读过的都不释放。读代码得出，还没有实测内存。

**重现：** 让 aigit-multi run 在后台连续收到多次对端更新，观察进程内存。

**影响：** 短命令不受影响。后台运行越久占用越多。

**已知原因：** 缓存按一次运行设计，没有区分短命令和常驻进程。Go 共用库 trees.go 写法相同，眼下没看到常驻的 Go 程序用它。
