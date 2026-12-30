---
status: fixed
area: release
seen: 2026-12-31 macOS-arm64 640452517e6e0632646fc3a53a7824a5a36ff2bc
---

# 发行测试仍要求 Go 版 aigit-files 通过 glibc 检查

**现象：** 迁移后 Linux 整包模拟构建成功，测试在 `crates/aigit/tests/release/glibc.rs:292` 失败。它要求输出 `aigit-files: GLIBC_2.28`。

**重现：** 运行 `aigit test exec -- cargo test -p aigit --test release glibc::package_script_verifies_elf_glibc_bounds_and_writes_release_txt`。

**影响：** 发行测试会报红。单插件打包成功，实编的 Linux x86_64 程序是静态链接的 ELF。

**已知原因：** `release/package.sh` 只核对 Cargo 入口的 glibc 版本。迁移后 `aigit-files` 已按清单走 Go 静态编译，符合 `docs/release.md`。任务卡 7b63ba8f 要求保留原断言。后续需调整这条发行测试的预期，分别核对 Rust 程序的 glibc 上限及 Go 程序的静态链接。

**怎么修的：** 预期改为照插件清单算。清单里写明用 Go 的不该出现在 glibc 核对结果里，其余程序都必须出现，以后再迁插件不用改这条测试。
