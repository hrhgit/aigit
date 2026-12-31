---
status: open
area: aigit
seen: 2026-12-31 ruihuas-MacBook-Air.local d1d92b64
seen: 2026-12-31 ruihuas-MacBook-Air.local 978684e8
---

# 示例插件的冲突说明测试读取了另一个文件名

**现象：** 在 d1d92b64 的副本中，cli_plugins 的示例插件测试在 plugin_events.rs:256 读到空内容，单独复跑同样失败。

**重现：** aigit test exec --full "单独复现示例插件检查" -- cargo test -p aigit --test cli_plugins plugin_events::the_example_plugin_leaves_a_note_where_changes_collide

**影响：** cargo test 遇到这项失败后提前退出，后续包的测试需要单独运行。

**已知原因：** crates/aigit/tests/plugin_events.rs:254 读取 aigit_bin()-CONFLICT.txt，docs/plugins/examples/aigit-tell:21 写的是 AIGIT-CONFLICT.txt。当前工作目录也有这处差异。
