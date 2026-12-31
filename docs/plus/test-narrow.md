# 范围写大了自动缩小

AI 申请测试时常常写成全仓。用户用 `aigit run` 跑测试时，默认按这个目录的实际改动缩小范围，不报错，也不用重写命令。来由见[调度讨论](../plan-native/test-scheduling.md#候选做法)。

```sh
git config aigit-test.narrow false   # 关掉，默认开
```

**没测的那些包都留给主干测试。** 主干测试没在跑的仓库，等于没人测，可以关掉这一项。

## 怎么处理

支持 `cargo test` 和在仓库根运行的 `go test ./...`。改动取[本目录对基线的差异](test-local.md#选块依据)，包之间的关系沿用[按包选](test-local.md#按包选)的判断。

| 命令要测的 | 怎么办 |
| --- | --- |
| 全仓，或超过 5 个包 | 测改到的包。Cargo 还会选中启动受影响 Go 程序的测试所在包 |
| 点名的包没改到，但可能受影响 | 照跑 |
| 点名的包和改动没关系 | 不跑，说明原因 |
| 按名字挑的测试，如 `cargo test -p api create` | 照跑 |
| 只改了文档，或没有改动 | 不跑，点名了受影响的包除外 |
| 只改了根上的 `Cargo.toml`、`Cargo.lock` 或工具链 | 照跑，全部包都受影响 |
| 看不出要测哪些包，如 `sh -c`、`cargo nextest`、`--manifest-path` | 照跑，记一条日志 |

- `--test`、`--lib` 这类只挑一类目标的，先看哪些包有这类目标，再按上表算。改写后没有包用得上的 `--lib` 会去掉，否则 Cargo 会报错。
- 只改 Go 程序时，点名运行它的 Rust 黑盒测试照跑。全仓命令按 Cargo 包缩小，一个包里可能有多项测试。
- 改了 Go 源码时，`go test ./... -run TestA -count=1` 只把 `./...` 换成改到的包的导入路径，保留其他参数。没有 Go 源码改动时照跑，因为 Go 测试也可能编译 Rust 程序。指定其他包范围、使用 `-tags` 等无法确认范围的选项时照跑。
- 目录根没有 `go.mod` 时跳过 Go 查询。缺少 Go 或 `go list` 失败时，原命令照跑，日志代码为 `go_list`。
- 带 `--features` 又需要缩小时照跑，因为功能可能属于被去掉的包。
- `cargo check`、`cargo build`、`cargo clippy`、`--no-run` 不管。`aigit test compare` 对照的就是原命令，也不缩小。
- 测试里再启动的不再缩小。取不到基线、读不到包关系时照跑，原因记在日志里。

## 照原样全跑

`aigit run --full "<理由>" -- cargo test --workspace`。整套验收和复现失败时用，理由会记下来。派去修主干失败的任务卡自动放行，不用写。

`aigit logs test --level info` 列出每次的决定。`--code narrow_full` 只看写了理由的，`--code narrow_unreadable` 看有多少命令认不出，`--code narrowed` 看缩小了多少。

## 结果怎么说

结束时最后一行写明测了哪些、哪些可能受影响的没测。什么都没跑时退出码是 0，并写明没有跑测试。改到 Go 包而这次只请求了无关的 Cargo 包时，说明会给出可直接运行的 `go test` 命令。

`--json` 在缩小时把说明放在 `changed.narrowed`，含 `changed`（改到的包）、`tested`、`left`（受影响没测的，带 `why` 和 `of`）、`unrelated`。没有跑测试时 `passed` 和 `exit_code` 为空。

实际跑的命令还写进工作目录 git 私有目录下的 `aigit-test-exec.json`，有 `run_id`、`asked`、`ran`，`ran` 为空表示没跑。`aigit-agent` 据此判断哪些检查通过了，所以“写着全仓、只测了一个包”不会把别的包先前的失败当成已修好。
