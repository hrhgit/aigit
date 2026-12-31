# 用 Go 写插件

2026-12-30。新写的小插件默认用 Go，第一个是 [`aigit-logs`](../../aigit-plus/aigit-logs/)，照着它写最快。

## 什么时候用

| 情形 | 用什么 |
|---|---|
| 主要调 `aigit`、`git`，读写 JSON，做点网络或定时的事 | **Go** |
| 每次工具调用都要起一个进程，或要直接用 Rust 库（如 `aigit-graph` 的代码分析） | Rust |
| `aigit-agent` 底座 | **Go**，从头写，见[底座方案](../plan-agent/README.md) |
| 以网页为主 | 页面在浏览器里，后端用 **Go**（`aigit-web` 和 `aigit-site` 共用 `aigit-web-kit`） |

好处主要是冷编译快，以及改 `aigit-plugin-kit` 时少一个要跟着重编的包。测试时间大多花在启动 `aigit` 和 `git` 上，换语言不会变快。

负责人 2026-12-30 点名迁移的插件中，files、platform、issue、line、github、daemon、dispatch、card、versions、server、multi、board、message 迁 Go。2026-12-31 调整，web 和 site 的后端都迁到 Go。其余已有插件不动。

已迁完的有 `aigit-files`、`aigit-platform`、`aigit-issue`、`aigit-line`、`aigit-github`、`aigit-daemon`、`aigit-dispatch`、`aigit-card`、`aigit-web`、`aigit-versions`、`aigit-server` 和 `aigit-site`。原有 Rust 黑盒测试保留在各自的 `tests/`，由 `aigit-test-kit` 按发行清单的 `go` 字段编出程序。

## 放在哪

- 整个仓库一个 `go.mod`，在根上。插件还是一个目录一个，如 `aigit-plus/aigit-logs/`，`main.go` 直接放在里面。
- 共用库是 `aigit-plus/aigit-go-kit`（包名 `kit`），测试夹具是它下面的 `kittest`。只放已经有插件用到的东西，缺什么从 `aigit-plugin-kit` 搬什么。
- 在 `release/plugins/<名字>.json` 里写明哪个入口是 Go。打包和 `aigit plugins dev` 都从这里认，不用改别处：

```json
"entrypoints": ["aigit-logs"],
"go": {"aigit-logs": "aigit-plus/aigit-logs"},
```

## 骨架

```go
func main() {
	app := kit.Start("aigit-demo", "aigit demo [选项] [名字]...", "做什么，一句话")
	defer app.Recover() // 崩溃也留一条日志
	limit := app.Flags.Uint64P("limit", "n", 50, "最多列出`条数`")
	names := app.Parse()
	if err := run(app, names, *limit); err != nil {
		app.Fail(err) // 记日志，按 --json 输出，以 1 退出
	}
}
```

`kit.Start` 已经带上 `--version`、`-C`、`--json`、`--help` 和[日志](logs.md)。版本号在打包时填入，平时 `go build` 出来的是 `unknown`。

登记和撤掉插件点用 `Git.SetPoints`，一次核对用 `Git.CheckPoints`。用 `App.SaySettings` 列出设置，用 `kit.ReceiveEvents` 逐行接收 `on-event` 的标准输入，主动读取用 `kit.Events`。处理失败时把错误传回调用者，由插件以非零退出码通知投递方。

## 三条规矩

