# 请求记录（`aigit agent turns`）

负责人 2026-12-27 定：前端按“我交代的一件事，现在走到哪了”来看。一次请求从用户发话开始，到 agent 停下结束。这一篇讲请求怎么记、怎么读、别的机器能看到什么。页面见 [web.md](../web.md)。

## 记什么

宿主 hook 已经送来开始和结束的时机，`aigit-agent` 在中心的 `agent/turns/` 下记账，每个会话一个文件，只追加，一行一个 JSON：

| 行 | 什么时候写 | 字段 |
|---|---|---|
| `start` | `TurnStart`；或者没有进行中的请求，却看到 `BeforeModel` | `at`、`agent`、`session`、`dir`、`text`、`text_cut` |
| `end` | `TurnEnd`，且这次没有用 `Continue` 让它接着做 | `at`、`outcome`、`background`、`reply`、`reply_cut` |
| `closed` | `SessionEnd` | `at` |

- 时间是 Unix 秒，取 hook 进来的那一刻，等落地的时间不算在内。
- `text` 是用户原话，`reply` 是 agent 停下时的最后一段话。宿主不给就是 `null`，不从别处猜。各留前 4000 个字符，截过的把 `text_cut` 或 `reply_cut` 记成 `true`。
- 不分宿主，只有一条规则：没有进行中的请求却在问模型，就是有一次没看到开头的请求，从看到的这一刻记起，`text` 是 `null`。`agy` 一直这样，别家在中途装上 hook、或停下后自己被后台任务叫起来时也这样。会话已经 `closed` 的，只有 `TurnStart` 才重新开始记。
- 子 agent 的开始和结束不算请求，不记。
- 记账不读目录状态，也不等目录锁。目录状态坏了照样记。记账失败只写标准错误，不影响记版本、送话和落地。
- 文件名是 `store::key("<宿主>/<会话号>")`。没有会话号就不记。
- 写入中断留下的半行，照 [who.md](who.md) 的办法用换行隔开，读时跳过。

## 轮末扩展

用 Git 配置 `aigit-agent.turnEnd.<名字> = v1` 登记。顶层会话的 TurnEnd 完成处理并释放目录锁后，并行调用 aigit-<名字> agent-turn-end --json，即使没有新版本或宿主不能带回文字也执行。请求含 protocol、agent、session、dir、at，答复沿用轮开始格式。轮末等保存完成，耗时计入本轮。

## 请求开头的扩展

