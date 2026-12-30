---
status: open
area: aigit
seen: 2026-12-30 claude-code-dev da64f247
---

# aigit events --wait 没有新事件时也占约 0.4 个核

**现象：** 网页服务一直用 aigit events --since N --wait 30 等新事件。没有新事件时，等 8 秒用掉约 3.3–3.6 秒 CPU，0.4.1-dev.372 和 dev.426 一样。

**重现：** 在包文件很多的仓库里运行 time aigit events --since <最新序号> --wait 8 --json。2026-12-30 在 claude-code-dev（2 核）上量，仓库有 1751 个包文件。strace 跟 4 秒，statx 约 6 万次，几乎都在查 objects/pack 和 objects 下的文件。

**影响：** 开着网页服务的机器一直少掉近半个核。2 核的机器上，编译、测试和同步都跟着变慢。

**已知原因：** crates/aigit/src/wait.rs 的 events 每 100 毫秒醒一次，每次先 center.done() 再重新打开中心，连带把 Git 包列表重查一遍。只等事件时用不到 Git 对象，可以留着中心不关，或先只看事件库有没有变。包文件数量另见 2026-12-30-many-packs-slow-git-lib-reads。
