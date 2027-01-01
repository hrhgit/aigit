---
status: open
area: aigit-test-kit
seen: 2027-01-02 ruihuas-MacBook-Air.local 17c6c032
---

# 同一构建目录并行跑 Rust 和 Go 时一度找不到测试用的 aigit

**现象：** Mac 上两套检查重叠。Go 的 TestThePrimaryCheckoutIsProtectedImmediatelyAfterInit 在 holds_test.go:112 打开 target/debug/aigit 时文件不存在。同轮两个 workdir_describe 用例启动命令时报 NotFound。

**重现：** 同一工作目录在编译和运行 cargo test --locked -p aigit --test workdirs 期间运行 TMPDIR=/tmp go test -count=1 ./...，两条都用 aigit run 排队。暂未确认每次都能重现。

**影响：** 两套测试都可能误报失败。本轮错开构建后两套完整复跑均通过。

**已知原因：** 两边都使用 target/debug 下的可执行文件。失败时有程序重新构建，尚未确认两处 Rust 报错缺的是哪一个文件。
