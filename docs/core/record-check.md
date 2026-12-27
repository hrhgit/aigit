# 核对工作目录有没有漏记

`aigit status` 比较当前目录的文件与已记内容。有开着的改动时，比中心仍记得的本目录版本。没有开着的改动时，比本目录的基线树。中心丢了本地记下的那版时，报 `version_missing`。

核对沿用发布的取样和忽略规则。Git 把文件取样到临时索引。核对直接比较这个索引与已记树。核对不安装 `aigit-index`，不更新信任记录，也不恢复中断的写盘。子模块及无法表示的变动路径会报告原因。暂存区有未解冲突或设了可能跳过文件的标志时，也会报告原因。

## 状态

`status --json` 的 `record.state` 有三种值。

- `clean` 表示取样与已记内容一致。
- `gap` 表示有差异。`count` 是总数，`files` 最多列 100 个相对路径。余下的用 `truncated` 标出。
- `unknown` 表示未能核对。`reason` 是稳定的英文码，`message` 给中文说明。常见原因有 `unfinished_write`、`merging`、`unresolved`、`git_busy`、`command_busy`、`unsupported_path` 和 `sample_failed`。

裸中心的 `record` 为 `null`。目录的 `record.since` 取自版本仍相符的后台观察。还没有这份观察时为 `null`。目录级状态命令出错时，JSON 保留原来的错误码，并提供 `record.state = unknown`。

`record_dirs` 列出其他目录最近一次为 `gap` 或 `unknown` 的观察，包含目录路径、`checked` 核对时间和 `since` 起点时间。时间是 Unix 秒。持续到期的观察置 `alarm`。文字给一行概况。目录删除后的行在后台下次检查时清掉。

插件可用 `aigit status --json --record-only` 读取核对字段。这个入口跳过分支对齐、队列处理、脱离改动清理和插件调用。

## 到期补记

`aigit.recordAfter` 同时用于核对间隔和补记等待，单位是秒，默认 600。无效值使用默认值。已接入目录的观察存在 `cli/state.db`。第一次启动或库丢失后，队列登记现有目录。以后按到期索引查找。无到期任务时，核对阶段无需遍历目录。

命令收尾发现到期任务会唤醒 `aigit queue run`。核对排在队列检查和自动跟随后面，最多四个目录并行。目录锁忙时记下原因，等下一次核对。

连续两次看见差异、版本相同、等待期已满时，锁内用刚核对的取样调用发布。版本前进会重计时。未知后的首次差异观察也重计时。补记可在有 `aigit-hold` 时进行。

补记写一版，标签是 `recorded-by=backfill`，agent 身份为空。之后正常发布的版本不继承这个标签。补记阶段不写工作文件，也不并入或排队落地。`status` 的核对只读。后台队列仍可由命令收尾唤醒。
