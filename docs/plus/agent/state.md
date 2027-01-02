# 状态文件、清理、锁与 `status`

当前写入者保存在会话侧车中。跨会话文件写入历史独立存放在 [who 分片](who.md)，按需读取。文件来源随会话更新，明确指定收件人的待办继续按原地址结算。

## 每目录两类文件与 `looklog`

状态存在仓库数据目录 `<data>/agent/` 下，文件名按规范工作目录路径散列（`<hash>`）：

1. **`dirs/<hash>.json`**（仅接受当前格式号 `13`，不做旧格式迁移）：唯一的 `DirState` 类型，分 `session`、`repo`、
   `landing`、`inbox` 四组。`session.holds` 统一保存本目录与访客占位（每条唯一到期时间
   `until`，后台来源记 `tool_id -> Pending | Confirmed`）；`inbox.notes` 存全部待说的话。
   不持久化警报列表或 `stale_since`。
2. **`dirs/<hash>.seen.json`**：只给 hook 用的侧车（按 agent 记的 `seen`、`writers`
   与 LRU 顺序），带 `session` 与单调代际 `session_gen`。`lock_light` 懒加载它，
   不碰 `seen`/`writers` 的 hook 零侧车 I/O；`status` 不读它，`on-event` 按需读。
3. **`reads/<hash>.log`（`looklog`）**：追加写的局部读/搜索记录（见 [hooks.md](hooks.md)），
   首行 `#session <gen> <id>`。

每个主会话有独立的宿主、会话号、代际、活动时间、空闲状态、开场提醒和叫醒地址。`session` 展开当前选中的一条，`peers` 保存其余同样的条目。切换选中记录时保留所有条目。`slot` 标识主会话，主会话和子任务共用的表用它区分同名参与者。`writing` 按参与者记录本轮写入的到期时间。

侧车和读日志由目录代际校验。读日志按会话及代际区分，状态查询汇总活跃记录。关闭单个会话只结束自己的回执、阅读和占位，最后一个关闭时统一清理目录记录并推进 `session_gen`。`dirs[].sessions` 列出各主会话，原有的单值字段展示选中记录。

`landing.check_failed`
（按检查范围记失败集合，复杂参数与执行环境只留指纹）与 `check_failed_landed` 属于目录当前未落地改动的持久状态，换会话不清零，
在全部失败范围通过、后续落地、改动关闭或回到与主干一致时清零。按撤回提交在 `inbox.reverted_seen` 去重并记录 `inbox.reverted_total`，只有读到撤回列表才更新。首次建状态或损坏重建时，先在锁外读列表，再拿锁核对并记为起点。`SessionEnd` 清除开场提醒标记，同一会话恢复时也会交付待办。

`landing.local_starts` 按工具记本地检查开始时的回执编号，和 `check_starts` 一起在最后一个会话结束、关闭改动或单会话确认空闲时清除。工作目录的上次实际执行结果保存在 git 私有目录下的 `aigit-test-local.json`。`landing.exec_starts` 同样对应 `aigit-test-exec.json`，里面是[缩小范围](../test-narrow.md)后实际跑的命令。

容量上限：`seen`/`writers` 满 4096 按 LRU 淘汰；已说完且 `keep = true` 的 `Note`
限 256 条（未说完和支撑警报的条目另外保留）；`agents` 限 512；`opened` 限 64。

### 还没收到回执的落地请求

每个目录至多有一条 `landing.pending`，跟随改动跨 hook 和进程保存。目录路径沿用顶层 `dir`，
请求记下能查到的目录号 `dir_id`、完整 `change`、目标 `version`、发送时的 `latest`、
`message` 和 `files`（空值表示省略该参数）。`previous` 是发送前的条目号和版本，
`previous_landing` 是当时最近一次仍生效的落地提交。另记是否由提交触发、最近诊断、
核实失败原因和边界是否已报告。确认、失效或被新意图取代时清掉，见[重试条件](landing.md)。
没有队列条目的明确拒绝用 `landing.request_error` 留下改动、版本、错误码和原因。

这两个字段缺省为空，空时省略。旧程序读取后再保存
会丢掉它不认识的字段，退回前应先核实未决请求。

## 恢复会话处理

`unsupported_format` 警报的 `dirs` 列出状态格式不受支持的目录。`AfterTool` 和 `TurnEnd` 打不开目录状态时，会先尝试记当前目录的一版。版本带本次事件能确认的身份。随后 hook 返回原来的状态错误，保留旧状态和配套文件。

