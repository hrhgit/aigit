---
status: open
area: aigit-test
seen: 2027-01-01 ruihuas-MacBook-Air.local 56024e8d
---

# Go 测试块的依赖图引用了声明范围外的 84 个文件

**现象：** aigit test 的警报：块 go 读了或依赖图上引用到 84 个不在 aigit-test.block.go.paths 里的文件：aigit-integrations/aigit-github/tests/cli.rs（图上引用到）、aigit-plus/aigit-card/tests/cards.rs（图上引用到）、aigit-plus/aigit-card/tests/cards/on_write.rs（图上引用到）、aigit-plus/aigit-card/tests/change.rs（图上引用到）、aigit-plus/aigit-card/tests/common/mod.rs（图上引用到） 等 84 个。是这块依赖的就补进配置
