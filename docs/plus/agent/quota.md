# 查额度和停止原因

在执行机的工作目录运行。用 `aigit -C <目录> agent …` 选择目录。两个命令只读，分别查询当前可用性和指定轮次的最终结果。

```text
aigit agent quota <宿主> [--model <模型>] [--json]
aigit agent stop-reason <宿主> <会话号> (--turn <宿主回合号> | --start <Unix 秒>) [--json]
```

省略模型时按宿主在该目录的默认选择查询。派工用[请求记录](turns.md)中本次请求的 `session` 和 `start`。若拿到了原生回合号，用 `--turn` 原样传入。两种定位方式必选其一。即使上轮因额度停下，也要另查现在的额度。

```sh
aigit agent quota demo --model auto/m1 --json
aigit agent stop-reason demo s1 --start 1798384000 --json
```

```json
{"ok":true,"agent":"demo","supported":true,"state":"exhausted","reset_at":1798384600,"read_at":1798384100,"source":"cache","reason":"window_limit","windows":[{"duration_secs":18000,"remaining_percent":0,"reset_at":1798384600}],"complete":true}
{"ok":true,"agent":"demo","supported":true,"state":"known","reason":"quota","reset_at":1798384600}
```

## 额度字段

| 字段 | 含义 |
|---|---|
| `state` | `available` 有可用成员，`exhausted` 所有可选成员均已确认用完，其他情况 `unknown` |
| `complete` | 布尔值，是否覆盖该模型的全部可选成员和适用限制。覆盖不全仍可确认可用，不能确认全部耗尽 |
| `read_at` | Unix 秒，实际读数的时间。缓存沿用原读数时间，无读数时填查询时间 |
| `reset_at` | Unix 秒，最早能恢复的时间，无法确定或无需等待时为 `null` |
| `source`、`reason` | 来源码与原因码，如 `cache`、`direct` 和 `ok`、`window_limit`、`partial`。用小写字母、数字和下划线写固定代码 |
| `windows` | 窗口数组，缺少窗口时给 `[]`。每项给 `duration_secs`（整数秒）、`remaining_percent`（0 到 100 的数或 `null`）、`reset_at`（Unix 秒或 `null`） |

适配器按本机实际模型和可用路径汇总。一个成员要等所有限制解除，取卡住它的窗口里最晚的恢复时间。可替换成员之间取最早能恢复的时间。各窗口的百分比不能相加。经 Magpie 只读缓存，直连用宿主官方入口，避免发起推理。

## 停止原因字段

`reason` 只取 `quota`（额度耗尽）、`rate_limit`（临时限流）、`network`、`billing`、`auth`、`other`、`unknown`。命令据此给出 `state`，原因未知时为 `unknown`，其余为 `known`。可附 `reset_at`（Unix 秒），命令将缺省值输出为 `null`。

只认指定会话、该轮最终的结构化记录。按开始秒数无法唯一对应、只有中间重试或只有报错原文时答 `unknown`。单独的退出码或 HTTP 429 无法证明额度耗尽。

`agy` 没有结构化的停止记录。适配器读它 CLI 日志里结束本轮的那行报错（`$HOME/.gemini/antigravity-cli/log/cli-*.log`），错误码 `RESOURCE_EXHAUSTED (code 429)` 和 `Resets in <时长>` 两样齐全才答 `quota`，重置时间是报错时刻加时长。`agy` 也没有额度查询，到重置点后派工在原会话实试一次。

## 接入宿主适配器

沿用[协议 v1](host-wire.md)和[启动请求](launch.md)的工作目录、单行 JSON、版本与宿主名校验。两项能力各自声明。示例依次是 `metadata` 答复、`<program> quota` 请求和答复、`<program> stop-reason` 的两种请求和一份答复。

```json
{"version":1,"id":"demo","quota":true,"stop_reason":true}
{"version":1,"id":"demo","model":"auto/m1"}
{"version":1,"id":"demo","ok":true,"quota":{"state":"available","reset_at":null,"read_at":1798384700,"source":"direct","reason":"ok","windows":[],"complete":true}}
{"version":1,"id":"demo","session":"s1","turn":"t2"}
{"version":1,"id":"demo","session":"s1","start":1798384000}
{"version":1,"id":"demo","ok":true,"stop_reason":{"reason":"quota","reset_at":1798384600}}
```

`model` 是字符串或 `null`，`turn` 是字符串，`start` 是非负整数。Rust 适配器实现 `Host::can_quota` 和 `Host::quota`，或 `Host::can_stop_reason` 和 `Host::stop_reason`。类型见 [host-kit 的 quota 模块](../../../aigit-plus/aigit-agent/host-kit/src/quota.rs)。只传约定字段和固定代码，账号、凭据、地址与原始报错留在执行机。

缺少相应声明时命令仅查 `metadata`，显示“不支持”，退出码为 0。示例按两条命令的顺序排列。

```json
{"ok":true,"agent":"demo","supported":false,"state":"unknown","reset_at":null,"read_at":1798384100,"source":"none","reason":"unsupported","windows":[],"complete":false}
{"ok":true,"agent":"demo","supported":false,"state":"unknown","reason":"unknown","reset_at":null}
```

已声明但证据不足时返回成功并给 `unknown`，命令输出 `supported:true`。适配器拒绝请求时沿用 `ok:false`、`error` 和 `message`，写完答复后以 0 退出。命令保留错误码，给出通用提示。未登记、调用失败、答复不合法或明确拒绝时，命令以非零退出。
