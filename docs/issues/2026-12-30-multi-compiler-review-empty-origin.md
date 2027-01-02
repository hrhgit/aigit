---
status: fixed
area: aigit-multi
seen: 2026-12-30 ruihuas-MacBook-Air.local 69ee246c
seen: 2026-12-31 ruihuas-MacBook-Air.local f6ed8310c
seen: 2027-01-02 ruihuas-MacBook-Air.local 5dc71c1c3
---

# 多机编译回顾拿不到第一次本地诊断的来源

**现象：** compiler_review_prefers_verified_remote_evidence_before_and_after_local_fallback 在 macOS arm64 复现。compiler_review.rs 第 83 行期待 origin.source 为 local，实际收到 {"origin":null,"retry":null}。两批拆分前的 `8054ef411`、拆诊断前的 `635157b5` 和拆分后的 `69ee246c` 在同一台 Mac 单跑时均在这一行失败。

**重现：** aigit test exec -- cargo test --locked -p aigit-multi --test all shared_tests::compiler_review::compiler_review_prefers_verified_remote_evidence_before_and_after_local_fallback -- --exact

**影响：** 现有回归在核对本地结果时中止，未走到后面的远端证据复用断言。

**处理：** 同一台机器上的普通编译继承 RUST_LOG，快速检查剔除该值，导致环境摘要不同。测试明确配置三台机器的 RUST_LOG=off，另一次变更编译参数也用相同设置。两个原场景都通过，保留不同参数不能重用结果的断言。
