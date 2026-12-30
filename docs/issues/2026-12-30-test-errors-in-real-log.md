---
status: fixed
area: aigit-plugin-kit
seen: 2026-12-30 claude-code-dev ea423241
---

# 测试故意触发的报错写进了真仓库的插件日志

**现象：** 没指定目录的日志按程序的当前目录找仓库。aigit-readfs 的测试在仓库目录里启动程序，故意触发的错就记进了 .git/aigit/logs，aigit logs 里和真错混在一起。

**重现：** 在仓库里跑 cargo test -p aigit-readfs，再看 aigit logs readfs。

**影响：** 真错被淹没，看日志的人会误判。

**已知原因：** 测试启动程序时没有另设当前目录。可以让这些测试在临时目录里启动，或由测试环境统一指定日志目录。

**修复：** 给测试启动的程序指定临时目录，保留用例明确指定的仓库。readfs 用同一条出错命令核对两种启动位置，agent 的宿主测试核对默认目录。
