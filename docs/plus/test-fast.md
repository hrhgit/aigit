# 主干快速编译与本地失败对照

仓库可在安装测试插件后单独配置快速检查。以下例子使用 Rust 的结构化输出。

```sh
aigit test install
git config aigit-test.fastCmd 'cargo check --message-format=json'
aigit test status --json
```

也可为已有测试块配置 `aigit-test.block.api.fastCmd`，例如 `cargo check -p api --message-format=json`。全局命令与各块命令可同时配置。未配置时沿用普通测试。`mode=off` 和共享结论接收机停用本机快速检查。

## 何时运行

- `landed`、`main_advanced`、`reverted` 事件唤起独立工作进程。它在 `.git/aigit/test/fast/` 下单独管理锁、检出、Cargo 构建目录、运行状态、缓存与 `results.json`。主干落地、自动跟随和慢测试都无需等待编译。前台 `test run` 仍负责普通测试。
- 每轮按最新主干运行所有已配快速命令，沿用测试执行器与超时设置。块名及路径来自原块定义，快速轮次单独复核，跳过慢测试的合命令、读集采集和 JUnit。测试中主干或定义变化时重新取最新一版。后台日志在 `fast/worker.log`。
- 失败后从已通过的提交开始二分。缺上轮结果时尝试用第一父提交作对照。复用分界两侧复核和归因目录查询。超时、无法确定来源、前后错误不同等情况保留未知。已有归因的同一组错误在后续主干上继续核实。确认失败时按 `aigit-test-fast:<块键>:<归因提交>` 发送修复待办，后续用 `--checking`、`--main` 和 `--clear` 暂停、确认和撤回。

## 对照证据

`aigit test status --json` 的 `fast` 含 `main`、`definition`（测试配置指纹）和 `checks[]`。检查项为 `block`、`command`、`passed`、`diagnostics`、`culprit`、`dir`、`notified`。注意核对 `fast.main`，检查过程中它可能落后于主干。普通主干测试的 `last_tested`、`last_passed` 与 `tests:` 说明独立结算。带 `--message-format` 的普通测试若有经二分核实的 Cargo 错误，也在 `test/results.json` 提供本轮证据。缓存命中缺少完整诊断时不能推断。

适配器从失败命令的 Cargo JSON 行里读取 `compiler-message` 中级别为 `error` 的记录，要求有错误码、目标名、主位置及末尾的 `build-finished` 失败标记。按错误码、目标、文件、行列和位置列表摘要排序比对。缺错误码、缺完成标记或解析失败时放弃推断。宿主的可用字段见[对照表](agent/hosts/README.md)。

[自动落地](agent/landing.md)只在版本稳定、根目录、实际基线与证据提交相同、配置和命令一致、全部错误相符、已定位到另一个仍存在的负责目录时，说明主干已有同错。本地失败仍可见，已有独立阻挡保留。`aigit test exec -- …` 可以按里层命令对照。`aigit test local` 仅在回执证明只运行了一个块，且块名、命令和完整错误都对应时对照。多个块的混合输出无法证明错误属于哪一块。普通文本、不同参数、缺输出、仅有主干红灯或已有错误中混有新错，都按原失败规则处理。

如果本地先报错，agent 按检查范围记下当时的版本、基线、配置以及命令和错误的摘要。后台定期核对，自动落地前也会再查。主干诊断晚到时，仍按上述条件比对。只有本地版本和配置都没变，且这一范围内每次未解决的失败都能由同一份诊断解释，才解除该范围的阻挡。比如编译报错已找到来源，另一次测试失败仍会挡住自动落地。最后一项解除时撤回提醒。核对本身既不算检查通过，也不触发落地。
