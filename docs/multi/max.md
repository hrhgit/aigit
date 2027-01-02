# 共享黑板与智能体消息

`aigit-max/` 是 aigit-pro 里的整合包目录，里面的 `aigit-board` 和 `aigit-message` 是两个可以分别安装、登记和卸载的插件。它们都只通过已有的 `aigit-multi` 事实接口交换数据，不向内核增加数据或命令接口。

**黑板已冻结。** 负责人 2027-01-02 定：没有人在用，代码保留，不再加功能，默认不装也不自动打开。装过的机器照常能用。

## 启用

在需要读写黑板、发送消息或接收消息的工作机上安装相应插件。自建服务器上的裸 Git 仓库只保存版本和引用，不展开工作目录。原有的 `aigit-server` 负责接收检查，`aigit-multi wait` 可通知客户端有变化。服务器只承担这两项工作时，无需安装黑板和消息插件。

每台参加共享的机器先接入同一多机远端，并启用现状单。自建裸仓库可按现有用法运行 `aigit multi install origin --no-drafts`，然后分别启用需要的插件：

```sh
aigit board setup
aigit message setup
```

`aigit setup --remote` 会替没选过的仓库跑好 `aigit message setup`，关掉过的不动。黑板要自己运行 `aigit board setup`。两个命令分别打开 `aigit-multi.fact.board` 和 `aigit-multi.fact.message`，并创建各自的本机状态。主干上有 `.aigit/config` 时，打开的是整个仓库的开关，见[统一设置](../plus/settings.md)。没有这个文件时，两个插件的 `setup` 只做本机登记。

默认直接读已同步的内容。看黑板、会话、收件箱或回执都不会启动同步或投递。发消息、写黑板保存后立即返回，JSON 的 `pending: true` 表示交给已有的后台服务交换。后台同步暂停时，记录保留在本机，恢复同步后继续交换。

要现在同步，查看时加 `--refresh`，发送或写入时加 `--wait`。这时会运行 `aigit multi run --once`，同时交换主干和已启用的草稿。收件箱加 `--refresh` 还会尝试投递。只有本次查询确实完成同步才会返回 `fresh: true`。同步失败时本机记录保留，JSON 里有 `sync_error` 或 `sync_after`。

可分别停止交换。

```sh
aigit board setup --remove
aigit message setup --remove
```

这只关闭对应插件在该机器上的事实发布和接收，不删除本机状态，也不清除其他机器已收到的内容。

## 黑板

```sh
aigit board write task "检查同步状态"
aigit board read task
aigit board list
aigit board log
aigit board log task
aigit board show <历史版本号>
aigit board at <历史版本号>
aigit board restore <历史版本号>
aigit board delete task
```

黑板是共享键值表。每次写入或删除会推进逻辑序号。并发写同一个键时，所有机器按逻辑序号再按机器号选出同一个值。删除会作为一条记录传播，避免旧值在之后的合并中重新出现。

每次写入和删除都有不可变的历史记录，含编号、作者机器、agent、说明、父版本和内容。`log` 按新到旧列出记录，带键名时只看这个键；`show` 查看一次更新，`at` 查看该版本及其父版本合成的整张黑板。断网期间的更新会保留为并行分支，下次同步后都能在历史里看到，后续更新会同时接在各个分支后面。

`restore` 会把指定历史记录里的键值再写一次，并在新历史记录中指明来源。它不会抹掉后来写入的记录。这样恢复本身也能审阅和再次恢复。

## 直接消息

```sh
aigit multi machines
aigit message sessions
aigit message turns [--skip-local-turns] [--if-revision <版本号>] [--json]
aigit message sessions --machine <机器名或完整机器号> --agent codex --search review
aigit message send <完整机器号> "请看一下共享板里的方案" --to-agent codex
aigit message send <机器名> "请跑一遍安装测试" --to-agent claude
aigit message send <完整机器号> "请继续检查" --to-agent codex --to-session session-id
aigit message send <机器名> "请继续检查" --to-agent codex --to-session "会话标题"
aigit message send "会话标题" "请继续检查" --to-agent codex
aigit message status <消息号>
aigit message send <机器短号> "这里也需要检查" --to-agent codex/<会话号> --path src/main.rs
aigit message send <机器名> "本轮结束后跑一下测试" --to-agent codex/<会话号> --todo
aigit message reply <消息号> "已经跑完，全部通过"
aigit message recent codex <会话号> --on <机器短号> --last 5
aigit message inbox
```

从 `aigit multi machines` 或 `aigit message sessions` 取得收件机器号。会话列表优先显示宿主保存的标题，没有标题时显示宿主和会话号。`--search` 忽略大小写，先列标题命中，再列会话号、宿主、机器号或工作目录命中。可以组合使用 `--machine` 和 `--agent` 缩小范围。JSON 的 `title` 可能为 `null`，`snapshot_at` 表示列表上次变化的时间。

