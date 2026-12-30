---
status: open
area: aigit-test
seen: 2026-12-30 ruihuas-MacBook-Air.local 47b4291355ab1da537d786c3a92dc3dfa4181aff
---

# 整份克隆实验中，副本测试读取原目录并误报通过

**现象：** Mac APFS，Cargo 1.100.1。副本的文档已写入 PROBE_2D5992B4，副本里 aigit-disk --version 也打印这个标记，环境变量清单和版本一致性两项测试仍各报 1 passed。在本目录编出测试做对照，两个错误都能被检出。

**重现：** 在独立源码目录分别跑 cargo test -p aigit-plugin-kit --lib env_cleanup_lists_match_documented_single_source 和 cargo test -p aigit-disk --test all plugin_version_text_and_json_match_spec。保留原目录，用 clonefile 连同 target 和修改时间整份克隆。在副本 docs/plugins/environment.md 的指路变量清单里把 GIT_PREFIX 改成标记，再让 aigit-disk 的 main 只遇到 --version 就打印标记后返回，保留 -V 的行为。在副本重复相同两条命令。详见 [实测](../plan-native/task-clones.md)。

**影响：** 复用测试程序时可能漏掉任务中的错误。实验停在第一步，日常测试继续用各目录自己的 target。

**已知原因：** Cargo 复用了测试程序。两个程序分别保留了原目录的 CARGO_MANIFEST_DIR 和 CARGO_BIN_EXE_aigit-disk，后者会去启动原目录的程序。Cargo 运行测试时也用同名环境变量给出这两个路径，把 `env!` 换成运行时读取就会跟着副本走，已在 Linux 小项目上验证，本仓库还没改，见[复制现成目录](../plan-native/warm-copy.md)。