1. **读 JSON 用 `kit.Decode`，不直接用 `json.Unmarshal`。** Go 会把缺的字段悄悄变成 0 或空，“不知道”就成了“没有”。`kit.Decode` 把不是指针的字段都当必填，缺了就报错。可能没有的写成指针，用 `kit.Says` 问开关是不是明确写了真。缺字段和 `null` 都能当成零值时才标 `kit:"optional"`。只允许省略、明确写 `null` 要报错的非指针字段标 `kit:"default"`。必须有键、值可以是 `null` 的指针字段标 `kit:"nullable"`。
2. **错误带错误码。** 用 `kit.Errorf("错误码", …)`，判断时用 `kit.IsCode`，不比对说明文字。`no_prose_match` 测试只查 Rust，Go 这边靠评审。
3. **共同的格式改了，两边一起改。** Rust 和 Go 的共用库读同一批[样例](../../aigit-plus/aigit-plugin-kit/samples/README.md)，只改一边，另一边的测试会失败。工作记录整理逻辑由 `aigit-plus/aigit-web-kit`（Go）提供，供 `aigit-web` 和 `aigit-site` 共用，由 `aigit-web-kit/work_test.go` 读取[工作记录样例](../../aigit-plus/aigit-web-kit/samples/work.json)核对完整输出。

## 编译、测试、检查

```sh
aigit test exec -- cargo test -p aigit-test-kit --test files --test platform --test issue --test history --test undo --test trials --test github --test daemon --test dispatch --test join
env -u AIGIT_CARD_ID -u AIGIT_CARD_EXECUTION aigit test exec -- cargo test -p aigit-test-kit --test cards --test change --test facts --test handoff --test origin --test relay --test wait
aigit test exec -- cargo test -p aigit-multi --test all -- versions_sync:: server::
aigit test exec -- go test ./...                      # 改了 Go 源码时只测改到的包
aigit test exec -- go test ./aigit-plus/aigit-logs    # 只测一个插件
go vet ./... && go tool errcheck ./... && go tool exhaustive ./...
gofmt -l aigit-plus aigit-pro aigit-integrations      # 有输出就是没排好
aigit plugins dev logs                                # 从源码编好，装到本机
release/package.sh --plugin logs                      # 打成独立的包
```

- `errcheck` 查没处理的错误，`exhaustive` 查没写全的 `switch`。版本锁在 `go.mod` 里，不用另装。
- 主干的 `go` 块先跑上面三项检查，再用 `go tool gotestsum` 跑测试，把 JUnit 报告写到 `target/go/junit.xml`。gotestsum 也锁在 `go.mod` 里。没装 Go 时记成“没跑起来”，编译或检查失败时记成整块失败。
- `aigit test status` 按完整包路径和测试名报错，如 `github.com/hrhgit/aigit/aigit-plus/aigit-logs::TestDurationsNeedANumberAndAUnit`。子测试失败时，主干命令用 Python 3 从报告里去掉同时报错的父测试，免得重跑同组的其他用例。重跑按 `/` 逐段精确匹配名字，转义特殊字符。整块测试和单条重跑都用 `-count=1`，让 Go 每次都实际执行。
- 按改动选块时，改动 Go 源码、`go.mod`、`go.sum`、共用样例、打包脚本或插件清单会选中 `go`。测试还会编译 `aigit`、`aigit-multi`、`aigit-versions`，所以改到这三个程序、它们在仓库里的依赖或 Cargo 工作区配置也会选中。只改无关的 Rust 插件时跳过 `go`。Nextest 和 Windows 仍覆盖全仓。
- `aigit test exec` 用 `go list` 认 Go 包和依赖。改了 Go 源码时，上面的 `go test ./...` 只测改到的包，Cargo 也能选中启动 Go 程序的 Rust 黑盒测试。要跑全部 Go 测试，用 `aigit test exec --full "整套验收" -- go test ./...`。见[自动缩小范围](../plus/test-narrow.md)。

## 要装什么

- 编译要 Go，版本见 `go.mod`。装了旧一点的（1.21 以上），它会自己下载对的版本。**只改 Rust 也不受影响，但打整包和跑 Go 测试需要它。**
- 用插件的人什么都不用装。程序是静态编译的，不挑 glibc，也能在 Linux 上直接编出 Windows 和 macOS 版。
- Go 1.27 编出的程序要 macOS 13 以上，Rust 程序是 11 以上。还要支持更旧的系统时，插件只能用 Rust 写。
