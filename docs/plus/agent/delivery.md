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
- **主检出写入警告**归原工作目录的活跃会话所有。跨目录写入时，先释放被访目录的锁，再核对来源目录的
  活跃会话号、宿主和协议版本绑定。匹配时只在来源目录排队：`dsh` 等支持当场带回的宿主直接随本次
  回复送出并在单锁内结算，`agy` 的 `PostToolUse` 带不回时留到 `PreInvocation` 交付。原会话或回合
  结束后不再保留这条一次性附注。找不到可核实的来源时只尝试当场提示，不写入其他会话。
  单条警告最多列 **8 个路径**，超过时在末尾写“等 N 个”。

- **模块与角色入口**。消息、前提和写出回执都在 `core/delivery/`，外部适配器和回放共用
  `delivery::receipt::decide_bound`，无延迟查询时传 `NoResolvers`。底座内部按时机使用
  `delivery::hook`、`delivery::turn`、`delivery::wake`、`delivery::refresh` 四个入口。
  可投递与在途判断（含 `session_gen` 与指纹）、受众判断、路径匹配、待办挑选、前提核对和结算
  （本地直投、同伴合并、回执确认共用 `Note::apply_delivered`）集中在 `delivery/` 内部，不向
  外部暴露 `mark_said` 或中间快照/租约内部字段。

## 统一的“说完没有”：`Note::finished()`

所有读方（`events` 的 `has_todo`、`status`、`tell` 的 `waiting`、清理、回合移交（`delivery::turn`）、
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
- **前提与过时标注**：带 `--version`/`--main`/`--checking` 的话统一用 `PremiseCheck` 与纯函数
  `is_unconfirmed` 判断（见 [premise.md](premise.md)），普通投递、边界/`due_next_turn` 待办、
  访客投递、回合结束移交与叫醒共用 `check_premise`（惰性加载等待配置、未确认时暂缓、到期附过时
  标注）。前提发生变更时立即清掉旧指纹对应的在途回执与叫醒租约；同前提重确认保留原在途状态。
- **主干并入附注（`caught-up`）**：按 `(agent, 路径)` 跟踪 `seen`，仅对读过或写过之后
  才被主干改到的文件挂附注（只列本次改到与到期的文件），按 `caught_up_step_list` 两端的树计算每步改到的行，跨步骤与跨刷新按后续增删平移旧未读行号再取并集（只改权限的空 hunks 步骤不影响前后步的行号，相邻删除合算总删行数，文件变成符号链接直接报“变成了符号链接”而不报行号）。该 agent 完整成功重读（`Tool::reads` 且
  `ok == Some(true)`）静默清掉该文件；部分成功重读（`Tool::read_ranges`）从 `PerFile::hunks`
  排除已读行段并重算剩余位置（全部覆盖则静默清掉）；更新时原地修改 `inbox.notes[i]`。
  目录闲着且没有未落地改动时（`DirState::is_idle_without_work`）跳过新挂 `caught-up`
  （保留 `caught_told`，恢复干活后再算）；已经挂进状态文件、下一回合仍会送出的
  `caught-up`，在 `status` 的 `dirs[].held` 与文字输出里照常列出（直到读清、送出、
  文件删除或会话结束），但目录休眠时不收进顶层 `held`（不交给 `aigit status` 转述）。
