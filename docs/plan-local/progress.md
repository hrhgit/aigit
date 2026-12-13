# 本机并行协作改造进展

Git `main` 从 `9a3d59315` 起的本地开发版本。参见[计划书](plan.md)和[目标架构](README.md)。这里记录开发验证结果，尚未发布。

## 按计划书核对进度

2026-12-13 核对[里程碑表](plan.md#里程碑与依赖)。按表中的 12 项交付跟踪，第一项包括三组保护措施。前三批的 10 项都有实现和回归用例。第四批的两项细分为[八项任务](plan.md#第四批先打通一家宿主)。宿主迁出需要逐家验收，工作量不能按表格行数等分。

| 批次 | 已经交付 | 尚需核对 |
|---|---|---|
| 1 | 工作目录恢复、索引保护、安装文件归属和测试身份隔离 | 在其余支持平台重放写盘、软链接和中断场景 |
| 2 | 合并重算、测试块证据、落地请求结局、宿主事件契约与释放后补跟 | 按计划规模测量冲突通知和补跟延迟 |
| 3 | 候选重判、检查链和任务关联、独立第五家、拆锁和订阅者投递 | 在实际并发负载下复测落地时机、消息延迟与吞吐 |
| 4 | 部分旧入口已删除，内置和独立宿主都在写出后确认。已有升级、混装和退回演练 | 四家内置宿主中 **0 家**完成独立包切换。逐家核对能力、性能和退回，切换后删除对应旧路径 |

### 第四批的依据和进展

- **P1 文件归属**由 [Proof](../../aigit-plus/aigit-plugin-kit/src/owned.rs) 统一核对路径、文件类型和摘要。`setup` 负责认领及来源判断，`disk` 负责回收和中断恢复。重装写回相同字节之前先撤掉失效记录。配置文件没变、同名市场换源时，项目级重装或卸载会撤掉原记录。仅运行只读检查不会更新磁盘上的清单。
- **P2 宿主启动**复用 [host-kit](../../aigit-plus/aigit-agent/host-kit/src/) 的原生快速判断、帧、按需查询和写出确认。WSL debug 的一次三样本测量中，独立 Rust `PostToolUse` 的 P95 为 81.8 ms（内置 Git 库）和 210.0 ms（纯 Git 进程），样本量不足以判断发布性能。另对 `df12c2672` 做进程计数，普通 `PreToolUse Edit` 在两条路径都只运行入口程序。外置 `PostToolUse Edit` 多启动一次底座和一次 Git 登记查询，首次子任务另有一次查询后的登记复核。
- **P3 首家迁移**选用 [Claude Code 适配器库](../../aigit-plus/aigit-agent/adapters/claude/README.md)。正式入口与独立 Rust 实验共用原生事件解析、回复和反向叫醒。保留 [Python 样例](../../aigit-plus/aigit-agent/examples/claude-host/) 验证跨语言接入。它有九个事件和只读安装核对，缺少 `PostToolBatch`、自动装卸和反向叫醒。其他语言只需遵循 v1 命令和 JSON 约定。
- **P4 测量与自用。** 冲突、补跟共用 [协作测量工具](../../bench/collaboration.py)的程序定位和环境隔离。`e7014111b` 对应的运行代码在 WSL 上用同一批 debug 程序核对流程，1、2 个工作目录及两种 Git 模式，协作 16 组、补跟 16 组、冲突 4 组通过。对照两侧用相同程序，验证的是路径和断言，不能据此判断性能改善。
- **隔离副本走查。** 将 `e7014111b` 的项目文件在临时目录重新建库，接入 A、B、C。A 占位，主检出执行普通 `git commit`，提交刚结束时中心仍在原提交。B 下一次查询及队列处理后主干包含该提交。B 独立落地，C 跟上，A 保持原位。A 释放占位后执行 `publish --catch-up` 即追平。两种 Git 模式下四个检出目录都干净，两份内容都在。该场景保留实际钩子，未手动移动引用。尚未验证原有自用中心的升级。
- **P5 正式入口**仍是[市场清单](../../aigit-plus/aigit-agent/hosts/claude/hooks/hooks.json)中的十个 `aigit-agent hook claude <事件>`。Linux 离线包没有独立实验程序。内置名仍保留，`claude-code` 只在隔离测试仓库登记。正式切换要能核实发行包内配套程序，缺失时明确报错。
- **P6 安装与退回**在临时仓库用真实 `setup`、`agent`、`disk` 和模拟 Claude CLI 验证了项目级安装、个人停用、团队停用、用户级安装、旧版本目录、重跑、混写配置及实际回收。`active_scopes` 同时报告多个启用范围时，仍需在实际客户端确认每个事件只运行一次。Rust 进程实验尚无独立安装入口。
- **P7 会话交接**验证过三代任务、跨目录警告、迟到回执、反向叫醒及调用期间的 `current` 切换。Rust 客户端传 `caller_file`，底座在处理事件前核对。叫醒子进程启动后，底座在写入前再核对文件戳。未传调用者标识的旧程序、两次核对之间换走又换回同一文件、Windows 平台仍有验证缺口。
- **P8 其余宿主**先核实原生证据。Codex 与 agy 拒绝自父、非法深度等矛盾记录。agy 和 dsh 区分任务号与所属会话号。dsh 对直接根会话有证据时才带根号，更深层只传直接上级。子任务销毁不会重开已结束的任务。三家仍在内置路径运行。

### 验证记录

- `cd071e39d` 在 WSL 用 Cargo 构建工作区并列出 405 个默认级测试程序，各自在包目录执行。内置 Git 库和纯 Git 两种模式各 3,006 项通过，无失败或忽略。格式、工作区 Clippy、文档测试通过。两种模式各 8 个升级与退回场景通过，六个原始问题均未复现。后续改动另记验证范围。
- [同中心并发实测](concurrency.md)覆盖 576 次独立文件发布及 884 次并发落地。`8739410b7` 修复了另一个刻意交错的场景。后台跟随拿到目录锁时，若先前的快照与本地绑定不符，包括本地刚关闭旧改动的情况，先复核再采用，避免复活旧任务、覆盖新标题。两种模式各复测 23 项通过。

- `cfc06b64b` 在 WSL Ubuntu 24.04 上统一构建工作区。用 Cargo 构建并列出默认级 400 个测试程序，在各自包目录逐一运行，内置 Git 库与纯 Git 进程两种模式各 2,968 项通过，0 失败。格式检查、工作区 Clippy、单元及文档测试均通过。首次审查的六个问题在两种模式均未复现。
- 同一版本的宿主升级、混装和退回演练每种模式通过 8 个场景。这里只验证脚本覆盖的升级顺序。真实宿主、跨平台、`AIGIT_TEST_LONG=1` 两种组合和发布验收需要单列结果。
- `host_receipts` 用断开的原生输出管道验证跨目录误写主检出的警告。只有原会话、宿主和程序绑定都匹配时才保留重送，另一个会话不能接走。写出回执失效后恢复清理已删除路径。单独的叫醒租约不计入 `sent`。
- [Claude Code 对照回放](../../aigit-plus/aigit-agent/examples/claude-host/smoke_parity.py)在两种模式下各连续跑三轮，每轮 24 个核对点。轮末等到工作目录跟上且本次改动关闭，再比较写入列表、实际主干内容和作者。使用模拟事件和真实底座，未启动 Claude Code 客户端。

## 已经接到真实入口的改动

| 范围 | 现在由谁决定 | 验证入口 |
|---|---|---|
| 工作目录 | [snapshot](../../crates/aigit/src/workdir/snapshot/) 观察内容，[write](../../crates/aigit/src/workdir/write/) 保护索引、核实中断点和收尾。原分支有后继提交时核对第一父历史 | `write_step_recovery`、`follow_staged`、`recover_rollback`、`snapshot_paths` |
| 追平与撤回 | 单个目录按实际基线跟随。共享合并同一步带入落地与撤回时，按该提交可达的历史计算有效基线 | `local_collaboration`、`follow_steps_merge`、`revert_steps` |
| 合并与队列 | 树丢失时重算，规则变化后重判旧拒绝与等待候选。失败的比较保留重算标记，查询按索引查标记 | `kernel_merge_rules`、`kernel_queue_rule`、`kernel_request_extensions`、`queue_golden` |
| 检查和事件 | [queue](../../crates/aigit/src/queue/) 和 [follow](../../crates/aigit/src/follow/) 各持自己的锁。[events](../../crates/aigit/src/plugin/events/) 按订阅者保序，分别确认进度 | `kernel_runner`、`runner_wakeup`、`plugin_subscriptions`、`plugin_lifecycle` |
| 代理协作 | [session](../../aigit-plus/aigit-agent/src/core/session/) 核对会话，[landing](../../aigit-plus/aigit-agent/src/core/landing/) 管落地机会和未确认请求，[delivery](../../aigit-plus/aigit-agent/src/core/delivery/) 管待办与回执 | `core_main`、`host_wire`、`core_session_deferred`、`holds_codex_replay`、`landing_outcomes` |
| 安装与回收 | `setup` 保留未接入工作树。混写配置不再由安装方按路径声明为可删。`disk` 核实目录和文件归属，中断时优先保全 | `extra_hosts`、`prune_setup`、`prune_safety`、`prune_recovery` |
| 主干测试 | 测试命令隔离调用者身份，按测试块实际覆盖和配置检查证据 | `paths_resolve`、`worker_and_timeout`、`fresh_and_notes`、`round_and_gone` |

## 独立宿主可以做到哪一步

`aigit-agent` 已支持[双向宿主协议 v1](../plus/agent/host-wire.md)。[第五家示例](../../aigit-plus/aigit-agent/examples/demo-host/)能在固定的底座、CLI 和安装程序上独立登记、装卸、接收待办、确认原生输出和处理叫醒。单家安装用 `aigit setup --host <id>`。适配器自己保护原生文件，`disk` 对没有归属证据的文件保守保留。

[Claude Code 两种独立实验](../../aigit-plus/aigit-agent/adapters/claude/README.md)沿用同一组正向回放，各自在独立仓库登记。Rust 实验还通过本机套接字模拟空闲、忙碌、会话不符与恢复后的叫醒。

新宿主可以独立接入。逐家切换前，需在真实宿主上验证子任务归属、锁外延迟解析、跨目录事件、反向叫醒超时与结果未知的处理。

## 怎样复测和退回

- [工作目录切换演练](../../bench/workdir_upgrade.md)与[宿主切换演练](../../aigit-plus/aigit-agent/bench/host_upgrade.md)使用旧版 `f743b07c4` 和新编译的二进制。两种 Git 模式分别验证。退回前先用新版结清或保全写盘记录、卸下外部接入并结束原会话。提前用旧版写入会话会丢失新版绑定。
- [离线安装走查](../../release/tests/README.md)验证包校验、安装目录切换、两个工作目录协作与卸载。这里的两个包复用同一批可执行文件，跨版本行为以独立演练为准。
- [冲突到回话的测量](../../aigit-plus/aigit-agent/bench/conflict_latency.md)覆盖 1、8、16 个目录。小样本只核对能否测量。正式比较需要同机交替跑基线和候选版，保留失败样本与负载记录。
- 当前验证环境为 WSL Ubuntu 24.04。宿主适配器样例、静态录制回放和真实宿主运行分别记结果。完整发布前仍需全量级、其他平台及各家真实安装验证。

## 其他回归记录

- 慢 `followCommand` 场景已接入 `runner_wakeup`。主检出首次跟随、其他目录跟随期间的第二笔无检查落地，以及已有检查用例的第二笔事件，均在回调返回前完成事件交付。默认与 `AIGIT_NO_LIB=1` 模式的相关测试均通过。
- 叫醒传输层已拆分响应解析。agy 的截断 HTTP、dsh 的截断或重复字段回执均保留待办并标为未确认。完整写出后的 EOF 不会自动重发。agy/dsh 叫醒与宿主协议回归两种 Git 模式通过。
- QueueV3 增加版本提交、候选提交、规则未变化和 `revert` 对照。`formal/check.sh` 通过，黄金轨迹为 61 条、570 步，真实 `queue_golden` 在两种 Git 模式通过。
- agy 项目级安装只按随包文件核对，包外用户文件不再使 `--check` 误报。同名包内软链接、缺失和手改文件仍拒绝，相关 setup 测试两种模式通过。
- 订阅者全忙时不再拉起空投递进程。慢订阅者超时期间快订阅者可以连续收到两批，相关 `plugin_dispatch` 测试两种模式通过。
- 旧版 `f743b07c4` 到当前版的工作目录升级、退回和再升级演练在 lib 与纯 Git 模式通过。宿主升级脚本的项目级 agy/claude 回退保护已补齐。演练仍明确记录旧版会覆盖混写配置的风险，切换前需由新版完成收尾和审计。
- 回执在途时，新编辑触发的其他文件继续排队。开场待办在回执丢失后重送。已移除旧的 `core::decide` 与消息模块转发，回放直接走生产入口。agy、dsh 读回复超时与截断共用 `Unconfirmed`，待办等正常 hook 交付。
- 自动观察用 `publish --agent-on-change`。切换宿主不复活已取消或已拒绝的落地，真实改动仍会落地。目录携带的版本落后于中心时，底座不替协作者落地。旧 CLI 不支持此参数，轮末说明失败。配套升级后重复观察只补发一次。
- [安装程序](../plus/setup.md)和直接装卸都保留用户指定的 `.program`，自动登记只写 `.registered`。移除 `agent` 前先完成宿主卸载，失败时保留原清单。`demo-host` 已接入跨工作树忽略保护，单文件部署有独立回放。
- 内置和独立宿主共用 [写出回执](../plus/agent/delivery.md)。已删除仅凭生成回复就结算的旧入口。`host_receipts` 关闭原生回复管道后检查待办保留，再次编辑时成功交付，版本不变。
- [Claude Code 回放](../../aigit-plus/aigit-agent/examples/claude-host/smoke_lineage.py)使用模拟的本地任务记录，经过真实底座核对三代任务交接、父子证据缺失和写出失败重送。`hosts --json`、内置宿主选择和保留名检查现在使用同一份名单。

## 正式切换前还要做什么

- Claude Code 仍要完成独立包的安装、升级、回退和原生入口选择。先证明项目级与用户级并存时同一事件只触发一次，缺失配套程序时不改投其他版本，整批安装能在时限内完成。
- 按计划在同机交替比较基线与候选版，覆盖 1、8、16 个目录。先核对父子关系、落地和回话是否正确，再看延迟和进程数。补齐真实客户端、Windows 和两种长测。
- 每家通过正式验收后删除对应内置实现和旧入口。未结的写盘日志和旧格式会话仍需安全接管。
