# 用 TypeScript 写插件

2026-12-31。[`aigit-site`](../../aigit-pro/aigit-site/) 用 TypeScript，库在 [`aigit-web-kit/ts/`](../../aigit-plus/aigit-web-kit/ts/)。

## 选型结论：Deno

选型时用同一份最小 HTTP 服务程序实测了三种单文件编译方案（在 macOS arm64 上编译全部 5 个发布平台，并用真实的 Rust `std::fs::File::try_lock()` 程序核对文件锁互斥与 `FD_CLOEXEC`）：

| 维度 | Deno 2.9.10（选定） | Bun 1.5.0 | Node 26.13.1 SEA |
|---|---|---|---|
| 5 个发布平台交叉编译 | 全部直接产出（`deno compile --target`） | 全部直接产出（`bun build --compile --target`） | 不支持交叉编译；Homebrew 版禁用 SEA |
| Linux ELF 最高 glibc | `GLIBC_2.27`（x86\_64 / aarch64，满足 2.28 基线） | `GLIBC_2.17`（另支持 musl） | 取决于宿主机二进制 |
| macOS 最低系统版本 | `minos 12.0` | `minos 13.0` | 取决于宿主机二进制 |
| 最小服务体积（原始 / `.tar.gz`） | macOS arm64：67.5 MB / 28.6 MB；Linux x64：105.1 MB / 34.4 MB；Win x64：80 MB | macOS arm64：133 MB / 65.5 MB；Linux x64：154 MB / 76.2 MB；Win x64：155 MB | 约 100+ MB（无法跨平台） |
| 单实例文件锁（与 Rust 互斥） | 内置 `FsFile.tryLockSync` / `unlockSync`（Unix `flock` + `FD_CLOEXEC`，Windows `LockFileEx`），实测与 Rust 双向互斥且子进程不继承锁 | 无内置 API，需经 `bun:ffi` 调各平台 libc / `kernel32.dll` + `_get_osfhandle`，跨平台脆弱 | 无内置 API，C 原生扩展无法跨平台编入单文件 |
| 脱离终端常驻与沿原入口换版 | `spawn(..., { detached: true }).unref()` 脱离终端不占管道；`Deno.execPath()` / `argv0` 保留软链路径，实测软链切版后放锁交接成功 | `process.execPath` 会解开软链，需自行解析 `argv0` | 需额外封装且无法交叉打包 |
| 类型检查、测试与依赖 | 内置 `deno check`（TS 6 `strict`）、`deno test --junit-path`、`deno lint`、`deno fmt`，零外部依赖 | 无内置类型检查器，需另装 `typescript` | 需另装工具链与构建器 |
| 最小服务热启动 / 空闲内存 | ~28 ms / ~34 MB | ~11 ms / ~19 MB | 未达交叉编译与锁门槛 |

选择 **Deno** 的决定性理由：

1. **五平台单文件交叉编译一次过**，Linux 产物最高只依赖 `GLIBC_2.27`（不超出仓库 `2.28` 基线），体积比 Bun 小一半以上。
2. **原生跨平台文件锁与 Rust 同一套系统调用**（Unix `flock`、Windows `LockFileEx`），与现有 Rust 版 `server.lock` 和 `AIGIT_RUN_LOCK` 严格互斥，无需 FFI 或原生扩展。
3. **常驻、换版与工具链闭环**：可脱离终端常驻、沿原软链入口自检换版交接、捕获 `BrokenPipe` 以 141 静默退出；类型检查、JUnit 测试报告和代码检查全部内置，零外部 npm 依赖，不访问 CDN。

## 放在哪

- 整个仓库根目录下放一份 [`deno.json`](../../deno.json)（开启 `strict`）和 [`.deno-version`](../../.deno-version)（锁死 Deno 版本，CI 与本机共用）。
- 插件仍是一个目录一个，入口在 `<插件目录>/src/main.ts`，如 `aigit-pro/aigit-site/src/main.ts`。
- 共用库在 `aigit-plus/aigit-web-kit/ts/`，工作记录静态页在 `aigit-plus/aigit-web-kit/page/`，`aigit-site` 用 `import ... with { type: "text" }` 编入页面。`aigit-web` 的 `status` 和 `_tick` 经常被单独调用，为省去启动 Deno 的时间，后端改用 [Go](go.md)，用 `go:embed` 编入同一份页面。
- 在 `release/plugins/<名字>.json` 里用 `"ts"` 写明入口与目录，打包脚本、`aigit plugins dev`、`release.yml` 和 `aigit-test-kit` 都从这里认，不另写名单：

```json
"entrypoints": ["aigit-site"],
"ts": {"aigit-site": "aigit-pro/aigit-site"},
```

## 三条规矩

1. **开启 `strict`，读进来的 JSON 必须校验。** 外部命令或磁盘文件读出的 JSON 经 `aigit-web-kit/ts/kit/decode.ts` 校验，必填字段缺失或类型不对直接报错，不能悄悄变成 `undefined` 或空值。
2. **错误带结构化错误码。** 使用 `KitError(code, message)`，分支判断只认错误码或结构化字段，不比对给人看的说明文字。
3. **共同格式两边对齐。** 日志、版本、`--version` 参数解析读取 `aigit-plus/aigit-plugin-kit/samples/` 里的同一批样例核对；多机现状单与消息目录分别读取 `aigit-pro/aigit-multi-kit/samples/` 和 `aigit-pro/aigit-max/aigit-max-kit/samples/` 里的样例核对；工作记录两边都读 [work.json](../../aigit-plus/aigit-web-kit/samples/work.json)，改动格式时同时更新。

## 编译、测试、检查

```sh
aigit test exec -- deno check aigit-plus/aigit-web-kit/ts/ aigit-pro/aigit-site/src/
aigit test exec -- deno lint
aigit test exec -- deno fmt --check
aigit test exec -- deno test -A aigit-plus/aigit-web-kit/ts/ aigit-pro/aigit-site/src/
aigit test exec -- cargo test -p aigit-test-kit --test site  # 现有黑盒集成测试
aigit plugins dev site                                       # 从源码编好并热装到本机
release/package.sh --plugin site                             # 打成独立插件包
```

- 打包和 `aigit plugins dev` 通过 `target/ts/` 下的临时入口向程序注入版本号、提交号和 `dirty` 标志，不修改源码树。平时直接 `deno run` 时版本为 `unknown`。
- `.aigit/config` 的 `block.ts` 负责主干 TypeScript 检查（`deno check`、`deno lint` 与 `deno test --junit-path=target/ts/junit.xml`），没装 Deno 时以退出码 `127` 按命令未运行处理。
- 现有黑盒测试（`aigit-pro/aigit-site/tests/`）留在 Rust 里原样运行，不因换语言重写；`aigit-test-kit` 按 `release/plugins/*.json` 的 `"ts"` 字段按需编译单文件程序并按源码时间戳缓存。

## 要装什么

- 编译、类型检查和跑 TypeScript 单测需要 Deno，版本见根目录 `.deno-version`（建议装到 `~/.local/bin/deno`）。只改无关的 Rust 插件时不触发 `block.ts`。
- 终端用户无需安装 Node 或 Deno：打出的独立单文件程序内置运行时与前端静态资源，在干净目录中可直接运行。
- Deno 2.9 编出的程序需要 Linux glibc 2.27+、macOS 12+ 或 Windows x86\_64。