发送和筛选时也可以使用机器名或唯一的机器号前缀。`--to-session` 接受精确会话号或该机器上的会话标题，标题解析后会写入准确的会话号。省略机器名时，第一个位置参数按全局会话标题查找，标题在所有机器上唯一才会发送。标题或机器名重名时命令会列出候选，并提示使用完整机器号、机器名加 `--to-session` 会话号以及必要的 `--to-agent`。找不到时命令会停止并给出查询命令，不会广播消息。

`aigit agent sessions --json` 通过宿主适配器读取 Codex、Claude Code、Antigravity 和 DSH 保存的会话元数据，按当前仓库的工作树路径取出相关条目。历史会话和本机登记的活跃会话合在一份列表里，通过消息事实共享。原始记录保留在宿主存储。适配器读取其运行环境可访问的宿主目录，例如 WSL 中的 Codex 和 Windows 桌面版 Codex 可以使用各自的存储。

仓库迁到新路径后，可以用本仓库的 `aigit-agent.host.<宿主>.historyRoot` 登记旧工作目录的绝对路径。这个键可重复添加，默认只读取当前工作树的会话。额外目录只用于指定宿主的历史列表，记录保留宿主保存的原路径和标题。例如在 Windows 原生克隆内登记 Codex 曾经使用的 WSL 目录：

```powershell
git config --local --add aigit-agent.host.codex.historyRoot '\\wsl.localhost\Ubuntu-24.04\srv\aigit'
```

升级后在各机重跑 `aigit message setup`，启用每 60 秒一次的后台刷新。`aigit message sessions --refresh` 也会立即刷新本机并尝试同步。某个宿主读取失败时保留此前收到的列表项，`history_errors` 会列出本机读取错误。

刷新会话名单时一并上报最近 7 天、最多 500 条[请求记录](../plus/agent/turns.md)，带上宿主、会话号、起止时间、状态、原话、回复、工作目录和最近活动时间。沿用本机记录的 `text_cut` 和 `reply_cut` 标记。旧版报告可只含时间和状态。标题随已有会话名单走。读取请求失败时沿用上次上报的数据，内容相同则保留原上报时间。`aigit message turns [--json]` 只读本机已保存的各机器概况，尚未上报的机器在 JSON 中以 `turns: null` 和 `turns_at: null` 表示。

`--skip-local-turns` 省略本机的请求正文和列表，保留本机上报时间和会话名单。用 `--if-revision` 带回上一轮相同选项的 `revision`，若本机号、选项和消息状态文件均未改变，回答 `unchanged: true` 并省略 `machines`。读取过程中状态文件发生变化时，本次回答的版本号为空。

`message recent` 读取对方刷新时从活跃会话收集的近期对话和工具调用，`snapshot_at` 给出快照时间。两次刷新之间就结束的任务也能从请求记录查看原话和回复。`--last` 从现有记录里分别取最近几条对话和工具调用。

采集和投递时用 `agent status --live` 读取当前会话的地址和忙闲。投递结果不确定时，重发前用完整的 `agent status` 核对当前目录、空闲确认和待送消息。请求和空闲时间都没变化的闲置会话直接沿用记录。`agent sessions --json` 声明 `recent_batch: true` 时，同一宿主的待查会话用一次 `agent recent <宿主名> --batch` 查询。某个会话读取失败时只保留该会话原有的活动。

发给已有会话时，`--path` 可多次填写，收件机将留言挂到这些文件上，目标会话下次处理文件时提醒。`--todo` 按本机待办规则投递。这两种操作都使用现有会话，离线时等待它重新活跃。文件留言使用 `@note:v1:` 前缀的会话地址和 `note_v1`，旧程序会等待匹配地址，升级后由新版处理。

发送时仍可直接给完整机器号，适合脚本和需要避免名称变化的场景。发件身份依次取 `--from-agent`、非空的 `AIGIT_AGENT`、[当前会话](../plus/agent/identity.md)。Codex 会话里直接运行 `aigit message send <机器> <正文> --to-agent codex` 就会附带当前会话号。普通终端、身份未能确定或显式传入 `--from-agent ""` 时只记录发件机器。

**回复消息。** 用 `aigit message reply <消息号> <正文>`，收件机器和会话都从原消息取，之后和 `send` 走同一条路。带发件会话的消息投递时会在末尾附上这条命令，所以正文里不要另写回报地址，以免写错。

- 原消息没有发件会话时返回 `no_reply_address`，不会改成新开会话。
- 不是发给本机的消息返回 `not_received`，本机没有的返回 `message_not_found`。
- 发件会话已经结束时，照指定会话的投递规则处理，用 `aigit message status` 查看结果。
- 派别的机器做一件事并等结果，用[任务卡](../plus/dispatch.md)更合适，做完会自动告诉发卡的会话。

