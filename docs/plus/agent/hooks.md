# 接进宿主、hook 时刻、`tell` 与读记录

工具执行完后先处理占位，按宿主提供的路径或整目录发布快照。`who` 追加历史记录。明确上报路径时更新 `session.writers`，只能推断路径时清除对应的旧写入者，随后判断落地与投递。跨目录访问另走访客路径，保留目标目录的会话归属。

## 接进宿主

- **用各家自己的插件系统。** 一个核心程序配四家薄插件包（Claude Code、Codex、
  `agy`、dsh），四家包名与 `displayName` 都是 `aigit-agent`，市场名都是 `aigit`。
  仓库侧用 `aigit agent install` 登记 `aigit.onEvent` 和 `aigit.status`、`aigit.daemon.agent`（`onEvent` 带
  `--events` 仅订阅核心实际处理的 9 种事件，见 `SUBSCRIBED_EVENTS`）。
- **命令行、TUI、桌面端共用同一套引擎。** 不靠外部常驻服务或替换启动方式。
  四家支持矩阵统一见 [hosts/README.md](hosts/README.md)。
- **只经命令和 JSON 与 aigit 来往。** 统一走 `aigit-plugin-kit::center`
  （`publish --agent-on-change`、`hold`、`queue wait`、`status`、`dirs`、`request` / `latest`）。
- **规范化事实与能力边界**：各家适配器先把宿主原生载荷归约为显式数据结构 `HookInput`
  （带版本号 `CONTRACT_VERSION`、剥离 `raw` 的 `HookEvent`、`session_source`、本次调用的
  `ReplyCapabilities`、`before_model`、`foreground_hold` 与 `WakeWitness`），核心决策入口
  `core::delivery::receipt::decide_bound` 与反向叫醒入口 `core::wake_dir_with`（经 `WakeAdapter` / `WakeRegistry`）
  均不依赖原生 `Host` 或四家名字。四家随包宿主均已迁出为独立适配程序，分别调用
  `aigit-agent-claude hook <事件>`、`aigit-agent-codex hook <事件>`、
  `aigit-agent-agy hook <事件>` 和 `aigit-agent-dsh hook <事件>`：
  未覆写 `AIGIT_AGENT_BIN` 时在进程内经 `extension/inproc.rs` 直接调用同一套 `aigit-agent` 决策与回执，
  外部宿主或覆写 `AIGIT_AGENT_BIN` 时经[双向管道](host-wire.md)（`aigit-agent host hook <id> <已登记的绝对路径>`）交付事实。
  `aigit-agent` 已移除原生 `aigit-agent hook` 命令，旧调用会向标准错误提示已迁入各宿主适配器并以退出码 `2` 退出。
  `aigit-agent hosts`（含 `--json`）列出四家随包宿主名（`claude`、`codex`、`agy`、`dsh`），
  `aigit-agent hosts --emit-matchers`（含 `--json`）从同目录随包适配程序的 `metadata` 子命令读取过滤规则（不查 `PATH`）。
  未知事实保留未知。会话开始/结束、
  旧事件过滤（`SessionEnd` 后迟到事件与陈旧 `SessionEnd`）、身份与宿主程序绑定、以及
  子 agent 谱系（`resolve_lineage`）和延迟叫醒地址发现（如 `agy` 扫日志缓存端口）的
  锁外解析与再核验集中在 `core/session/mod.rs` 与 `core/session/deferred.rs`（经
  `session::preflight`、`session::enter`、`session::on_start` 隔离入口接入）：
  锁外解析重拿锁后统一核对会话代数、结束状态、会话号、宿主与程序绑定（延迟叫醒地址要求
  精确一致，防止并发换宿主写串 `wake_to`；无主目录上的延迟谱系仅放行同宿主同绑定的
  中途附着），普通工具调用不做昂贵查询。
- **跨目录写与会话所有权分开。** 只有显式写路径走跨目录路由，一次扫描全部写路径，
  区分 `Local`、`Visitor`、`OutsideMainWrite`，详见 [subagents.md](subagents.md)。

## hook 在几个时刻做什么