显式运行 `aigit setup --repair` 时，`aigit agent install --repair` 持各目录原有的锁复核格式，把主状态与配套文件移入 `agent/incompatible/`。下次事件会建立新状态。旧会话的提醒随原文件保留。

## 一条读路径、格式校验与损坏重建

hook、`on-event`、`status` 和清理统一走 `store::read` / `read_path` / `scan_all`，
返回四种结果：

- **`Ok(Box<DirState>)`**：当前格式有效状态；
- **`Missing`**：文件不存在或并发被删，不算损坏；
- **`UnsupportedFormat`** 表示有效 JSON 的 `format` 缺失、无效或与当前格式号不同。`lock` 和 `lock_light` 明确报错，保全 `<hash>.json`、侧车 `.seen.json` 与 `reads/<hash>.log`。`prune_missing` 同样保全这些文件。`aigit agent status` 上报带 `since` 的仓库级 `unsupported_format` 警报。
- **`Corrupt`** 表示 JSON 不可解析或截断，或已确认是当前格式但字段无效、缺少 `dir`、目录不匹配。非 `NotFound` 的磁盘读错误直接向上报错。

**`corrupt_state` 警报与自动重建**：
- 存在损坏文件时，`aigit agent status` 在 `--json` 与文字输出里都报仓库级
  `corrupt_state` 警报（必填 `since`，取最早损坏文件修改时间）。
- 下一次任意 hook（含 `SessionStart`）或 `on-event` 运行时，损坏文件会在调试日志（stderr）记一句后
  被自动重建或清理（活工作目录的损坏状态直接移走重建、已删目录的损坏状态连同侧车一并清理），
  确保警报在下次触发后真正消失，不会长期滞留。

## 清理

`store::prune_missing` 在 `on-event` 和 `SessionStart` 时都执行（未装 `on-event` 也能清）：

- 对工作目录已不存在的当前格式或损坏条目，删除其主状态、侧车 `.seen.json`、`looklog`、
  锁文件 `.lock` 与残留 `*.tmp`；
- 格式号不受支持的状态文件（`UnsupportedFormat`）一律保留，连同其侧车、读日志与锁文件都不删除；
- 活工作目录通过 `<common>/worktrees/*/gitdir` 核对保护，超过 1 小时的残留 `*.tmp` 一并清理；
- 已删目录的未落地改动归内核 `aigit status` 管，本插件省略该目录也不报 `session_ended`。

## 锁、断电与读写故障

- **锁**：目录锁与叫醒锁统一用 `aigit-plugin-kit::fsutil::FileLock`（进程退出自动释放）。
- **原子写**：经 `fsutil::write_private_atomic` 写唯一临时文件再改名换上。
  普通 hook、新落地意图发送前与收尾均采用非 fsync 原子改名（`Locked::save(false)`），`tell`、`on-event` 返回前落盘。
  优先从快照或 `<gitdir>/aigit-dir-id` 取目录号直接入队，跳过常规 `changes` 探测；仅在缺目录号或需要核实未确认请求时查询 `changes`。
  直接落成的轮末主文件共写两次（发送前、收尾），需要放锁等待的多一次放锁前保存。
- **读写错误与格式不匹配不吞**：主文件与侧车的非 `NotFound` 磁盘错误一律向上报错，不支持的格式号明确报错并保留原文件与配套侧车，绝不拿空白状态覆盖；
  仅当前格式的 JSON 损坏或截断时重建并置 `recovered = true`。

## 配置

全部存在 git 配置 `aigit-agent.*`，经一次 `git config --includes --show-origin --null --list`
读取并缓存到 `<data>/agent/config-cache.json`（按配置文件与 `git` 的路径、大小、mtime
及 inode 校验，热路径零 `git config` 子进程）。所有配置均有默认值：

