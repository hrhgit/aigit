# 状态文件、清理、锁与 `status`

## 每目录两类文件与读记录

状态存在仓库数据目录 `<data>/agent/` 下，文件名按规范工作目录路径散列（`<hash>`）：

1. **`dirs/<hash>.json`**（格式号 `8`）：唯一的 `DirState` 类型，分 `session`、`repo`、`landing`、`inbox` 四组。`session.holds` 统一保存本目录与跨目录访客占位（每条唯一到期时间 `until`，后台占位按 `tool_id -> Confirmed | Provisional` 跟踪来源）。不另存派生警报列表（见 `delivery.md`）、不存 `DeferredNote` 或 `stale_since`。
2. **`dirs/<hash>.seen.json`**：只给 hook 用的大字段侧车（按 agent 记的 `seen`、`writers` 与 LRU 顺序），带 `session` 与单调代际 `session_gen`。`lock_light` 懒加载它，不碰 `seen`/`writers` 的 `BeforeTool`、`BeforeModel` 与无读写的 `AfterTool` 零侧车 I/O；`status` 不读它，`on-event` 按目录按需读取。
3. **`reads/<hash>.log`**：追加写的读路径记录（见 `README.md` 的“读过什么”），首行带 `#session <gen> <id>`。

**新会话/会话结束统一清零**：`Session::reset_session_generation` 同时推进 `session_gen`、清空 `seen`/`writers`/`agents`/`last_files`/`holds`/`agent_heads` 并标记侧车与读记录重置；`Session::clear_on_end` 同步清零 `wake_to`；写主状态前先同步更新或删除侧车与读记录（`sync_sidecars`），避免旧代际侧车或读记录串进新会话（含同会话号重启）。

容量上限：`seen`/`writers` 满 4096 按 LRU 淘汰；已说完且 `keep = true` 的话限 256 条（按最早 `said`/`since` 淘汰，未说完和支撑警报的话永不淘汰）；`agents` 限 512；`opened` 限 64。

## 一条读路径与损坏口径

hook、`on-event`、`status` 和清理统一走 `store::read` / `read_path` / `scan_all`，返回四种结果之一：

- **`Ok(Box<DirState>)`**：有效当前格式；
- **`Missing`**：文件不存在或并发被删，不算损坏；
- **`OldFormat { found }`**：合法 JSON 但格式号不是当前版本，不算损坏，`status` 不报警，下次 hook 自动重建；
- **`Corrupt { reason }`**（或非 `NotFound` 的磁盘读错误）：真正损坏。

不再维护手抄投影（`MetaFile`、`StatusFile`）。2026-12-09 WSL2 release 实测：30 目录各 20 条话下，单条读路径扫完整 `DirState` 的 `AIGIT_IN_PLUGIN_STATUS=1` 中位数由 28.75 ms 降到 14.72 ms（p90 15.68 ms），`aigit agent status --json` 56.81→45.74 ms，文字输出 47.69→42.76 ms；`bench/hookbench.py`（30 次中位）10 文件/0 话 `post_edit` 17.7→9.9 ms、`post_read` 2.2→1.4 ms，2000 文件/200 话 `post_edit` 34.2→18.0 ms、`post_read` 3.5→1.8 ms；单遍 `where_dir` 在 25 路径/25 子目录上中位数 8.2 ms（与 1 路径 10.2 ms 持平），无需再拆字段。

## 清理

`store::prune_missing` 在 `on-event` 和 `SessionStart` 时都执行（没装 `on-event` 也能清）：

- 对工作目录已经不存在的条目，无条件删除其全部文件：主状态文件（含旧格式与损坏文件）、侧车 `.seen.json`、读记录 `reads/<hash>.log`、锁文件 `.lock`、残留临时文件 `*.tmp`；
- 过渡兼容：顺手清理旧版占位机制遗留的 `*.hold`（集中在一处，待各仓库不再有 `*.hold` 时删除）；
- 活工作树受保护（通过 `<common>/worktrees/*/gitdir` 核对），超过 1 小时的残留 `*.tmp` 也一并清理；
- 已删除目录的未落地改动归内核 `aigit status` 管，本插件不为它保留状态，`aigit agent status` 省略该目录也不报 `session_ended`。

## 锁、断电与读写故障

- **锁**：全部目录锁与唤醒锁统一用 `aigit-plugin-kit::fsutil` 的文件锁（`try_lock_exclusive_checked_within` 等，进程退出自动释放），删掉了旧的 `fsutil::lock_file` 副本。
- **原子写**：经 `fsutil::write_private_atomic` 写唯一临时文件再改名换上。hook 不等落盘；`tell`、`on-event` 返回前落盘。
- **读写错误不吞**：主文件与侧车的非 `NotFound` 磁盘错误（含首次主 agent 中途接入 `is_attach` 时的 `ensure_seen_loaded`）一律向上报错，不拿空白状态覆盖活文件；主文件或侧车 JSON 损坏/旧格式才重建并置 `recovered = true`。

## 配置

全部存在 git 配置 `aigit-agent.*`，经一次 `git config --includes --show-origin --null --list` 读取，结果缓存在 `<data>/agent/config-cache.json`（按来源/候选/`include` 配置文件与 `git` 程序的路径、大小、修改时间及 inode 校验）。每个进程按仓库只读一次，热路径只 `stat` 这几个文件、零 `git config` 子进程；均有默认值：

| 配置项 | 默认值 | 说明 |
|---|---|---|
| `aigit-agent.check` | 空 | 补充的验证命令前缀（可多条或多行） |
| `aigit-agent.turnEndWait` | 20 秒 | 回合结束等落地结果上限（仅收非负整数秒，给小数读配置报错，上限 600） |
| `aigit-agent.confirmWait` | 10 秒 | 前提落后时等说话插件确认上限（上限 600） |
| `aigit-agent.checkWait` | 1800 秒 | 插件声明 `--checking` 时的等待上限（上限 86400） |
| `aigit-agent.alarmAfter` | 1800 秒 | 未送待办或空闲未落地触发警报的静默时长 |
| `aigit-agent.wake` | `true` | 空闲时是否从外面叫醒（见 `wake.md`） |
| `aigit-agent.backgroundHold` | 7200 秒 | 后台任务挡住主干并入上限（上限 86400，`0` 表示放掉已有后台占位、不再占） |
| `aigit-agent.foregroundHold` | 600 秒 | 前台 shell/多文件工具占位上限（上限 7200，`0` 表示放掉已有前台占位、关闭） |
| `aigit-agent.idleSteps` | 已弃用 | 保留容忍不报错，不再使用 |

## `aigit agent status`、`install`、`uninstall`

- `aigit agent status` 只读各目录状态文件，不逐目录起 `aigit status` 刷新；在 `AIGIT_IN_PLUGIN_STATUS=1` 下跳过 `read`/`wrote` 计算，仅在存在待核对的结束/空闲/休眠 `caught-up` 或环境故障记录的目录时调一次 `aigit dirs --status --json`。
- `--json` 顶层输出 `ok`、`installed`、`dirs`、`alarms`（当前目录优先，目录警报带 `dir` 并在顶层 `text` 前冠以 `目录 <名>：`，另含仓库级 `corrupt_state`）、`held`（当前目录优先）。文字输出同时显示各目录行和顶层仓库级警报（如损坏状态文件计数）。
- `--path <路径>` 只列读过或改过这些路径的目录；`--help`/`-h` 仅打印用法。
- `install` / `uninstall` 经 `aigit plugin add|remove agent --on-event --status` 登记或撤销，支持 `--json`。
