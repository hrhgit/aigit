# 主干快速编译与本地失败对照

仓库可在安装测试插件后单独配置快速检查。以下例子使用 Rust 的结构化输出。

```sh
aigit test install
git config aigit-test.fastCmd 'cargo check --message-format=json'
aigit test status --json
```

也可为已有测试块配置 `aigit-test.block.api.fastCmd`，例如 `cargo check -p api --message-format=json`。全局命令与各块命令可同时配置。未配置时沿用普通测试。`mode=off` 停用快检。设定远程运行机后，接收机仍执行本机快检，完整测试由指定运行机执行。接收机的 `test run` 继续读取共享结论。

## 何时运行

- `landed`、`main_advanced`、`reverted` 事件唤起独立工作进程。它在 `.git/aigit/test/fast/` 下单独管理锁、检出、Cargo 构建目录、运行状态、缓存与 `results.json`。主干落地、自动跟随和慢测试都无需等待编译。前台 `test run` 仍负责普通测试。
- 每轮按最新主干运行所有已配快速命令，沿用测试执行器与超时设置。块名及路径来自原块定义，快速轮次单独复核，跳过慢测试的合命令、读集采集和 JUnit。每次执行前清掉独立检出里上次留下的未跟踪文件，Cargo 构建目录单独保留。测试中主干或定义变化时重新取最新一版。后台日志在 `fast/worker.log`。
- 失败后从已通过的提交开始二分。缺上轮结果时尝试用第一父提交作对照。复用分界两侧复核和归因目录查询。超时、无法确定来源、前后错误不同等情况保留未知。已有归因的同一组错误在后续主干上继续核实。确认失败时按 `aigit-test-fast:<块键>:<归因提交>` 发送修复待办，后续用 `--checking`、`--main` 和 `--clear` 暂停、确认和撤回。

## 按实际基线补查

从工作目录读出实际基线的完整提交号，传给 `--commit`。即使主干已经从 A 快进到 C，仍可补查中间的 B。调用方要在后台运行这条命令，等待期间可以继续使用自己的工作目录。

```sh
aigit test fast --commit "$base" --block @all --json
aigit test fast --commit "$base" --block block:api --json
```

每次只查一个已配置的快检。全局用 `@all`，命名块用 `block:<名字>`。Rust 调用方可用 `aigit_test::fast::lookup(&repo, commit, block)`。提交须在当前主干历史中。关停或未配置时返回 `fast_disabled`，提交无效时返回 `fast_commit`。成功取到记录时退出码为 0，`ok` 表示查询成功。检查结果看 `check.passed`，超时看 `timed_out`。用 `main`、`definition`、`environment`、`check.block` 和 `check.command` 核对所需版本、配置、环境、范围和命令。

按需查询和后台共用 `test/fast/worker.lock` 与独立检出。先拿锁再查记录，缺失时执行一次，其余请求等待后读取同一份记录。版本记录在 `test/fast/versions/<完整提交号>/<摘要>.json`，内容与查询返回值相同。摘要包含提交、块定义、命令、配置和本机环境。快检使用配置覆盖后的环境变量，包括 `RUSTFLAGS`、`CARGO_BUILD_TARGET` 和 `PATH`，并核对可找到的 Cargo、Rust 和 C/C++ 编译工具的路径、大小与修改时间。环境只保存摘要，排除工作目录、会话编号和执行器重设的临时目录等值。脚本内部自行切换的工具和外部文件变化需要通过配置或环境变量体现。

版本记录保存单次快检的结果和诊断。二分与边界复核仍由最新主干的后台流程单独执行，所以失败时可能有额外执行。历史补查不发修复提醒，`check.culprit` 和 `check.dir` 留空。最新主干的 `test/fast/results.json` 单独保存归因和通知状态。补查 B 后，C 的最新报告与版本记录仍可读。补查占用检出目录时，主干事件唤起的快检排队等待，拿到锁后读取当时最新的主干。

## 对照证据

`aigit test status --json` 的 `fast` 含 `main`、`definition`（测试配置指纹）、`environment` 和 `checks[]`。检查项为 `block`、`command`、`passed`、`diagnostics`、`culprit`、`dir`、`notified`。注意核对 `fast.main`，检查过程中它可能落后于主干。普通主干测试的 `last_tested`、`last_passed` 与 `tests:` 说明独立结算。带 `--message-format` 的普通测试若有经二分核实的 Cargo 错误，也在 `test/results.json` 提供本轮证据。缓存命中缺少完整诊断时不能推断。

适配器从失败命令的 Cargo JSON 行里读取 `compiler-message` 中级别为 `error` 的记录，要求有错误码、目标名、主位置及末尾的 `build-finished` 失败标记。按错误码、目标、文件、行列和位置列表摘要排序比对。缺错误码、缺完成标记或解析失败时放弃推断。宿主的可用字段见[对照表](agent/hosts/README.md)。

[自动落地](agent/landing.md)只在版本稳定、根目录、实际基线与证据提交相同、配置和命令一致、全部错误相符、已定位到另一个仍存在的负责目录时，说明主干已有同错。本地失败仍可见，已有独立阻挡保留。`aigit test exec -- …` 可以按里层命令对照。`aigit test local` 仅在回执证明只运行了一个块，且块名、命令和完整错误都对应时对照。多个块的混合输出无法证明错误属于哪一块。普通文本、不同参数、缺输出、仅有主干红灯或已有错误中混有新错，都按原失败规则处理。

如果本地先报错，agent 按检查范围记下当时的版本、基线、配置以及命令和错误的摘要。后台定期核对，自动落地前也会再查。主干诊断晚到时，仍按上述条件比对。只有本地版本和配置都没变，且这一范围内每次未解决的失败都能由同一份诊断解释，才解除该范围的阻挡。比如编译报错已找到来源，另一次测试失败仍会挡住自动落地。最后一项解除时撤回提醒。核对本身既不算检查通过，也不触发落地。

## 复现与执行次数

在源码仓库运行以下命令。用例在临时仓库里写配置，直接核对命令写出的执行记录。

```sh
cargo test -p aigit-test --test all fast::
```

- 接收机从 A 快进到 C，补查 B 后再查 B 和 C。实际执行顺序为 C、B，各一次，慢测零次。检查前后对比工作目录文件、暂存内容和最新报告。
- 两个工作目录并发查同一提交和块，实际执行一次。改变 `RUSTFLAGS`、换块、换命令、改并行数各增加一次，回查原环境命中旧记录，合计五次。
- 补查中主干前进，原基线和新主干各执行一次。另用真实 Cargo 检查核对旧版本的 `E0308` 诊断。
- 即使后台已有通过记录且占着锁，`local`、`exec` 和直接编译仍各自执行并返回实际输出与退出状态。后台快检不能替代主动通过，也不触发落地。