| 配置项 | 默认值 | 说明 |
|---|---|---|
| `aigit-agent.check` | 空 | 补充的验证命令前缀（可多条或多行） |
| `aigit-agent.turnEndWait` | 4 秒 | 回合结束等落地上限（仅收非负整数秒，给小数报错，上限 600） |
| `aigit-agent.confirmWait` | 10 秒 | 前提落后时等确认上限（上限 600） |
| `aigit-agent.checkWait` | 1800 秒 | `--checking` 等待上限（上限 86400） |
| `aigit-agent.alarmAfter` | 1800 秒 | 未送待办或空闲未落地报警的静默时长 |
| `aigit-agent.wake` | `true` | 空闲时是否从外面叫醒（见 [wake.md](wake.md)） |
| `aigit-agent.backgroundHold` | 7200 秒 | 后台占位上限（上限 86400，`0` 表示立即放掉并不再占） |
| `aigit-agent.foregroundHold` | 600 秒 | 前台占位上限（上限 7200，`0` 表示立即放掉并关闭） |

## `aigit agent status`、`install`、`uninstall`

- `status` 读取本机状态。对于仍挂着 `publish-failed` 的目录，读取时核对发布是否已恢复，人手修好且无事件时也能过滤已解决的警报。沉默时长按开始查询的时间（`read_at`）计算。
- `aigit agent status --summary --json` 给网页等频繁查询方提供会话状态、待办和警报。每个目录的 `read`、`wrote` 及对应错误字段为 `null`，只在有待核对的目录时批量查询一次 `aigit dirs --status --json`。`aigit status` 通过已登记的插件状态入口取得同样的摘要。
- `aigit agent status --live --json` 只读本机已登记且目录仍存在的当前会话，跳过已结束、缺少宿主或会话号的记录。顶层输出 `ok`、`live: true`、`dirs`，各条包含 `dir`、`agent`、`session`、`idle`。`idle` 为 `null` 表示忙碌，否则给出空闲起始时间戳。
- 完整状态和摘要的 `--json` 顶层输出 `ok`、`installed`、`dirs`、`alarms`、`held`（当前目录优先）。
  - JSON 字段 **`"held"`** 表示还没交出去的话（代码里叫 `undelivered`，与内核目录占锁
    `hold` 区分；字段名保持 `"held"` 不改）；列 `held` 前按对应工作目录核对非撤回的核心附注路径（`Note::prunes_missing_paths`），
    工作目录里已不存在的路径去掉，路径全没了的核心附注整条省略；文字输出在每条话前印出 `[<key>]` 供 `tell --clear` 使用。`dirs[].held`（及文字
    输出里的“N 条话没送”）如实列出状态文件里全部待送的话；顶层 `held`（供 `aigit status`
    转述）只收还有人会来听的话，跳过休眠目录（会话已结束或 `is_idle_without_work`，其中有开着的任务占位 `hold::has_open_task` 不算闲着）里的
    `caught-up` 附注，其余待办与 `tell` 附注照旧收入。每条话带 `sent`：回复已在途、还没等到写出回执时为 `true`
    （见 [delivery.md](delivery.md) 的“宿主的写出回执”）。
  - 每目录新增 **`"rejected"`** 字段（`{entry, version, reason, infra}` 或 `null`），
    直接展示最新版本的当前被拒（含尚未到边界挂入 `held` 的中途被拒）；文字模式同样输出。
  - `dirs[].unconfirmed` 给出 `{change, version, message, files, reason}`，
    `dirs[].request_error` 给出 `{change, version, code, reason}`。没有对应问题时为 `null`。
    文字模式显示版本和原因。这两项复用 `dirs --status` 批量现状过滤已解决的记录，
    查询不会补发请求。传输故障不进入 `held`。
  - 目录警报带 `dir`，插件只给 `text` 正文，`aigit status` 在本目录优先展示，其他目录警报收成一行，`--all` 展开；仓库级 `unsupported_format` 与 `corrupt_state` 警报不带 `dir`，文字模式同样输出。
  - 每目录 `idle` 输出空闲起始时间戳 `since`，`idle_confirmed` 表示宿主已确认该回合结束（`IdleState::Idle { since, confirmed }`）。
- `--path <路径>` 只列读过或改过这些路径的目录。`--path`、`--live` 和 `--summary` 三者互斥。`--help`/`-h` 仅打印用法。
- `install` / `uninstall`、`--help` 与提示文字共用单一清单常量 `REGISTER_POINTS`
  （`Point::OnEvent`、`Point::Status`，对应 `aigit.onEvent` 和 `aigit.status`），经
  `aigit plugin add|remove agent --on-event --events <9 种事件> --status` 登记或撤销
  （事件清单单一来源为 `events::SUBSCRIBED_EVENTS`，重跑 `install` 可为旧配置补齐
  `aigit.agent.events`）。
