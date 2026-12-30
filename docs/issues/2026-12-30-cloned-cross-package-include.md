---
status: open
area: aigit-test
seen: 2026-12-30 ruihuas-MacBook-Air.local 8a1985d4f0df3813869297c2ab90c358bca72d1a
---

# 整份克隆后 Cargo 仍按原目录判断包外嵌入文件是否变化

**现象：** Mac APFS，Cargo 1.100.1，已改用运行时路径。只改坏副本的 formal/store-golden.json，Cargo 标记 store_golden 为 fresh，副本里的 journal_traces_match_lean 仍通过。只更新副本 tests/store_golden.rs 的修改时间使它重编，就因 JSON 第 1 行第 1 列无效而失败。恢复 JSON 后通过。

**重现：** 在单独目录运行 cargo test --locked --offline --message-format=json --workspace --no-run，保留原目录，clonefile 连 target 一起复制并恢复源码目录修改时间。在副本把 formal/store-golden.json 改成 PROBE_8C84D41B，再跑同一条命令，按输出路径执行 store_golden 的 journal_traces_match_lean --exact。touch crates/aigit-store/tests/store_golden.rs 后重复。

**影响：** 副本中的包外输入变动会被漏检。移走原目录时，同一批未改源码的副本有 12 个自家包重编。见[实测](../plan-native/warm-copy.md)。

**已知原因：** include_str! 把包外文件内容编入程序，Cargo 的依赖记录仍指向原目录。移走原目录后 -vv 明确报告原目录中的 formal/store-golden.json 缺失。include_bytes! 引入的宿主文件也出现了同类缺失记录。

**2026-12-31 复验。** [独立编译实验](../plan-native/warm-copy.md#12-月-31-日按证明条件实现和复测)把源码和编译目录都还原到固定位置，按内容同步并核对每个受影响的目标。保留输入的修改时间，改坏同一份 JSON 时只重编 store_golden，定向测试失败，恢复后通过。等长修改 agy 的 plugin.json 也在复制出的程序中读到了新字节。普通异址复制仍可按上文复现，保留此问题。
