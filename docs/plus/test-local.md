# 在当前目录调试

`aigit test local --plan` 列出基线、改动路径、命中的测试块和命令。`aigit test local` 重新计算一次，在工作目录根逐块运行。两者都支持 `-C` 和 `--json`。要自己指定命令，用 `aigit test exec -- cargo test -p api`，参数直接传给程序。两种入口都复用[进程组和临时目录收尾](test.md)。

## 选块依据

1. 通过中心的 `status.base` 取本目录实际基线，比较工作区最终内容。包含已提交未落地、暂存、未暂存、删除和未被忽略的新增文件。改名同时计算旧、新路径。尚未追到的主干变动不计入。
2. 已经落干净时优先看 `last_landed`，没有提示则从本目录的已落地记录里找当前基线可达、仍有效的最近一次自身落地，取这次提交对第一父提交的路径差异。实际运行仍用当前目录内容。
3. 沿用 `part` 的块路径、全局文件与忽略规则。`autoBlocks` 开启时还核对块定义、读集和依赖图。需要给未发布的工作区算图时，在临时 Git 目录里建对象和索引，复用原仓库对象。`mode` 控制主干工作进程，本地请求始终以缩小范围为目标。
4. 只有选中非空真子集，且块命令与已配置的整套命令不同，才会执行。脚本内部实际做多少工作由仓库的块命令决定。

## 按包选

没有配置测试块，或测试块选不出更小的范围时，目录根有 `Cargo.toml` 或 `go.mod` 就按包选。默认测改到的包，并运行启动受影响 Go 程序的 Rust 测试。其余可能受影响的包会列出来并写明原因，加 `--affected` 才一起测。

| 原因 `why` | 怎么认 |
| --- | --- |
| `depends_on` | Cargo 或 Go 里直接或间接依赖改到的包，包括测试导入。只改了 Rust 的 `tests/`、`benches/`、`examples/` 或 Go 的 `*_test.go` 时不往外传 |
| `starts` | Rust 测试代码里写到了受影响的程序名，如 `"aigit-card"`。只给测试用的助手库里写到的，也算用它的包。Go 程序名取 `main` 包的目录名 |
| `reads` | 源码里写到了改动的路径或它的上级目录，并且有走出本包的写法（`CARGO_MANIFEST_DIR` 或 `"../`） |
| `workspace` | 改了根上的 `Cargo.toml`、`Cargo.lock`、`rust-toolchain` 或 `.cargo/config.toml`，全部 Cargo 包都算。改了根上的 `go.mod`、`go.sum`、`go.work` 或 `go.work.sum`，全部 Go 包都算 |

- Cargo 用 `cargo metadata` 给出的测试入口路径归属文件，入口放在包外也算声明它的包。命令由 `aigit-test.packagesCmd` 定，默认 `cargo test {packages}`，`{packages}` 换成 `-p 甲 -p 乙`。
- Go 用 `go list` 取包和导入关系，按完整导入路径生成 `go test` 命令。两种语言都选中时分两块跑。Go 查询失败时记日志，计划改用 `go test ./...`，有 Cargo 工作区时也列出 `cargo test --workspace`。
- 认名字会多算，不影响对错。运行时才拼出来的程序名和路径认不出，全仓扫描的测试也认不出，如 `no_prose_match`。这些靠主干测试发现。
- 只改了包以外的文件时，默认不测，原因是 `only_affected` 或 `ignored`。
- 按近 300 次落地重放，改到的包平均占全仓测试的 10%，中位数 4%。加上受影响的是 49%。[按测试条数算](../plan-native/test-scheduling-merge.md#还有多少空间)，不是按时间。

## 输出和回执

`--json` 给出 `ok`、`plan`、`workdir`、`base`、`landing`、`paths`、`reason`、`units`、`packages`、`executed`、`passed`、`run_id`。每块有 `block`、`cmd`、`passed`、`exit_code`。子进程输出转到标准错误。未运行时 `passed` 为空。计划正常返回 0，执行全部通过返回 0，任一块失败返回 1，要求执行但无法选块时返回 2。

| `reason` | 含义 |
|---|---|
| `no_changes`、`ignored` | 无可测改动或全部命中忽略规则 |
| `no_blocks`、`global` | 未分块或碰到全局文件 |
| `insufficient_dependencies`、`unknown_dependency` | 缺当前定义的依赖记录或图无法确定范围 |
| `unmatched`、`all_blocks`、`full_suite` | 改动无法归块、选中全部块或命令会跑整套，且无法按包选 |
| `only_affected` | 没改到任何包，但有包可能受影响 |

实际跑完才把报告原子写到本工作目录的 `git rev-parse --absolute-git-dir` 下的 `aigit-test-local.json`。主干二分、缓存、通知和 git notes 单独管理。agent 对照工具开始时的 `run_id`，核对新回执的目录、基线、执行与退出结果，按块名和命令识别范围。遇到重叠的本地检查时放弃用这份回执推断对应关系。