用 Git 配置 `aigit-agent.turnStart.<名字> = v1` 登记。带会话号的顶层 `TurnStart` 在记下开头、完成本次处理并释放目录锁后，若宿主能带回 `Context`，并行调用各个 `aigit-<名字> agent-turn-start --json`。按[插件查找规则](../../plugins/README.md#怎么找到插件程序)找程序，在工作目录运行。子 agent 和补记开头的 `BeforeModel` 不调用。

标准输入是一份 JSON，`start` 和请求记录的开始时间相同。

```json
{"protocol":1,"agent":"codex","session":"01a2…","dir":"/w/a","start":1798384000}
```

标准输出也只给一份 JSON。用 `null` 表示没有话。

```json
{"ok":true,"protocol":1,"text":"…"}
```

每个程序限时 1 秒，超过 1000 个字符的回复截断并标明。按名字顺序把话并入本次回复，沿用普通附注的长度限制。失败、超时或协议不符只写标准错误。登记随现有配置缓存读取，空名单直接返回，缓存命中时不启动额外进程。

## 适配器给什么

`HookEvent` 加 `prompt`，`TurnEnd` 加 `reply`，都是可空字段，协议版本不变。

- Claude、Codex：`UserPromptSubmit` 的 `prompt`，`Stop` 的 `last_assistant_message`。
- `agy`、`dsh`：现在的 hook 里没有，留空。

## 怎么读

`aigit agent turns [--since <Unix 秒>] [--agent <宿主/会话>] [--dir <目录>] [--last <条数>] [--json]`，按开始时间排序。`--agent` 指定会话，`--dir` 精确匹配记录中的工作目录，`--last` 只留过滤后最后几条。指定会话和条数时，从文件尾部倒读到够数。`--since` 只给在那以后还没结束的请求，文件最后修改早于它的不打开。

重复查询可以用 `--if-revision <上次的 revision>`。按目录查只读该目录的活动状态。跨目录查按状态文件标记复用会话和最后活动时间，`agent/turn-activity` 删除后自动重建。筛选条件、记录文件和会话活动时间都一致时返回 `unchanged: true`，省去 `turns`。

需要维护多会话历史的插件用 `--delta --json`，标准输入为上次回答的 `sources`，首次传 `{}`。回答里的 `sources` 列出本次范围内的全部记录文件标识和各自版本，`updates` 按标识给出有变化的会话记录，按组替换。已有标识若从 `sources` 消失，就删除这一组。`--delta` 与 `--last`、`--if-revision` 互斥。

```json
{"ok":true,"turns":[{
  "agent":"codex","session":"01a2…","dir":"/w/a",
  "start":1798384000,"end":1798384300,"state":"done",
  "text":"…","text_cut":false,"reply":"…","reply_cut":false,
  "last_seen":1798384300}]}
```

`state` 从账里算，不另存：

| `state` | 意思 |
|---|---|
| `running` | 有开始，没有结束，也没有后来的请求 |
| `waiting` | 停下了，宿主说后台还有活在跑，之后没有新的请求 |
| `done` | 正常停下，或宿主没说有没有出错 |
| `failed` | 宿主说这一轮出错、被打断或到了上限 |
| `lost` | 没看到结束，就有了下一次请求或会话已经关了。`end` 是 `null` |

`last_seen` 是最近一次看到这个会话动的时间：请求自己的开始和结束，加上目录状态里同一会话的 `last_hook`。`running` 只说明没看到结束，宿主被强行结束时也会停在这里，读的一方要把 `last_seen` 一起显示。

一次请求里一个会话停下几次（被叫醒接着做），只要中间没有新的开始，取最后一次停下的结果。

## 查看其他机器的会话和请求

同一个仓库内的机器默认完全互信。可以从当前工作目录查各台机器的会话。

```sh
aigit agent sessions --all-machines
aigit agent sessions --on windows-wsl --json
aigit agent sessions --on self --json
```

不指定机器时，`aigit agent sessions` 直接读取本机各宿主的历史会话。`--on` 接受机器名、机器号、唯一短号或代表本机的 `self`。`--all-machines` 合并本机最新记录和其他机器上次同步的名单。查询只读，后台尚未刷新时也能看到本机新开的会话。

跨机查询的 `sessions` 每项带 `machine`、`local` 和 `to_agent`。远程会话的 `snapshot_at` 是该机名单上次变化的时间。本机按原有规则给出 `current_sessions` 和 `capabilities`。读取其他机器的名单失败时，`--all-machines` 仍显示本机记录，原因放在 `errors`。要主动刷新本机并同步，使用 `aigit message sessions --refresh`。

[消息插件](../../multi/max.md) 刷新时一并上报最近 7 天的请求，每台机器至多保留最近 500 次。`aigit message turns --json` 只读已经同步的快照。`turns` 包括原话、回复、目录、起止时间、状态、最近活动时间和截短标记。旧版机器可以只上报宿主、会话号、起止时间和状态。尚未上报的机器以 `turns: null` 和 `turns_at: null` 表示。读取失败时保留上次成功的记录，内容相同则保留原上报时间。

超出共享范围的请求，可以通过[任务卡](../card.md)按需查询。`aigit card show <卡号> --full --json` 让执行机从本地历史中读取归属这张卡的请求，独立于上述 7 天和 500 条的范围。首次返回 `details_pending: true` 时，等同步后再用原命令查看。内容以执行机保存的记录为准，仍受本页开头所述的宿主缺失字段和每段 4000 字符限制。

`aigit card show <卡号> --recent` 查看近期对话和工具调用，优先读取已同步的活动记录。`aigit message recent <宿主> <会话号> --on <机器>` 可直接查看该会话上报的近期活动。

## 还没做

- 一个会话派给另一个会话的活，现在没有可靠的来源，不按时间猜。
- `agy`、`dsh` 的原话。
- 旧记录的清理。每次请求最多几十 KB，先看实际增长。
