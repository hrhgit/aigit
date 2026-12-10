# 事件总表

内核按全局递增序号 `seq` 记录全部 15 种事件。每条事件的外层格式统一为：

```json
{"seq": 3, "time": 1796558845, "kind": "opened", "change": "3c8a…", "data": {…}}
```

- `seq`（i64）：全局递增序号，交出前已落盘（`events_durable`）。
- `time`（i64）：Unix 秒时间戳。
- `kind`（string）：事件种类（见下表；以后可能新增，不认识的种类跳过）。
- `change`（string \| null）：所属改动号，与单个改动无关的事件为 `null`。
- `data`（object）：载荷。凡 `change` 非 `null` 且 `data` 未显式写 `who` 时，内核按 `data.version` 或该改动最新版自动补入三段名字 `who`（见 `../../core/names.md`）。

订阅、投递、重试与环境变量规则见 `../on-event.md`。

## 15 种事件

| `kind` | `change` | 什么时候发 | `data` 字段（不含自动补入的 `who`） |
|---|---|---|---|
| `opened` | 改动号 | 开始了一个新改动 | `name`（作者名）、`title`（标题）、`who` |
| `version` | 改动号 | 改动发了新的一版 | `version`（版本提交）、`seq`（第几版）、`base`（基线）、`tree`（版本树）、`who` |
| `conflict_found` | 改动号 | 改动与主干或另一改动冲突，或冲突文件列表变化 | 对主干：`with: null`、`paths`；对改动：`with`（对方改动号）、`paths`、`who`（本方）、`with_who`（对方） |
| `conflict_cleared` | 改动号 | 冲突消失或涉及的改动关闭 | 同上，`paths` 为 `[]` |
| `enqueued` | `land`/`revert` 为改动号；`rollback` 为 `null` | 条目新入队或原位换版 | `entry`、`kind`（`land`\|`revert`\|`rollback`）、`version`（退回为 `""`）；原位换版另带 `replaces`（旧版提交）；撤回另带 `reverts`（落地提交）；退回另带 `to`、`upto` |
| `candidate` | `land`/`revert` 为改动号；`rollback` 为 `null` | 做好新候选（含主干动后重做） | `entry`、`version`、`candidate`、`main` |
| `waiting` | 同上 | 有检查程序对排着的条目的候选或版本写了 `pending` 结论 | `entry`、`kind`、`version`、`message`、`by`（检查程序名，`hooks/pre-land` 为 `"pre-land"`）；可选 `paths`、`auto: true`、`infra: true`、`candidate`（已有候选时） |
| `landed` | 改动号 | 版本从不生效变为生效（含 `advance` `shared: true` 批量带入按主干先后发，及 `publish` 追认当前仍生效的先到落地；若先到落地已被撤回则不发） | `entry`（对应条目号，无本机队列记录时为 `null`）、`version`、`main`（新主干提交）、`who` |
| `reverted` | 改动号 | 版本从生效变为不生效（含别处撤回/退回经共有主干到达；同批内的自撤只抵消本批落地，不发）；改动在失去最后一条生效落地时重开（不限原 `close_reason`），仍有其他生效落地则不重开 | `entry`（对应撤回或退回条目号，外部撤回时为 `null`）、`landing`（与表记录一致的被撤回落地提交）、`version`、`main`（撤回提交）、`reopened`（bool，是否因此重开）、`who` |
| `rejected` | `land`/`revert` 为改动号；`rollback` 为 `null` | 条目被拒 | `entry`、`kind`、`version`、`reason`、`detail`（见下节） |
| `noop` | 同上 | 内容已在主干里或已被撤回 | `entry`、`kind`、`version`、`reason`（`"empty"`）、`detail`（`main`；撤回另带 `reverts`，退回另带 `to`） |
| `canceled` | 同上 | 条目被取消（`cancel`、`close` 取消排着的 `land` 条目，或 `pass` 发现更新版本顶替） | `entry`、`kind`、`version`、`reason`（`"canceled"`\|`"closed"`\|`"replaced"`）；有附加信息时（如 `reason: "replaced"`）附带 `detail`（`{"by","version"}` 或 `{"landed","version"}`） |
| `closed` | 改动号 | 改动关闭 | `reason`（关闭原因） |
| `main_advanced` | `null` | 主干变化 | `from`、`to`、`rewritten`（仅当新主干不是旧主干的后代时为 `true`；移到不在旧第一父提交线上的后代为 `false`）、`external`（本次推进新增的全部可达非落地提交数，含合并第二父侧支提交；有效撤回与退回提交不算；`rewritten` 为 `true` 时为 `null`） |
| `dir_connected` | `null` | `op: "connect"` 记下工作目录接上中心 | `dir`（工作目录绝对路径）、`branch`（分支短名，分离 HEAD 为 `null`）、`machine`（中心机器号）；传入 `dir_id` 时另带 `dir_id` |

## `rejected` 的 `reason` 与 `detail`

| `reason` | 什么时候 | `detail` 字段 |
|---|---|---|
| `conflict` | 合不上主干（或撤回/退回反合冲突） | `paths`、`main`、`message`；退回另带 `to` |
| `hook` | 检查程序说了 `fail`（含环境/协议故障） | `by`（`hooks/pre-land` 为 `"pre-land"`）、`message`；可选 `paths`、`auto: true`、`infra: true`、`kind`（故障种类）、`candidate` |
| `missing` | 所需版本、落地或退回边界不在中心或主干历史 | `message`、`infra: true`；撤回另带 `main`、`reverts`；退回另带 `main`、`to`、`upto` |
| `error` | 生成候选或移动主干引用时出错 | `message`、`code`（内核错误码）、`infra: true`；原错带附加数据时另含 `data` |

排队超时报警由 `aigit status` 现算（`queue_alarms`），`main` 分支偏离由命令行记在 `cli/state.db`，均不写入内核事件流。

说明：2026-12-10 放宽主干可达历史规则后，单机与直接 `fetch`/`update-ref` 路径有两处口径变化并保持一致：(1) 合并推进时 `main_advanced.external` 统计本次新增的全部可达非落地提交（含第二父侧支提交，不再仅计第一父合并提交本身）；(2) 直接把主干移到含旧主干于第二父一侧的合并提交按 `rewritten: false` 保留侧支落地、`verdict` 接收主干可达侧支提交、落地提交先到而版本后 `publish` 时按 `trunk_landings` 补记。