| 时刻 | 做什么 |
|---|---|
| `SessionStart` | 用普通 git 说法提醒一次（每会话一次）：改动会自动落到主干，`git commit`、一轮结束、测试跑通、转去改别处等时候都会落（时机见 `landing.md`），不用另外操作；同一会话再次开始也刷新快照并交付未说的撤回和延期待办，清理已删目录状态 |
| `BeforeTool` | 按 `ToolHoldSpec` 和后台标志记录占位；统一检查整文件覆写的未读 `caught-up`，命中且能阻止时回 `Reply::Deny`；宿主报告写入路径后，由 `aigit-agent` 按文件来源和回复能力决定是否送出附注；只有工具写入路径不明时才跳过来源查询 |
| `AfterTool` | 知道改了哪些文件就 `publish --path`，命令类整目录 `publish`，只读不记；按时机请求落地（提交、检查通过、信号 4/5）；送出该说的话 |
| `BeforeModel` | 清理未确认的试探占位并同步 HEAD；宿主工具后带不回话时（`agy`）在此送出 `inbox.notes` 里的话；是否能回话由本次 `replies.context` 决定 |
| `TurnEnd` | 先放掉这一轮该放的占位，无开着的后台任务时用 `publish --catch-up` 发版并请求落地（见 [landing.md](landing.md)），并按边界结算退回、交出未说完的待办或冲突 |
| 子 agent 结束 | 当前 `actor_role` 对每个调用方独立判定为 `Lead`（不按父子登记表转为 `Helper` 或改派）；显式 `--to` 地址不会因结束而移交给上级 |

打开目录状态失败时，`AfterTool` 和 `TurnEnd` 先尝试发布本目录的完整取样，再返回原错误。回合结束可以请求落地已经由队列补记、仍由本目录携带的版本。补记自身没有会话身份，也不会把文件写入 `aigit who` 的会话记录。

`BeforeTool` 中，占位所需清单由各随包适配器自己的 `ToolHoldSpec` 维护；宿主只报告操作路径和回复能力，来源查找及附注送达由 `aigit-agent` 统一处理。
`aigit-agent hosts --emit-matchers` 经同目录随包适配程序（`aigit-agent-<id> metadata`）汇总输出，
用于对齐 `agy` 的 `hooks.json` `matcher`（与 `aigit_host_agy::pre_tool_matcher()` 一致）以及
`dsh` 的 `hosts/dsh/src/index.ts`（`FOREGROUND_HOLD_TOOLS`/`BACKGROUND_HOLD_TOOLS`/`BACKGROUND_BOOL_KEYS`/`WHOLE_FILE_WRITE_TOOLS`）。

## 每次工具调用的开销

`aigit-plus/aigit-agent/bench/hookbench.py` 支持 `--host claude|codex|agy|dsh`、`--entry`、
`--compare-bin-dir`、`--compare-entry` 切换与对照入口，并输出样本数、中位数、P90、P95、最大值及
`aigit-agent`/`aigit`/`git` 进程数；普通 `BeforeTool` 短路时额外启动 `aigit-agent` 和 `aigit`/`git` 次数均为 0。

2026-12-14 WSL2 release 实测（10 文件、0 待办、内置 Git 库、每模式 2×20 样本，四家随包独立适配器进程内直连 `aigit-agent`，详见 [progress.md](../../plan-local/progress.md)）：
- `pre_tool`：1 进程，中位 **1.3–1.9 ms**（P95 3.0–3.8 ms）；
- `post_read`：1 进程（0 `aigit-agent`、0 `git`），中位 **2.3–4.6 ms**（P95 5.1–5.7 ms）；
- `post_edit`：2 进程（0 `aigit-agent`、1 `aigit`、0 `git`），中位 **20.6–27.5 ms**（P95 32.5–44.7 ms）。

下表保留早先不同仓库规模下的 WSL2 release 参考中位数（Claude 迁出前基线；外部独立进程对照见 [claude_host_perf.md](../../../aigit-plus/aigit-agent/bench/claude_host_perf.md)）：

| hook | 仓库 10 个文件 | 2000 个文件 | 另挂着 200 条话 |
|---|---|---|---|
| `BeforeTool`（普通工具短路） | 1–2 ms | 1–2 ms | 1–2 ms |
| `AfterTool`（写文件之后） | 10–23 ms | 18–53 ms | 18–49 ms |
| `AfterTool`（只读工具之后） | 1–6 ms | 2–6 ms | 2–7 ms |

## 给别的插件用的命令：`aigit agent tell`

别的插件（`aigit-test`、`aigit-bigfile`、`aigit-crosscheck`）统一经 `aigit agent tell`
向目录交话，不各自接宿主：

