---
status: open
area: aigit-plugin-kit
seen: 2026-12-31 claude-code-dev 5baf1f31
seen: 2027-01-01 ruihuas-MacBook-Air.local eb446184
---

# clippy 带 `-D warnings` 时在 aigit-plugin-kit 报两处错

**现象：** 检查依赖它的包时停在 `aigit-plugin-kit`，报 `byte_char_slices`（`src/git/objects.rs:107`）和 `unnecessary_sort_by`（`src/log.rs:421`）。

**重现：** clippy 0.1.101 上运行 `cargo clippy -p aigit-host-agy --all-targets -- -D warnings`。

**影响：** 依赖它的包要加 `--no-deps` 才查得到自己的问题。
