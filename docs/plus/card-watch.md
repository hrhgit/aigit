# 自动派工规则

在接入仓库的工作目录运行 `aigit card watch new`，把条件和任务卡模板存到本机。后台每分钟核对一次。规则触发时新开派工卡，卡上有独立的结果、日志和触发原因。测试失败已有跟进安排时会跳过。要让同一会话接着做，模板里用 `--append <派工卡号>`。要单独启动 Agent，写 `--to`、`--model`、`--effort`，或只写 `--model <快捷词>`，可以指定 `--on`。用 `aigit card aliases` 查快捷词，用 `aigit agent models <宿主>` 查模型。

## 举例

把下列示例的卡号、测试名、宿主和模型换成仓库实际使用的值。

```sh
aigit card watch new --test-failed api --goal "排查接口测试失败" \
  --plan "先看主干测试结果，复现问题，再定位引入失败的提交" \
  --done-when "写明原因和复现步骤" --to codex --model codex/gpt-6.2-sol --effort high

aigit card watch new --overdue '*' --estimate 45m --goal "核对任务进度" \
  --plan "读取触发卡的最新记录，指出卡在哪一步" --to codex --model codex/gpt-6.2-sol --effort high

aigit card watch new --completed '*' --append c81f --goal "逐张复查完成的任务"
aigit card watch new --at 2030-01-01T09:00:00+08:00 --every 1d --append c81f --goal "整理当天进度"
```

## 触发条件

| 条件 | 什么时候开卡 |
|---|---|
| `--at` | 指定时间到达后检查时开一次。使用带时区的日期时间 |
| `--every 30m` | 每隔 30 分钟开一次。与 `--at` 合用时按指定时间起算。停机期间错过多个周期，恢复时补一张，再回到原节奏 |
| `--completed <卡号>` | 指定卡已做完，开一次。写 `'*'` 就监听登记后完成的每张普通卡 |
| `--overdue <卡号> --estimate 45m` | 从开工时间算起，达到给定时长时还在执行且尚未写结果。写 `'*'` 监听每张普通卡，同一卡只触发一次。原任务继续执行 |
| `--test-failed <名称>` | 按 `aigit fix status --source test --json` 的测试块或完整用例名匹配。写 `'*'` 监听所有块。每块首次看到确定失败且无人跟进时开卡，持续失败只开一次，看到恢复后再次失败再开卡。超时、未核实、时好时坏均不触发 |

同一个失败命中多条规则时，只开一张卡。自动派修正在等作者、已交待办或正在开卡时，规则会跳过。规则先开卡、随后才查明是哪次落地引起时，自动派修沿用这张卡和规则指定的目标。

时长写正整数加 `s`、`m`、`h` 或 `d`，一天按 24 小时。循环条件加 `--once` 只开第一张。通配卡号跳过规则自动开的卡和消息卡，以免相互触发。单项测试名需要测试报告。检查只能看到当时记录的状态，两次检查之间已恢复的短暂失败可能看不到。

## 管理

```sh
aigit card watch ls                 # 规则号、条件、次数、最近的卡号
aigit card watch ls --json          # 含模板、执行时间、状态
aigit card watch stop <规则号>
aigit card watch continue <规则号>
aigit card watch drop <规则号>
aigit card watch check              # 立即核对，满足条件会实际开卡
```

自动检查需要发起机在本仓库启用 `aigit dispatch install` 和 `aigit daemon install`。暂停或删除规则后，已经开出的卡仍按原计划执行。恢复时按当前可见的状态核对。规则保存在公共 Git 目录下的 `aigit/card/watch/rules.json`，由登记规则的机器负责检查。每张卡的 `watch` 记录来源规则号、序号、触发对象、原因和时间。
