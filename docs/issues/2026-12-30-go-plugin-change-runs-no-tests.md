---
status: fixed
area: aigit-test
seen: 2026-12-30 claude-code-dev d1d92b64
---

# 只改 Go 插件的源码，点名跑它的黑盒测试也被判成没关系，什么都不跑

**现象：** aigit-files 迁到 Go 后不再是 Cargo 包，黑盒测试挂在 aigit-test-kit 下。只改它的 .go 文件，运行 aigit test exec -- cargo test -p aigit-test-kit --test files，得到“没有跑测试。这个目录没有改到任何包”，退出码 0。cargo test --workspace 也一样。

**重现：** 在主干 d1d92b64 的副本里 aigit init，给 aigit-plus/aigit-files/rules.go 末尾加一行注释，再跑上面的命令。aigit test local --plan 给出 reason only_affected，changed 是空的。

**影响：** 改 Go 插件的人会以为测过了。每迁一个插件就多一个这样的缺口。主干测试照跑全部，坏了能发现，只是晚。绕过：exec 加 --full 写明理由。

**已知原因：** 自动缩小范围只认 Cargo 的包和依赖，也漏了 Cargo 清单指向包外的黑盒测试文件。

**2026-12-31 修复：** 任务卡 c0a1bfad。Cargo 和 Go 共用改动归属、依赖传递和程序启动判断。Go 通过 `go list` 取包和导入关系，按 `main` 包目录名找启动它的 Rust 测试。Cargo 按 `cargo metadata` 的测试入口路径认领包外文件。Go 查询失败时记录 `go_list` 并原样执行请求。

**副本复测：** 在 `d1d92b64` 只给 `aigit-plus/aigit-files/rules.go` 加一行注释。修复前点名 `files` 返回 0，实际跑了 0 项，`local --plan` 为 `only_affected`，`changed` 为空。修复后 `changed` 为 `github.com/hrhgit/aigit/aigit-plus/aigit-files`，点名 `files` 和 `cargo test --workspace --test files` 各跑了 12 项，全部通过。单独的 `cargo test --workspace` 缩到 `aigit`、`aigit-setup`、`aigit-test-kit`，因[示例插件测试读错文件](2026-12-31-example-conflict-note-filename.md)提前退出。

在 `f64d6c995` 的副本只改 `aigit-go-kit/log.go`，列出的 Go 使用方为 files、issue、line、logs、platform，与 `go list` 核对一致。

**耗时：** 在后一份副本中用替身接收最终测试命令，保留真实的包查询。连续 11 次 `exec` 每次调用一次 `go list`，去掉第一次后查询耗时中位数 176 毫秒，范围 106 至 666 毫秒。另在没有 `go.mod` 的两包 Rust 仓库交替运行已安装版和本次调试版，去掉各自第一次后整次 `exec` 中位数分别为 832 和 852 毫秒，波动大于差值。两版均未启动 Go。

**后续：** TypeScript 迁移由卡 32d5a42a 负责。还需确认如何从项目配置取得包、依赖、程序名和测试入口，以及如何改写测试命令，再接到同一套选包规则。
