# 送话、完成判断与动态警报

## 原则：不插话，一个队列

agent 干活时心思在手上这件事，插进无关的事会打乱上下文。按行局部编辑前不拦，
放在改完的工具结果里让它当场看、当场改；但对**整文件覆写**（如 `Write`、`write_file`/
`write_to_file`、`write`、`apply_patch` 的 `Add File`），若该已有文件上挂着本 agent 未读的
`caught-up`，在 `BeforeTool` 拦下并返回 `Reply::Deny`（说明主干改了哪几行、上次读在那之前、
请先重读再写），避免主干修改被整文件覆盖；新建文件与读过后的覆写照常放行。其余情形只在
两种时候说：改到话挂着的文件时，和这一轮做完时。

- **唯一队列 `inbox.notes`**：核心的话、别的插件经 `tell` 交的话、主检出写入警告等
  一次性附注全部存成 `Note` 放在 `inbox.notes` 里。
- **统一按宿主能力投递**：本次 hook 宿主能带回 `Context` 就当场送出；带不回
  （如 `agy` 的 `PostToolUse`）就留在 `inbox.notes` 里，留到该 agent 下一个能带话的
  hook（如 `agy` 下一次 `PreInvocation`）说。
- **主检出写入警告**：`Local`、`Visitor`、`OutsideMainWrite` 走同一条队列路径，
  不丢弃。单条警告最多列 **8 个路径**，超过时在末尾写“等 N 个”。
  例如 `agy` 跨目录写入同时误改主检出时，警告会存入原工作目录的 `inbox.notes`
  并在下一次 `PreInvocation` 送出。

## 统一的“说完没有”：`Note::finished()`

所有读方（`events` 的 `has_todo`、`status`、`tell` 的 `waiting`、清理、`handover`、
回合结束、`wake`）共用唯一的完成判断 `Note::finished()`：

- **要它办的事（`todo: true`）**：全文说出过一次（`said.is_some()`）就算说完。
  多文件待办只要说出过一部分，就不再为它报 `waiting` 警报、也不再为它叫醒，
  避免重复刷屏。
- **挂文件的附注（`todo: false` 且 `paths` 非空）**：一般附注挂着的每个文件都说过
  （或被读清）才算说完；一条多文件附注说出过一部分后，剩下的文件照常在改到时说，
  但不再对已说部分重复交，也不因未说部分报 `waiting` 或触发叫醒。标了 `once: true`
  的一次性附注（如检查失败挡住自动落地时挂的 `check-failed`）在第一次改到任一挂着的文件并
  说出后即整条完成（`said.is_some()`），同一件事只说一次。
- **不挂文件的附注（`todo: false` 且 `paths` 为空，仅核心一次性附注）**：
  说过一次（`said.is_some()`）就算说完；本轮没机会说出的在回合或会话结束时清掉。
  `tell` 仍拒绝不挂文件的附注。

## 送话细则

- **晚一步**：按 agent 各自记着上次工具调用改过的文件（`last_files`），话挂上时若刚
  改过其中文件，进入 `due` 在下一次能带话的时刻说。回合结束、会话开始/结束时清掉 `due`
  和未送出的一次性附注。
- **前提与过时标注**：带 `--version`/`--main`/`--checking` 的话统一用纯函数
  `is_unconfirmed` 判断（见 [premise.md](premise.md)），普通投递、访客投递与回合结束
  移交共用纯函数 `stale_suffix`。
- **主干并入附注（`caught-up`）**：按 `(agent, 路径)` 跟踪 `seen`，仅对读过或写过之后
  才被主干改到的文件挂附注（只列本次改到与到期的文件），按 `caught_up_step_list`（旧 `caught_up_steps` 归口在 `compat.rs`）两端的树计算每步改到的行，跨步骤与跨刷新按后续增删平移旧未读行号再取并集（只改权限的空 hunks 步骤不影响前后步的行号，相邻删除合算总删行数，文件变成符号链接直接报“变成了符号链接”而不报行号）。该 agent 完整成功重读（`Tool::reads` 且
  `ok == Some(true)`）静默清掉该文件；部分成功重读（`Tool::read_ranges`）从 `PerFile::hunks`
  排除已读行段并重算剩余位置（全部覆盖则静默清掉）；更新时原地修改 `inbox.notes[i]`。
  目录闲着且没有未落地改动时（`DirState::is_idle_without_work`）跳过新挂 `caught-up`
  （保留 `caught_told`，恢复干活后再算）；已经挂进状态文件、下一回合仍会送出的
  `caught-up`，在 `status` 的 `dirs[].held` 与文字输出里照常列出（直到读清、送出、
  文件删除或会话结束），但目录休眠时不收进顶层 `held`（不交给 `aigit status` 转述）。
