---
status: fixed
area: aigit-multi
seen: 2026-12-30 claude-code-dev eba9c491
---

# notify_link.rs 没登记，里面的测试没在跑

**现象：** cargo test -p aigit --test no_prose_match 失败，报 aigit-pro/aigit-multi/tests/notify_link.rs is not registered。

**重现：** 在 eba9c491 上运行 cargo test -p aigit --test no_prose_match。

**影响：** 全仓检查一直是红的；长连接订阅的这组测试没有执行，坏了看不出来。

**已知原因：** 5b861f14 和 88c56dab 改过这个文件，tests/all.rs 里只有 mod notify，没有 mod notify_link。

**怎么修的：** 文件挪到 `aigit-pro/aigit-multi/tests/notify/link.rs`，由 `notify.rs` 按默认位置引入。这组测试原先经 `#[path]` 引入，一直在跑，只是检查认不出这种写法，还挡住了后面的提示文字检查。