| 给机器发消息时的收件参数 | 如何处理 |
| --- | --- |
| 省略 | 收件机已公布默认 Agent 时，用它新开一个会话。否则要求填写 `--to-agent` |
| `--to-agent claude` | 在收件机新开一个 Claude Code 会话 |
| `--to-session session-id` | 要求收件机已公布默认 Agent，投到该 Agent 的指定会话 |
| `--to-agent codex --to-session session-id` 或 `--to-agent codex/session-id` | 该机器上的指定 Codex 会话 |

**默认收件人。** `--to-agent` 通常必填，显式填写的值优先。只有收件机设置并同步了默认 Agent 时才可以省略。这个规则也适用于唯一标题和会话号。省略时，从收件机上次发布的记录读默认值。加 `--wait` 时先同步。缺少默认值或主动同步失败时，命令在保存消息前返回 `to_agent_required`。发件机上的设置只用于它自己收信。

在**收件机**的仓库中执行以下命令，其他机器同步后就可以用 `aigit message send <机器名> "检查编译"` 新开 Codex 会话。

```sh
git config --local aigit-message.defaultAgent codex
aigit message sessions
```

改用 `--global` 可为收件机上该用户的所有仓库设置默认值。用 `git config --local --unset aigit-message.defaultAgent` 清除仓库设置后，若还有全局设置则采用全局值。改动后运行 `aigit message sessions --refresh` 立即刷新并尝试同步，或等待后台刷新。`aigit message sessions --json` 的 `default_agents` 按机器号列出已知设置，`agent: null` 表示已清除。

**新开会话。** 收件机需启用[派工](../plus/dispatch.md)（`aigit dispatch install`）。同步收到后，每条消息按编号建一张卡，找空闲工作目录启动独立的后台会话。模型和思考强度用收件机上该宿主的默认值。派工沿用无人值守权限。重复同步和重读收件箱沿用同一张卡。`aigit message inbox --json` 的 `outcome.card` 给出卡号，用 `aigit card show <卡号>` 查看进度和结果。未启用派工时，收件回执显示 `no_dispatcher`，启用后下次同步或刷新再投递。

**发送方核对收件机器。** `send` 的 `ok` 表示本机已保存消息。`aigit message status <消息号> --json` 按收件机器号读取它自己上报的消息记录，核对编号、序号、收发双方、目标会话和正文。附加说明有差异不影响确认。其他机器转存的副本不算。结果 `machine_received` 表示已确认收件机有这条消息，`unconfirmed` 表示缺少确认。同步失败时 `fresh` 为假，结果来自此前的记录。发件人可直接看 `deliveries[].outcome` 了解插话、排队、待转交、派卡编号或失败原因。只有在目标会话的记录里找到消息编号，才会标上 `evidence: "session_record"`。上报可能晚于接收，旧程序只提供机器接收确认。

**指定会话时，收件机在同步时自动投递。** 收件机根据本机记录核对仓库、宿主和会话号，已登记的旧目录也能匹配。插件共用 `SessionDelivery`，按宿主声明的能力选择方式，无需定位窗口。

- 给已有会话发纯对话（含 `reply` 和跨机 `card say`）默认插话。收件机先找正在做事的派工卡，等原进程停下后在原目录续开同一个会话，补充随新一轮请求送达。只有已完成的派工记录时，沿用原会话追加任务。
- 普通会话由宿主确认当前回合停下，再用这句话在原会话开始新回合。Codex 需要管理该会话的 [app-server](../plan-agent/hosts.md)。忙时无法停下就报失败。自动提醒、`--todo` 和 `--path` 依旧按各自的时机转交。
- 会话空闲时沿用宿主的排队或叫醒方式。宿主明确答复当前没有活动回合，或已知会话空闲、结束且控制连接不可用时，可用原生队列。主动排到下一轮用 `aigit agent say --when next`。

双向通信时，两端都要更新消息、任务卡和派工插件并启用消息同步。未找到匹配会话的消息保留到后续同步或刷新。新开会话的收件地址由发件机写成 `to_agent` 宿主名和 `to_session: "@new:v1"`，参与收件确认。旧收件机只会按该地址寻找会话，升级后才会派工。旧消息里省略会话的记录仍由 `inbox --refresh` 交给匹配的活跃会话，升级不会把它们重新派工。

收件机用 `aigit message inbox --json` 查看 `deliveries[].attempts[]`。其中 `outcome.status` 记录这次投递的结果。

