---
status: open
area: aigit-test-kit
seen: 2026-12-31 claude-code-dev 6dff23f8
---

# 测试跑完偶尔在 /tmp 留下只有用时历史的小目录

**现象：** aigit-test 和 aigit-park 的集成测试通过后，/tmp/aigit-*-it-* 里剩下 state/aigit/run/history.jsonl 和 history.lock，一整份测试约留十个

**重现：** 跑 cargo test -p aigit-test --test all，看 /tmp 里的 aigit-test-it-*

**影响：** 不影响测试结果，只是越积越多，每个几 KB

**已知原因：** aigit-run 先让出位置再写用时历史。测试夹具等到各把锁都放开就删目录，外层的 aigit-run 随后写历史，把目录又建了出来