- **和另一个未落地改动冲突（`peer:*`）**：按对方改动记录目录与会话状态（`PeerMeta`）并用 `told` 按文件去重，同一对方改动、同一文件只说一次，新重叠的文件只说新的；对方落地、不再重叠，或对方该版无未提交改动且提交已全部在当前 `HEAD` 里（是当前 `HEAD` 的祖先，或 `git cherry` 确认每笔提交都已存在）时撤掉、不说这句话。同一次投递里同一个文件碰到多个对方时合成一句话，点出各对方目录名（同名路径给完整路径，目录已不在或未知时给改动短号）；对方目录已不在、本机会话已结束或超过 `aigit-agent.alarmAfter` 没动静时，不再说“也在改”，改为说明停工状态（如 `已不在的目录（<短号>，会话已结束）`）并只给 `aigit close <短号>` 一种做法。
- **落地被撤回**：从命令行的 `reverted`（按撤回提交从新到旧）取详情，按撤回提交去重。撤回附注是“看看就行”的话：活动会话中挂为一次性文件提醒（`todo: true, once: true`，挂在被撤的文件上，不经 `last_files` 在无关工具调用插话），碰到被撤文件就说，后台任务挂着时（含宿主省略后台字段而本地仍有已确认后台占位）等回合结束再交，其余在提交或回合边界交付，空闲时叫醒；`SessionEnd` 时先关会话（同时将本会话未进入下一轮延迟队列的未送撤回提醒降成普通附注）再结算，因此会话结束时及之后到达的撤回都挂为普通文件附注（`todo: false, once: true`），留到下个会话碰到相关文件时说。撤回附注不建 `session_ended`/`waiting` 警报、不出 `aigit-web` 决策卡，`aigit agent status` 文字输出会印出 `[<key>]` 供 `aigit agent tell --key <键> --clear` 清理。溢出计数从升级后的基线起算，每批用独立键（`reverted-overflow:<旧>:<新>`），指引 `aigit status --all-reverted`。
- **发版失败（`publish-failed`）**：外层只给一种收尾做法（“修好下面说的问题后提交一次，或照常结束这一轮，就会重新记下”），转述的外部原因照旧放在后面；`delivery::refresh`、`delivery::wake`、`events`、`status`、`alarms` 共用唯一判断 `delivery::refresh::is_publish_settled`（经 `probe_dir_publish_settled`、`is_stale_publish_failed`、`maybe_withdraw_publish_failed` 窄入口暴露）：仅在 git 不忙（清单集中在 `aigit-plugin-kit`，与命令行 7 项一致）、没有未跟自身落地（`missed_landing`），且快照有正面证据表明内容已记下（本次刚发成，或无进行中改动、无未完写入/合并/跟进/冲突、`base == main` 且工作区相对主干干净）时才算已好并撤回/不再报警。
- **和主干冲突**：挂 `main-conflict` 待办，全文说一次即完成；回合结束冲突仍在且未续行时挂 `main-conflict-again`。冲突文件变多算新冲突，从头计数。`main-conflict` 还在时，同因为主干冲突被拒的 `land-failed` 暂时不送、不列进 `status` 的 `held`，也不计警报。只交 `main-conflict` 的一种并入做法。确认主干冲突清零后撤掉旧拒绝，后续落地若再失败就按新结果交话。
- **已不在的路径不再提醒**：送话前与 `status` 列 `held` 前，对核心自己挂文件的附注
  （`Note::prunes_missing_paths`：`from == CORE && !todo` 且豁免撤回附注，如 `caught-up`、`peer:*`）按当前工作目录核对路径；工作目录里
  已不存在的路径从附注（含 `told`/`due`/`PerFile`）去掉，全部路径都不在了就整条清掉
  （撤回附注因撤回让新建文件消失属正常情形，照旧挂在原路径上等待下次重碰或重建；外部插件经 `tell` 挂的附注同样保留原路径，如 `aigit-test-gone` 指向已删测试文件）。
- **新会话与会话结束**：会话结束丢掉附注并留着未完成待办；新会话把未完成待办重设为未说。

## 宿主的写出回执

所有宿主都经过 `core::delivery::receipt::decide_bound`。适配器写完原生回复并刷新标准输出后，
经同一条双向管道确认。渲染成空操作、写出失败或管道断开时，原来的话仍可重送。
即使宿主要求空操作也输出一段 JSON，这段输出也不能结算待办。

- **先落盘，后交话**：这次 hook 做的记版本、占位、请求落地和会话记录，在返回回话前照常存好，
  之后不论回执来不来都不撤；确认只结算话，不再调 `decide`，不再发布或入队。
- **带待办才有回执**：仅当回话里带了需要 agent 动手的**待办**（`todo: true`，含挂文件待办、边界待办与
  回合结束的 `Continue`）才返回 `Receipt`（`ack: true`）；普通信息附注（`caught-up`、`peer:*`、非 `--todo`
  的 `tell` 附注、一次性主检出警告）与开场提醒在单次目录锁内直接结算（`ack: false`），省去二次加锁与管道往返。
