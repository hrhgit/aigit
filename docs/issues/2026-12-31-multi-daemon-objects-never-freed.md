---
status: fixed
area: aigit-plugin-kit
seen: 2026-12-31 claude-code-dev 8fd9883b
---

# 常驻的多机后台读过的 Git 对象一直留在内存里

**现象：** 8fd9883b7 起，Rust 共用库 git/objects.rs 把按完整对象号读到的内容存进进程内的表，只在进程退出时清空。aigit-multi 的后台在同一个进程里循环，每次同步读一份新的 manifest.json（本仓库约 14 KB），读过的都不释放。读代码得出，还没有实测内存。

**重现：** 让 aigit-multi run 在后台连续收到多次对端更新，观察进程内存。

**影响：** 短命令不受影响。后台运行越久占用越多。

**已知原因：** 缓存按一次运行设计，没有区分短命令和常驻进程。Go 共用库 trees.go 写法相同。

**调用方核对**　Rust 的 aigit-multi 同步循环和接收通知的线程都会批读现状单，订阅服务也会核对提交是否存在。aigit-test 的工作进程和 aigit-park 的处理循环还会反复查树或提交。Go 的 aigit-site 每次刷新时经 aigit-multi-kit 读取变动的现状单及其分块。站点另外保存的解析结果见[另一条记录](2026-12-31-site-keeps-old-sheets.md)。

**处理：** Rust 和 Go 共用库按 Git 公共目录合计对象名、正文和树号等数据，每批读完后最多保留 8 MiB。超过时只留下刚查的这批，单批也超限则完整返回后清空。换表时继续复用同一个 git cat-file。

**验证**　Rust 的 repeated_object_reads_have_bounded_storage 和 Go 的 TestRepeatedObjectReadsHaveBoundedStorage 各连续读 40 轮，每轮写入一个新的 512 KiB 对象并重复查询。两边逐轮统计表内正文，峰值都从 20 MiB 降到 7.5 MiB。再一次读齐这 40 个对象，逐项核对内容和顺序。8 MiB 只约束批次结束后缓存的数据，调用方持有的结果和内存分配开销另计。
