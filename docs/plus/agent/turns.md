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

`aigit agent turns [--since <Unix 秒>] [--json]`，按开始时间排序。`--since` 只给在那以后还没结束的请求，文件最后修改早于它的不打开。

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

## 别的机器能看到什么

负责人 2026-12-27 定：一起干活的各方完全互信，原话不必藏在本机。机器之间传[任务卡](../card.md)，自动卡以原话为目标，手写卡带目标和结果。下面是现在的行为。

`aigit-message` 刷新会话名单时一并上报请求，**只报 `agent`、`session`、`start`、`end`、`state`**。原话和回复留在本机。标题走已有的会话名单。

- 放在消息状态的独立扩展 `turns` 里，规则和会话名单一样：没变化不改，旧程序看不懂也不影响。
- 只报最近 7 天、最多 500 次，超出的先去掉旧的。
- 读不到本机记录时留着上一次报的，不报成空。

`aigit message turns --json` 只读已经收到的数据，不联网、不刷新：

```json
{"ok":true,"machines":[{
  "machine":"3e02…","local":false,
  "turns_at":1798384000,"turns":[{"agent":"codex","session":"…","start":1,"end":2,"state":"done"}],
  "sessions_at":1798384000,"sessions":[{"agent":"codex","session":"…","dir":"…","title":"…","idle_since":null}]}]}
```

那台机器还没报过请求时，`turns` 和 `turns_at` 是 `null`，和“报了，一次都没有”分开。

## 还没做

- 一个会话派给另一个会话的活，现在没有可靠的来源，不按时间猜。
- `agy`、`dsh` 的原话。
- 旧记录的清理。每次请求最多几十 KB，先看实际增长。
