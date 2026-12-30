---
status: open
area: aigit-test
seen: 2026-12-30 claude-code-dev d1d92b64
---

# 只改 Go 插件的源码，点名跑它的黑盒测试也被判成没关系，什么都不跑

**现象：** aigit-files 迁到 Go 后不再是 Cargo 包，黑盒测试挂在 aigit-test-kit 下。只改它的 .go 文件，运行 aigit test exec -- cargo test -p aigit-test-kit --test files，得到“没有跑测试。这个目录没有改到任何包”，退出码 0。cargo test --workspace 也一样。

**重现：** 在主干 d1d92b64 的副本里 aigit init，给 aigit-plus/aigit-files/rules.go 末尾加一行注释，再跑上面的命令。aigit test local --plan 给出 reason only_affected，changed 是空的。

**影响：** 改 Go 插件的人会以为测过了。每迁一个插件就多一个这样的缺口。主干测试照跑全部，坏了能发现，只是晚。绕过：exec 加 --full 写明理由。

**已知原因：** 自动缩小范围只认 Cargo 的包和依赖。插件清单的 go、ts 字段已经写明程序和源码目录，可以据此把这些目录算成改到的程序，再按 starts 规则找出启动它的测试。黑盒测试文件由 aigit-test-kit 的 Cargo.toml 指向，也要认出来。