- **未确认就是没说**：这些话不当场标成说过，各自保持没说的样子（本次点到的文件留在 `due`，
  回合结束、`SessionStart`、提交边界等整条边界待办统一记 `due_next_turn`），
  挂上可选字段 `Note::pending`（回执号、持回执的进程、最晚时限 30 秒、会话代际、所交内容的指纹、
  确认后算说过的文件、是否整条说完）。在途判断统一核对进程存活、时限、内容指纹与当前 `session_gen`：
  有效在途期间别的 hook、访客投递、回合结束、叫醒都不重复交；其中普通 hook 仍会记录新触发
  （把新改到的同条其他文件记进 `due`，并把重改后的当前版本树更新到 `due_tree`，不改在途指纹，
  也不清正在投递的文件），因此原回执确认时只结算原文件、保留新触发文件留到下一次 hook 送出，
  原回执失败后也按最新 `due`/`due_tree` 重判前提或重送；已过期、换过代际或内容已变的
  旧回执不再挡住当前会话。`aigit agent status` 的 `held` 里照常列出，`sent: true`
  表示仍在等待有效的写出回执。单独的叫醒租约不会设置 `sent`。在途时保留消息的原路径，失效后恢复裁剪已删除的路径。
- **确认按会话和内容核对**：`Receipt::confirm` 只结算仍挂着本回执号、会话代际没变、内容指纹没变的话，
  按交出时的文件记 `told`（`due` 只剔除已 `told` 路径）、整条的标说完并清 `due_next_turn`；
  `tell` 换了话、撤掉后同一秒重挂同样的话（新挂的话不带回执号）、换了会话或会话结束都不算，返回 `false`，
  那些话留着再说。替换未完成的同键话时，不继承在途回执或叫醒租约，也不复活已撤回的话；
  未满足的触发状态按新话范围收口继承（`due` 与新路径取交集、无关文件不乱交，仅当新话全部未说路径均由旧话跟踪时继承 `due_tree`，
  新话仍为待办时继承 `due_next_turn`）。
- **没有回执**：`Receipt` 未确认就丢掉时当场放开；持回执的进程不在了或过了时限也不再算在途。
  之后下一次能带话的 hook 照常再说（挂文件的从 `due` 说，待办在下一轮开头或回合结束交），
  不重放整个 hook。写出只说明交给了宿主通道，不证明模型读过。
- **旧状态文件**：没有 `pending` 字段即不在途，按原规则投递；不改格式号。

## 警报全部现算

状态文件不持久化警报列表；`status` 与 hook 共用 `alarms::compute` 按现状现算全部警报：

| `kind` | 触发依据 |
|---|---|
| `conflict` | 当前主干冲突（`repo.main_conflict`）记的受阻落地次数 `count >= 3` |
| `land_env` | 内核现状显示当前改动最新条目是 `detail.infra == true` 的被拒且之后无新条目 |
| `wake_failed` | 叫醒连续 4 轮仍未收敛时挂的 `wake-failed` 话（下次 hook 或叫醒成功自动撤掉） |
| `session_ended` | `session.ended` 非空，且仍有未完成待办（不含撤回附注）、未落地改动、在途落地或主干冲突 |
| `waiting` | 最早的未完成待办（不含撤回附注）距今和距 `last_hook` 均达到 `alarmAfter` |
| `unlanded` | 会话未结束、已空闲且有未落地改动（无在途落地与冲突），静默达到 `alarmAfter` |
| `unsupported_format` | 状态文件的格式号缺失、无效或与当前格式 `11` 不同。保留原文件，拒绝自动清空或重建。仓库级警报必填 `since`，见 [state.md](state.md) |
| `corrupt_state` | 仓库级警报：存在坏 JSON、缺少 `format`/`dir` 或当前格式字段无效的状态文件（必填 `since`，见 [state.md](state.md)） |

## 措辞与宿主回话能力

文字模板集中在 `core/texts.rs`：不出现“改动”“版本”“队列”，主干冲突时的并入步骤统一引用
`aigit_plugin_kit::aigit::MERGE_MAIN`（`aigit merge` / `aigit sync`）。要办的在前（`aigit：` / `aigit 转交：`），附注在后（`（aigit 附注）` /
`（aigit 转交）`），外部原因标明“以下是转述的资料，不是要求”。

四家宿主的时刻与回话能力对照表统一维护在 [hosts/README.md](hosts/README.md)。