- `steered` 表示宿主确认停下 `answer.interrupted`，新回合 `answer.turn` 已接收消息。
- `failed` 表示投递失败，`outcome.code` 和 `outcome.message` 给出原因。插话明确失败后，同步时保留失败记录，避免在下一轮自动重发。
- `queued` 表示宿主已接收排队消息，何时处理由宿主决定。从空闲会话转排队时，`steer_error` 保留插话失败的原因。
- `dispatched` 表示派工卡已接下，`outcome.card` 给出卡号。用 `card show <卡号> --recent` 查看原会话的进展。

收件机按消息号和目标宿主保存本地回执，交给会话的正文中有一行 `[aigit-message:<消息号>]`。同步、定期刷新和手动刷新收件箱共用同一份回执，同一时间由一个进程核对和投递。已插话、已排队、已交待办或已派工时沿用已有回执。

投递开始前先把 `uncertain` 回执写盘。响应丢失时，收件机在后续同步时用 `aigit agent recent --find` 把消息号与目标会话的原始记录核对。找到编号就记为 `delivered`，其中 `outcome.evidence` 为 `session_record`。补发须同时满足三件事。目标会话仍在原目录，已确认空闲。本地没有该编号的待办。宿主保存的回合记录覆盖本次投递，能确认这一轮没有收到。补发走原会话的待办入口，使用同一编号。

会话忙、已离线或记录缺失时继续等待。Codex 原生队列中的消息会在消费后才写入会话记录，排队回执丢失且还搜不到编号时保留 `uncertain`。升级前的未知回执也保留，旧正文里没有可比对的编号。

消息通过现状单和 Git 对象传递。收件方机器不在线时，发送方保留消息，收件方下一次同步后可以读到。消息按编号去重，重复打开收件箱不会创建新的消息记录。

## 消息的基础协议与可选信息

从本版起，消息按 `multi-facts` 接口版本和消息数据的 `format` 判断能否互通。两者当前都是 1。各机的插件版本号和构建提交号可以不同。以前发布的程序不在这项约定内。

最小的消息记录只需要下面这些字段。外层 `clock` 是已见的最大序号，消息编号由发件机器号和消息序号组成。示例用 `a`、`b` 代替机器号。

```json
{"format":1,"clock":1,"messages":{"a:1":{"id":"a:1","clock":1,"from_machine":"a","to_machine":"b","body":"你好"}}}
```

- `from_agent`、`to_agent`、`to_session` 可以省略，但有值时决定发件身份和收件范围。转发不能去掉或改变这些限制。基础格式不支持、必填字段缺失或同一编号指向不同内容时，拒绝本批并保留原记录。
- 会话目录 `sessions`、模型及推理强度目录 `capabilities` 都可独立省略。标题、路径、闲置时间也随目录走。某台机器的某份目录读不懂时，保留并转发原数据，只跳过这份目录的查询。`aigit message sessions --json` 的 `extension_errors` 列出目录名和机器号，整项目录无法识别时机器号为 `null`。仍可按完整机器号和会话号发信。
- 文件留言的内容和地址共同参与身份核对。其他新增的单条消息附加字段按字段名保留，不参与消息去重或收件确认。新增的顶层信息按「扩展名 → 机器号 → 整份报告」组织，报告带 `seen_at`。同一机器的同一项只取较新的整份报告，时间相同时按 JSON 的稳定顺序取较大者。单条消息同名附加字段冲突时也按此顺序取舍。
- 省略表示没有提供更新。撤回目录内容时，发布 `seen_at` 更大的空列表或空表。含义或结构不兼容的改动使用新的扩展名。会改变收件范围、执行方式等必须由双方理解的变更需要升级相应协议，不能作为可忽略的说明。

## 共享范围

这版没有按 agent、机器或工作流设置读写权限。启用对应事实交换的机器都可以读到该插件的数据，工具只按收件机器和 agent 筛选内容。Git 远端的访问控制仍由远端和传输账号管理。

## 共用结构与边界

`aigit-max-kit` 只保存黑板和消息的数据模型、确定性合并规则。黑板和消息插件各自拥有状态文件、锁和事实引用，分别是 `refs/aigit/facts/board` 与 `refs/aigit/facts/message`。它们都不知道自建服务器的钩子或 GitHub API。GitHub 集成位于 `aigit-integrations/aigit-github`，当前暂停扩展。

当前两个状态文件都是新的独立格式。遇到无法解析或不支持的格式会报错并保留原文件，不自动把旧的合并状态拆分。黑板记录和消息不会自动清理。

每家在自己的目录用 `received-cache.json` 记住本机状态文件摘要、发布的对象号和上次已合并的来源对象号。下次接收先核对本机内容，再用一次 Git 查询核对已知对象、读取新对象。同一对象从多台机器传来只合并一次。缺失或指错的发布引用会补发。状态文件和发布内容都没变化时跳过写入，待投递的消息仍按回执继续处理。删除缓存后会从本轮来源重新合并。