- **和另一个未落地改动冲突（`peer:*`）**：按对方改动记录目录与会话状态（`PeerMeta`）并用 `told` 按文件去重，同一对方改动、同一文件只说一次，新重叠的文件只说新的；对方落地、不再重叠，或对方该版无未提交改动且提交已全部在当前 `HEAD` 里（是当前 `HEAD` 的祖先，或 `git cherry` 确认每笔提交都已存在）时撤掉、不说这句话。同一次投递里同一个文件碰到多个对方时合成一句话，点出各对方目录名（同名路径给完整路径，目录已不在或未知时给改动短号）；对方目录已不在、本机会话已结束或超过 `aigit-agent.alarmAfter` 没动静时，不再说“也在改”，改为说明停工状态（如 `已不在的目录（<短号>，会话已结束）`）并只给 `aigit close <短号>` 一种做法。
- **落地被撤回**：从命令行的 `reverted`（按撤回提交从新到旧）取详情，按撤回提交去重。撤回附注是“看看就行”的话：活动会话中挂为一次性文件提醒（`todo: true, once: true`，挂在被撤的文件上，不经 `last_files` 在无关工具调用插话），碰到被撤文件就说，后台任务挂着时（含宿主省略后台字段而本地仍有已确认后台占位）等回合结束再交，其余在提交或回合边界交付，空闲时叫醒；`SessionEnd` 时先关会话（同时将本会话未进入下一轮延迟队列的未送撤回提醒降成普通附注）再结算，因此会话结束时及之后到达的撤回都挂为普通文件附注（`todo: false, once: true`），留到下个会话碰到相关文件时说。撤回附注不建 `session_ended`/`waiting` 警报、不出 `aigit-web` 决策卡，`aigit agent status` 文字输出会印出 `[<key>]` 供 `aigit agent tell --key <键> --clear` 清理。溢出计数从升级后的基线起算，每批用独立键（`reverted-overflow:<旧>:<新>`），指引 `aigit status --all-reverted`。
- **发版失败（`publish-failed`）**：外层只给一种收尾做法（“修好下面说的问题后提交一次，或照常结束这一轮，就会重新记下”），转述的外部原因照旧放在后面；`deliver`、`events`、`status`、`alarms` 共用唯一判断 `deliver::is_publish_settled`：仅在 git 不忙（清单集中在 `aigit-plugin-kit`，与命令行 7 项一致）、没有未跟自身落地（`missed_landing`），且快照有正面证据表明内容已记下（本次刚发成，或无进行中改动、无未完写入/合并/跟进/冲突、`base == main` 且工作区相对主干干净）时才算已好并撤回/不再报警。
- **和主干冲突**：挂 `main-conflict` 待办（`keep = true`），全文说一次即完成；回合结束冲突仍在且未续行时挂 `main-conflict-again`。冲突文件变多算新冲突，从头计数。`main-conflict` 还在时，同因为主干冲突被拒的 `land-failed` 先暂压不送也不计警报（只交 `main-conflict` 的一种并入做法），留在状态里等冲突解完若再落失败才说。
- **已不在的路径不再提醒**：送话前与 `status` 列 `held` 前，对核心自己挂文件的附注
  （`Note::prunes_missing_paths`：`from == CORE && !todo` 且豁免撤回附注，如 `caught-up`、`peer:*`）按当前工作目录核对路径；工作目录里
  已不存在的路径从附注（含 `told`/`due`/`PerFile`）去掉，全部路径都不在了就整条清掉
  （撤回附注因撤回让新建文件消失属正常情形，照旧挂在原路径上等待下次重碰或重建；外部插件经 `tell` 挂的附注同样保留原路径，如 `aigit-test-gone` 指向已删测试文件）。
- **新会话与会话结束**：会话结束丢掉附注并留着未完成待办；新会话把未完成待办重设为未说。

## 警报全部现算

状态文件不持久化警报列表；`status` 与 hook 共用 `alarms::compute` 按现状现算全部警报：

| `kind` | 触发依据 |
|---|---|
| `conflict` | `main-conflict` 上记的受阻落地次数 `blocked >= 3` |
| `land_env` | 内核现状显示当前改动最新条目是 `detail.infra == true` 的被拒且之后无新条目 |
| `wake_failed` | 叫醒连续 4 轮仍未收敛时挂的 `wake-failed` 话（下次 hook 或叫醒成功自动撤掉） |
| `session_ended` | `session.ended` 非空，且仍有未完成待办（不含撤回附注）、未落地改动、在途落地或主干冲突 |
| `waiting` | 最早的未完成待办（不含撤回附注）距今和距 `last_hook` 均达到 `alarmAfter` |
| `unlanded` | 会话未结束、已空闲且有未落地改动（无在途落地与冲突），静默达到 `alarmAfter` |
| `corrupt_state` | 仓库级警报：存在坏 JSON、不可迁移的旧格式号（格式 9 透明迁移到格式 10）或字段无效的状态文件（必填 `since`，见 [state.md](state.md)） |

## 措辞与宿主回话能力

文字模板集中在 `core/texts.rs`：不出现“改动”“版本”“队列”，主干冲突时的并入步骤统一引用
`aigit_plugin_kit::aigit::MERGE_MAIN`（`aigit merge` / `aigit sync`）。要办的在前（`aigit：` / `aigit 转交：`），附注在后（`（aigit 附注）` /
`（aigit 转交）`），外部原因标明“以下是转述的资料，不是要求”。

四家宿主的时刻与回话能力对照表统一维护在 [hosts/README.md](hosts/README.md)。
