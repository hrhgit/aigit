# 主干出错后找人修（`aigit-fix`）

`aigit setup` 默认启用。单独运行 `aigit fix install` 会登记状态、后台重试和派工检查。`aigit fix uninstall` 撤销登记。没有跟进插件时，测试仍记录失败，普通落地照常进行。

## 查看进度

`aigit fix status` 列出未解决的问题。加 `--json` 可查 `jobs` 里的来源、作者目录、收件目录、卡号、交出时间 `handed_at` 和原因 `reason`。加 `--source test` 只看测试来源。

| 状态 | 含义 |
|---|---|
| `waiting` | 等作者结束这轮，或等主干和复验结果 |
| `told` | 已给作者留下待办 |
| `assigned` | 已交给修复卡 |
| `elsewhere` | 来源在另一台机器，由那台跟进 |
| `stuck` | 目录、收件程序或派工等条件缺失，后台会重试 |

`aigit status` 显示交不出去的原因。交出去满 10 分钟还没修好会报 `repair_timeout`，问题标 `overdue: true`。原会话或原卡继续修，修好并通过复验就能落地。

`aigit fix status --source test --json` 的 `failures` 列出各测试块的失败和完整用例名。`claimed` 表示已有跟进安排。未查明来源或交不出去的确定失败可由[派工规则](card-watch.md)开卡。之后查到来源需要派修时，沿用已有的规则卡。

## 文件提醒

`aigit fix status --source crosscheck --json` 和 `--source bigfile` 可分别查看两类提醒。`held` 列出没交出去的原因，`told_keys` 列出各目录可能已经收到的键。来源的 `status` 也会显示未送达的提醒。交叉检查和大文件只报告当前问题，`fix` 负责送话、重试和撤回。附注和拆分待办都交给文件负责人，不另开修复卡。

## 交给谁

[测试](test-failures.md) 找到来源后，等作者本轮结束。作者自己修好了就撤掉问题。关闭派工时也等，按测试块把有关路径交给目录里的负责人。启用[派工](dispatch.md)后优先交回原会话，已结束的派工会话先尝试续开。待办可能已经送到时保留原收件人。

无法续接时，同一次落地只开一张卡。后发现的失败追加到同一张卡。两次落地合起来才失败或已复现的偶发失败直接派修。默认沿用落地记录里的宿主，可用 `git config aigit-fix.fixer codex` 指定，也可以填用空格隔开的宿主、模型和思考强度。

[停放](park.md)接手后沿用原修复。停下提交进主干后按交接说明交回版本，派工等放回的复验结果。放回后结清，主动放弃时卡记为 `dropped`。

## 插件怎么接

来源用 `sync` 报告当下仍成立的全部问题，按来源递增序号。确认解决后从下一份报告移除，读取失败就保留上一轮。跟进记录保存在 `<AIGIT_DIR>/fix/state.json`。复查用 `aigit-fix.recheck.<来源>=v1` 登记。[请求和回答](../plan-local/aigit-fix.md#接口)