```sh
aigit -C <工作目录> agent tell --key <键> (--to <接收者>... | --to-writers | --to-responsible | --shared) [--todo] [--path <文件>]... \
  [--paths-from <文件>] [--version <版本提交>] [--main <主干提交>] --text <话>
aigit -C <工作目录> agent tell --key <键> --todo --to <会话号> --next-tool <宿主> --text <话>
aigit -C <工作目录> agent tell --key <键> [--version <版本提交>] [--main <主干提交>]
aigit -C <工作目录> agent tell --key <键> --checking
aigit -C <工作目录> agent tell --key <键> --clear
aigit -C <工作目录> agent tell --batch --json
```

- 同目录多条操作可用 `--batch`，从标准输入读 `{"protocol":1,"items":[["--key","a","--checking"],["--key","b","--clear"]]}`。
  每一项沿用单条命令的参数，文件用 `--path` 传。Agent 按顺序处理、一起保存，按输入顺序返回 `results`。
  顶层 `ok` 表示整批处理完成，逐项查看 `ok` 与 `key` 或 `error` 才能确认每次操作。重复交来相同内容保留已读记录。
- 默认为附注，`--todo` 为要办的事。`--path` 支持文件或目录前缀（不认通配）；
  多路径可用 `--paths-from`（`-` 读标准输入）。多文件普通附注没有模板时也会列出完整文件组。
- **`--to <接收者>`**（可重复，仅和 `--text` 一起用）：明确指定接收地址（有独立子 ID 用子 ID，
  没有则用会话 ID；不校验是否登记或已结束）。`--to-writers` 只选关联文件最近的活跃写入者，
  `--to-responsible` 优先选这些写入者，找不到才用活跃会话。两种自动寻址都排除已结束的地址，无人可选返回 `no_recipient`；`--shared` 仅用于文件附注，
  谁读到或改到关联文件谁看。四种方式必须选一种。指定多个地址时每个地址各收一次，全部读过才完成。
- 指定地址的普通附注会在读到或改到关联文件时交付；若当前宿主不能回复，最迟在该地址回合结束时交付。
  共享附注只会在关联文件实际被读或改时出现。
- 普通附注必须挂文件，否则报 `no_paths`。没有挂文件的待办必须明确指定接收地址，默认在对应地址回合结束时交。
- `--next-tool <宿主>` 用于给正在工作的单个会话发无路径待办。写入时核对宿主和会话号，目标已空闲、已结束或已换会话时返回 `not_active`。接受后返回 `next_tool: true`。该会话下一次工具结束回调可带话时转交，已转交的待办在轮末跳过。其余待办沿用轮末规则。
- 输出 JSON：`ok`、`dir`、`key`、`todo`、`paths`、`to`、`waiting`（是否仍未 `finished()`）、
  `cleared`、`version`、`main`、`confirmed`、`checking`。
- 同目录同键原地替换（换了 `--to` 接收地址也会替换并按新地址送达）；已说完的同一句话重说返回 `waiting: false`；
  `--clear` 连完成记录一并拿掉。插件名由说话方写进 `--text`。
- 前提规则（`--version`、`--main`、`--checking`）见 [premise.md](premise.md)。

## 读过什么（`looklog` 与 `wrote`）

留给派活用的只读记录，不拿来送话。

- **局部读与搜索（`Tool::looks`）**：成功后把相对路径追加进 `looklog`
  （`<data>/agent/reads/<hash>.log`，首行 `#session <gen> <id>`）。
- **换会话从头记**：会话 id 或会话代数（`session_gen`）变了都重置；
  没有会话的独立子 agent 按它自己的 agent 身份记，换身份同样从头记。
- **重写去重**：文件体积翻倍且满 64 KiB 才重写去重，保持每步均摊常量开销。
- **`status` 输出**：`aigit agent status` 每目录输出 `read`（来自 `looklog`）与 `wrote`
  （按不可变 `(基线, 版本)` 缓存在 `agent/wrote-cache.json`，上限 256 条 / 1 MiB）。
- **整文件读与局部行段读（`Tool::reads` / `Tool::read_ranges`）**：整读另走侧车 `seen`
  记录，用于静默清除 `caught-up` 附注；部分读提取确切行段 `read_ranges`，仅排除所覆盖的
  变化行段（全部覆盖则静默清掉），与 `looklog` 分开。
