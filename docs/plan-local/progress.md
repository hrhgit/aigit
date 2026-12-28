# 本机并行协作改造进展

Git `main` 从 `9a3d59315` 起的本地开发版本。参见[计划书](plan.md)和[目标架构](README.md)。这里记录开发验证结果，尚未发布。

## 目录追平和数据边界

2026-12-13 已将[目录调度](follow/scheduling.md)接入手动队列与后台，2026-12-14 补齐空闲 `queue run` 跳过全量枚举与失效目录清理。主干公布目标，CLI 在本机按目录独立尝试和确认，每进程最多 4 个工作线程。某个目录的回调暂停，另一个目录仍能跟上两笔落地。没有常驻进程，通知缺失时靠下一次命令核对 Git。新轮次或有异常/未追平暂缓目录时仍需枚举工作树，慢回调仍持有本目录的写锁。详见[实施和验收](follow/implementation.md)及[锁清单](locks/README.md)。

**旧数据不兼容、不迁移，不支持新旧程序混跑。** 已删除中心升级入口、工作目录旧状态转换、宿主旧格式读取和安装旧配置的自动迁移。遇到不支持的格式默认拒绝并保留现场，切换版本时直接运行 `aigit setup --remove --purge` 删除旧中心，再用新版 `aigit setup` 重建并保留工作树文件。当前格式的写盘恢复、派生索引重建、会话归属与迟到回执检查继续保留。下文早期版本的演练只记录当时的观察。

## 按计划书核对进度

2026-12-13 核对[里程碑表](plan.md#里程碑与依赖)。按表中的 12 项交付跟踪，第一项包括三组保护措施。前三批的 10 项都有实现和回归用例。第四批的两项细分为[八项任务](plan.md#第四批先打通一家宿主)。宿主迁出需要逐家验收，工作量不能按表格行数等分。

| 批次 | 已经交付 | 尚需核对 |
|---|---|---|
| 1 | 工作目录恢复、索引保护、安装文件归属和测试身份隔离 | 在其余支持平台重放写盘、软链接和中断场景 |
| 2 | 合并重算、测试块证据、落地请求结局、宿主事件契约与释放后补跟 | 按计划规模测量冲突通知和补跟延迟 |
| 3 | 候选重判、检查链和任务关联、独立第五家、拆锁和订阅者投递 | 在实际并发负载下复测落地时机、消息延迟与吞吐 |
| 4 | Claude Code、Codex、agy 和 dsh 均由各自的独立程序处理事件、叫醒和装卸，写出后确认 | 四家均已在代码中切换。仍要核实多范围安装时的实际触发次数、真实客户端叫醒和跨平台表现 |

### 2026-12-14 效率与便捷性收口改造

- **原则、边界与硬性约束**：在 `AGENTS.md` 明确“效率和便捷性第一位”的本机单用户信任边界（不把本机同用户进程、已登记宿主或本地回环当成恶意攻击者来防，守住用户手编/Git 跟踪文件、不经软链越界删除与独有改动保护，同协议版本补丁升级尽量无感续跑），并新增全仓 `no_prose_match` 硬性检查（`crates/aigit/tests/no_prose_match.rs` 覆盖全部 20 个工作区 crate，禁止生产代码匹配给人看的文本，`KNOWN_EXTERNAL_MATCHES` 豁免名单为空）。
- **回收精简与统一跨平台（`aigit-disk` / `aigit-readfs`）**：`prune_recover*` 合并精简（1,886 → 406 生产行，-78.5%），保留 `disk/lock`、精确工作树身份核对、不覆盖恢复、流式 SHA-256（复用到 `aigit-plugin-kit/src/hash.rs` 与 `owned.rs`）和 `preserved/` 兜底；将 Linux 专用 `remove/*` 与 `sweep/portable.rs` 统一为单一跨平台 `aigit-disk/src/remove.rs`（459 行，相对基线净减约 3,300 行），解除 Linux `EXDEV` 跨挂载点缓存清理阻塞与平台拦截；清理已冻结 `aigit-readfs/src/lower/prune` 死代码并修复冷却期漏检。
- **队列锁、跟随与条目锁修复（`aigit-core` / `aigit` / `mergedriver`）**：`queue.lock` 内 `fsync` 与 `merge-tree` 降为 0（`state.db` `wal_autocheckpoint` 64 → 512、RAII 延后 checkpoint、锁外预判只读 `prepare_land_merge` 与批量合并，`ensure_events_durable()` 保持锁外落盘）；release 基准 `queue_seq` P50 54.48 → 31.35 ms（-42%）、`queue_conc` P50 71.13 → 39.57 ms（-44%）、`queue_stream` P50 47.06 → 22.91 ms（-51%，2.05×）。`follow` 惰性重校与 `Gone` 清理使 `follow_24_idle` P50 24.30 → 9.85 ms（-59%）、`follow_24_full` -14%；`publish/status/sync/land --json` 新增 `dir_id`；`aigit-mergedriver/src/record.rs` 精简（575 → 322 行）；修复 `platform_locks.rs` 多线程 `flock` 释放遗漏与 `queue/checks.rs` 分拆条目锁后 `runner-locks/*.lock` 忙态及在建候选漏判（同步补齐测试 `drain_locks`/`center_locks_free`），并完成 `crates/aigit*` 全部超 600 行文件拆分。
- **安装、升级与单趟预演（`aigit-setup` / `host-kit` / 四家适配器）**：解耦 `aigit-setup` 与适配程序（公用原语迁入 `host-kit/src/setup/`）；四家随包宿主全局包经托管摘要标记支持原地自升级，旧路径/过期缓存不再阻塞 `--remove`（手编内容、额外文件与软链仍保护）；去掉 Codex TOML 固定键数断言与 Agy `README.md`/`logo.svg` 阻塞，Agy 旧版无主 `hooks.json` 改走备份替换；支持 `aigit setup --remove --purge` 就地清除旧格式中心、自动清理过时 `aigit-setup.generated`、新增 `aigit setup --repair [--dry-run]`；`--dry-run`/`--check` 真正零写入（含 `main_hook`、只读 `aigit request` 与 DSH 零写入）；装卸改为失败响应带结构化 `written: bool` 的单趟执行（Claude 幂等重跑 `claude plugin list` 由 2 次降为 1 次），钩子与程序定位保留 `current/bin/aigit` 软链。
- **宿主热路径与会话连续性（`aigit-agent` / 适配器）**：随包四家 Rust 适配器默认经 `extension/inproc.rs` 进程内直连 `aigit-agent`、`agy wake` 进程内直读 `wake-token`（保留 `host-wire v1` 与四家独立可执行文件）；会话绑定移除 `FileStamp`/`caller_file` 与叫醒后二次校验（保留协议版本与 `SessionGuard`/`hook_seq` 防迟到回执）；精简 `core/turn_wait.rs`（-119 行，默认 `turnEndWait` 20s → 4s）、修复 `WakeOutcome::Unconfirmed` 漏待办、为 `outcome::settle` 补上 `MainGuard` 防 `repo.main` 回退、精简 `adapters/agy/src/wake/response.rs`（405 → 170 行）、`config-cache.json` 热路径 0 `git config` 且冷未命中由 2 次合为 1 次（`--show-scope --show-origin --null --list`）、单复用 `HookIo` 线程与按需 `ack` 回执；同步修复 `cli_db.rs` `wal_autocheckpoint` 512、`aigit dirs` 只读准备与 `invoked_exe` 软链保留。
- **全仓与基准验证（WSL2 Ubuntu 24.04）**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`（0 警告）、`no_prose_match`（2/2，0 豁免）、15× 连续 `AIGIT_NO_LIB=1 kernel_hooks` 与 5 阶段 `release/tests/offline_walkthrough.py`（含 `format` 拒绝与 `--remove --purge` 就地清理）全部通过；全仓 441 个默认级测试程序并行运行，内置 Git 库（含文档测试）与 `AIGIT_NO_LIB=1` 各 **3,281 / 3,281 通过，0 失败、0 忽略**。发布版 `hookbench.py`（10 文件、0 待办、每模式 2×20 样本，WSL2 合成事件）验证四家随包宿主：`pre_tool` 均保持 1 进程（中位 1.3–1.9 ms，P95 3.0–3.8 ms）；`post_read` 从 3 进程降回 **1 进程**（0 `aigit-agent`、0 `git`，中位 2.3–4.6 ms，P95 5.1–5.7 ms）；`post_edit`（内置 Git 库）从 4 进程降回 **2 进程**（0 `aigit-agent`、1 `aigit`、0 `git`，中位 / P95：`claude` 20.6 / 37.2 ms、`codex` 25.9 / 44.7 ms、`agy` 23.6 / 32.5 ms、`dsh` 27.5 / 42.3 ms；纯 Git 均从 54 进程降回 52 进程，P95 173.1–183.7 ms）。全仓改动 260 文件净减约 326 行，且全部触及源码 `<= 600` 行、文档 `<= 200` 行。真实客户端、Windows/macOS 与 `AIGIT_TEST_LONG=1` 仍待后续实测。

### 2026-12-13 本轮局部开发

- **共用上下文**：`aigit agent context` 支持 `--expect`，按键条件不符返回 `stale`，满 64 个键返回 `full`，损坏文件保留原件。新增跨工作目录、跨中心、并发不同键、同键竞争和损坏恢复测试。内置 Git 与 `AIGIT_NO_LIB=1` 各 5 项通过。
- **目录身份**：`spread` 和 `close_done_at_main` 在取得目录锁前后复核中心归属、工作树到 gitdir 的双向关系和 `aigit-dir-id`。目录移动、替换、换号及旧格式目录各有回归。内置 Git 与纯 Git 各 15 项定向场景通过。
- **回调临时文件**：`followCommand` 改成每次调用的唯一前缀，运行结束由 RAII 清理，启动前只清理已退出进程的孤儿文件。`follow_command` 两种 Git 模式各 7 项通过。
- **设计实验**：修正 `follow/model.py` 的互斥状态，遍历 2,824 状态和 6,918 转换。`bench/follow_index.py` 以 100 和 10,000 个目录验证分查、互斥部分索引、交替去重和 `(epoch, round, dir_id, checked, poke)` 条件结算。
- **调度实现**使用 `follow_target` 和 `follow_dir`，双游标每页最多 32 行。磁盘 WAL 的双连接回归覆盖过期确认、唤醒、分页与缺表重建。已去掉整轮 `spread.lock`、全仓 `event.lock` 和进程内请求宽锁。慢回调和并发打开同一工作树仍需验证各自的写入权。
- **同文件竞争**在三个真实工作目录上并发提交两笔修改。同文件不同行时两笔都合入，同一行时一笔落地，另一笔明确冲突，原文件、HEAD 和暂存区不变。两种 Git 模式各重复三轮，共 12 次通过。见[并发落地回归](../../crates/aigit/tests/local_collaboration/parallel_land.rs)。
- **待测**包括多页慢回调和全部线程忙时的延迟、跨进程重复登记开销、锁文件打开前的目录替换窗口、两种长测及其他平台。

### 第四批的依据和进展

- **P1 文件归属**由 [Proof](../../aigit-plus/aigit-plugin-kit/src/owned.rs) 统一核对路径、文件类型和摘要。`setup` 负责认领及来源判断，`disk` 负责回收和中断恢复。重装写回相同字节之前先撤掉失效记录。配置文件没变、同名市场换源时，项目级重装或卸载会撤掉原记录。仅运行只读检查不会更新磁盘上的清单。
- **P2 宿主启动**复用 [host-kit](../../aigit-plus/aigit-agent/host-kit/src/) 的原生快速判断、帧、按需查询和写出确认。WSL debug 的一次三样本测量中，独立 Rust `PostToolUse` 的 P95 为 81.8 ms（内置 Git 库）和 210.0 ms（纯 Git 进程），样本量不足以判断发布性能。另对 `df12c2672` 做进程计数，普通 `PreToolUse Edit` 在两条路径都只运行入口程序。外置 `PostToolUse Edit` 多启动一次 `aigit-agent` 和一次 Git 登记查询，首次子任务另有一次查询后的登记复核。
- **P3 首家迁出**复用 [Claude Code 原生适配器](../../aigit-plus/aigit-agent/adapters/claude/README.md)的事件解析、回复和反向叫醒。保留 [Python 样例](../../aigit-plus/aigit-agent/examples/claude-host/) 验证跨语言接入。其他语言只需遵循 v1 命令和 JSON 约定。
- **P4 测量与自用。** 冲突、补跟共用 [协作测量工具](../../bench/collaboration.py)的程序定位和环境隔离。`e7014111b` 对应的运行代码在 WSL 上用同一批 debug 程序核对流程，1、2 个工作目录及两种 Git 模式，协作 16 组、补跟 16 组、冲突 4 组通过。对照两侧用相同程序，验证的是路径和断言，不能据此判断性能改善。
- **隔离副本走查。** 将 `e7014111b` 的项目文件在临时目录重新建库，接入 A、B、C。A 占位，主检出执行普通 `git commit`，提交刚结束时中心仍在原提交。B 下一次查询及队列处理后主干包含该提交。B 独立落地，C 跟上，A 保持原位。A 释放占位后执行 `publish --catch-up` 即追平。两种 Git 模式下四个检出目录都干净，两份内容都在。该场景保留实际钩子，未手动移动引用。尚未验证原有自用中心的升级。
- **P5 正式入口**由各家的[独立程序](../../aigit-plus/aigit-agent/adapters/)处理 `hook`、`wake` 和 `setup`。`aigit-agent` 不再转发原生宿主事件。宿主 hook 在安装时绑定选定程序的绝对路径。随包清单从适配器目录声明编译生成，过滤规则由各自程序提供。
- **P6 安装与失败恢复**在 Linux 离线安装走查中使用真实 `setup`、`agent`、`disk` 和模拟 Claude CLI。安装后的市场清单、十个事件的命令和过滤条件都与发行包核对。验证项目级自动安装、用户修改保留、目录回收和卸载。多个启用范围下的实际触发次数仍待真实客户端确认。
- **P7 会话交接**验证过三代任务、跨目录警告、迟到回执、反向叫醒及调用期间的 `current` 切换。2026-12-13 初版曾用 `caller_file` 与叫醒后文件戳二次核对；2026-12-14 效率收口已简化为按协议版本与 `SessionGuard`/`hook_seq` 防迟到回执（同协议版本补丁升级无需重开会话，见上节）。真实客户端与 Windows 平台仍有验证缺口。
- **P8 其余宿主**先核实原生证据。Codex 与 agy 拒绝自父、非法深度等矛盾记录。agy 和 dsh 区分任务号与所属会话号。dsh 对直接根会话有证据时才带根号，更深层只传直接上级。子任务销毁不会重开已结束的任务。Codex 的八个事件已交给[独立程序](../../aigit-plus/aigit-agent/adapters/codex/src/main.rs)。[agy](../../aigit-plus/aigit-agent/adapters/agy/) 和 [dsh](../../aigit-plus/aigit-agent/adapters/dsh/) 各自处理原生输入，`aigit-agent` 按会话绑定执行公共决策。

### agy 和 dsh 并行迁出

两个工作目录从 `0b3cde13e` 并行开发。主持方在中心用 `aigit agent context --expect` 记录任务边界和接收版本。两路首次交付分别取自 agy 的第 5 版 `dc9aa1a5f` 和 dsh 的第 8 版 `2adefa887`。两家同时改工作区清单和 `host-kit` 的登记表时产生行冲突。汇合时由一个人收口共用接口，各家继续独立修改原生包、适配器和测试。

外派的 agy 完成宿主程序初版并参与文档更新。dsh 在 Windows 的 headless profile 上完成独立审查，发现同名包来源、`agent/pre-step` 事件名与非法 profile 的检查问题。复核用固定副本，避免测试调用另一轮构建的程序。首轮并行安装还暴露了共享忽略块和生成物清单丢更新，改为逐项锁住共享文件并在锁内重读。

2026-12-14 两家迁出内容已按共同基线逐文件汇入主检出工作树，同时保留 setup 资源锁、demo-host、landing 和 DSH 事件载荷的并行改动。整合时发现 agy 只读查询需要 `aigit agent wake-token --if-exists`，已补上缺失时不建口令的接口。合并后相关 workspace 检查通过，agent 定向测试 78 项、agy adapter 30 项、dsh adapter 17 项、setup DSH/宿主/并发测试 28 项通过。冻结的迁出快照在内置 Git 和纯 Git 模式各有 1081 项通过。没有跑全仓测试，真实宿主客户端与 Windows/macOS 仍待验证。

提交前核对冻结快照，补齐发行包缺件检查、回收测试里的 agy 程序和性能脚本的独立宿主入口。口令查询和首次创建共用读取逻辑，已有文件读取失败时返回错误并保留原文件。宿主迁出与轮末等待锁的改动独立提交。

发布版 hookbench 对 agy、dsh 各交替测五轮，每轮 20 个样本，单工作目录、10 个文件、无待办。普通 `PreToolUse` 都保持单进程。编辑回调在内置 Git 模式的 P95 分别为 62.1 ms 和 41.3 ms，旧入口为 56.3 ms 和 36.9 ms；纯 Git模式分别为 149.1 ms 和 144.3 ms，旧入口为 220.1 ms 和 197.8 ms。外部 adapter 的编辑和读取路径各多启动 `aigit-agent` 与 Git 进程，读取回调 P95 上升。数据来自 WSL2 合成事件，不代表真实宿主端到端延迟。setup 的 `exclude.rs` 当前为 600 行，达到拆分提醒线。

### Codex 独立程序走查

2026-12-13 在 `0caac13aa` 上迁出第二家宿主。真实 Codex CLI 0.173.0 在隔离用户目录和网络中列出 8 条命令。用本机固定模型响应驱动 `codex exec` 在工作树写入文件，内置 Git 库和纯 Git 各落地一笔。两仓同时装卸时，写方取得市场锁后复核，检查方遇忙明确提示重试。两种中断状态都可直接重装或卸载。交接与复核见[工作记录](../../worklog/2026/2026-12-13.md)。真实 TUI 反向叫醒和其余平台仍待验证。

用 `hookbench.py` 对照迁出前后的 release 构建。每批每种 Git 模式交替跑五轮，每侧每轮预热 2 次、测 20 次，合计每侧每项 100 次，均成功。单工作目录、10 个文件、0 条待办。下表为编辑后回调耗时，单位 ms，箭头从内置入口指向独立程序。

| 批次 | 内置 Git 库中位数 | 内置 Git 库 P95 | 纯 Git 中位数 | 纯 Git P95 |
|---|---|---|---|---|
| 1 | 35.29 → 40.11 | 74.74 → 79.60 | 97.10 → 97.23 | 143.94 → 139.80 |
| 2 | 19.73 → 21.19 | 35.61 → 38.65 | 77.94 → 82.83 | 96.05 → 116.22 |
| 3 | 31.36 → 45.08 | 68.68 → 70.57 | 91.32 → 97.43 | 170.94 → 201.27 |

普通 `PreToolUse` 短路保持 1 个进程。`PostToolUse` 读文件从 1 个增到 3 个，写文件从 2 个增到 4 个，纯 Git 写文件从 52 个增到 54 个。新增独立入口及一次 Git 登记查询。后两批纯 Git 的 P95 同时增加超过 10% 和 10 ms，较慢样本集中在首轮。现场负载有变化，第三批后段与全仓编译重叠，固定负载下的尾延迟仍待复测。1、8、16 目录的冲突回放另作流程核对。

### 验证记录

- 2026-12-13 在 WSL Ubuntu 24.04 用 Cargo 构建工作区并列出 408 个默认级测试程序，在各自包目录并行运行。第一轮发现发布清单、宿主状态和多机通知仍使用旧入口或混用宿主，修正后这三组 27 项通过。第二轮 3,043 项中 3,042 项通过，`spread_guards` 的忙目录用例耗时 5.44 秒，超过 2 秒门槛。保留原门槛，整组 14 项和该用例额外 16 次复测均通过。高负载下的延迟仍需单独测量。
- 同轮纯 Git 定向回归通过 CLI 261 项、插件及接口 319 项。另有 `disk` 和 `setup_disk_lifecycle` 的两种 Git 回归。工作区构建、格式、Clippy、文档测试和 Linux 离线安装五个阶段通过。没有执行真实 Claude 客户端、Windows/macOS 或 `AIGIT_TEST_LONG=1`。
- 在 `984412225` 的运行代码上复测独立 `demo-host`，两种 Git 模式各通过 `host_wire` 与 `core_session_deferred` 共 33 项，装卸、回执与叫醒冒烟均通过。首次复测使用了另一提交的 `aigit-setup`，随包程序一致性检查报错。用同一提交构建 CLI、`aigit-agent` 和安装程序后，原样接入独立适配器。随包程序的构建检查与外部宿主的接口版本检查分开。
- `984412225` 在外部宿主具名开场时复核登记与会话归属。正常结束可以重验，已被接管则拒绝迟到请求。两种 Git 模式各通过 76 项定向测试，另用真实适配器进程和模拟宿主各验证两种登记切换、五个叫醒与交付场景。
- `f00043873` 修复自动追平等锁时误报已追平的问题。两种 Git 模式各通过 80 项定向测试。分支、引用、索引和自定义跟随四种场景均核对了暂存内容、并发编辑与后续恢复。
- `cd071e39d` 在 WSL 用 Cargo 构建工作区并列出 405 个默认级测试程序，各自在包目录执行。内置 Git 库和纯 Git 两种模式各 3,006 项通过，无失败或忽略。格式、工作区 Clippy、文档测试通过。两种模式各 8 个升级与退回场景通过，六个原始问题均未复现。后续改动另记验证范围。
- [同中心并发实测](concurrency.md)覆盖 576 次独立文件发布及 884 次并发落地。`8739410b7` 修复了另一个刻意交错的场景。后台跟随拿到目录锁时，若先前的快照与本地绑定不符，包括本地刚关闭旧改动的情况，先复核再采用，避免复活旧任务、覆盖新标题。两种模式各复测 23 项通过。

- `cfc06b64b` 在 WSL Ubuntu 24.04 上统一构建工作区。用 Cargo 构建并列出默认级 400 个测试程序，在各自包目录逐一运行，内置 Git 库与纯 Git 进程两种模式各 2,968 项通过，0 失败。格式检查、工作区 Clippy、单元及文档测试均通过。首次审查的六个问题在两种模式均未复现。
- `cfc06b64b` 当时的宿主切换演练每种模式通过 8 个场景。该记录仅供历史对照。当前验收单列真实宿主、跨平台、`AIGIT_TEST_LONG=1` 两种组合和发布结果。
- `host_receipts` 用断开的原生输出管道验证跨目录误写主检出的警告。只有原会话、宿主和程序绑定都匹配时才保留重送，另一个会话不能接走。写出回执失效后恢复清理已删除路径。单独的叫醒租约不计入 `sent`。
- [Claude Code 对照回放](../../aigit-plus/aigit-agent/examples/claude-host/smoke_parity.py)在两种模式下各连续跑三轮，每轮 24 个核对点。轮末等到工作目录跟上且本次改动关闭，再比较写入列表、实际主干内容和作者。使用模拟事件和真实 `aigit-agent`，未启动 Claude Code 客户端。

## 已经接到真实入口的改动

| 范围 | 现在由谁决定 | 验证入口 |
|---|---|---|
| 工作目录 | [snapshot](../../crates/aigit/src/workdir/snapshot/) 观察内容，[write](../../crates/aigit/src/workdir/write/) 保护索引、核实中断点和收尾。原分支有后继提交时核对第一父历史 | `write_step_recovery`、`follow_staged`、`recover_rollback`、`snapshot_paths` |
| 追平与撤回 | 单个目录按实际基线跟随。共享合并同一步带入落地与撤回时，按该提交可达的历史计算有效基线 | `local_collaboration`、`follow_steps_merge`、`revert_steps` |
| 合并与队列 | 树丢失时重算，规则变化后重判旧拒绝与等待候选。失败的比较保留重算标记，查询按索引查标记 | `kernel_merge_rules`、`kernel_queue_rule`、`kernel_request_extensions`、`queue_golden` |
| 检查和事件 | [queue](../../crates/aigit/src/queue/) 按条目锁独立派发检查，[follow](../../crates/aigit/src/follow/) 按工作目录独立结算。[events](../../crates/aigit/src/plugin/events/) 按订阅者保序，分别确认进度 | `runner_competition`、`kernel_runner`、`runner_wakeup`、`plugin_subscriptions`、`plugin_lifecycle` |
| 代理协作 | [session](../../aigit-plus/aigit-agent/src/core/session/) 核对会话，[landing](../../aigit-plus/aigit-agent/src/core/landing/) 管落地机会和未确认请求，[delivery](../../aigit-plus/aigit-agent/src/core/delivery/) 管待办与回执 | `core_main`、`host_wire`、`core_session_deferred`、`holds_codex_replay`、`landing_outcomes` |
| 安装与回收 | `setup` 保留未接入工作树。混写配置不再由安装方按路径声明为可删。`disk` 核实目录和文件归属，中断时优先保全 | `extra_hosts`、`prune_setup`、`prune_safety`、`prune_recovery` |
| 主干测试 | 测试命令隔离调用者身份，按测试块实际覆盖和配置检查证据 | `paths_resolve`、`worker_and_timeout`、`fresh_and_notes`、`round_and_gone` |

## 独立宿主可以做到哪一步

`aigit-agent` 已支持[双向宿主协议 v1](../plus/agent/host-wire.md)。[第五家示例](../../aigit-plus/aigit-agent/examples/demo-host/)能在固定的 `aigit-agent`、CLI 和安装程序上独立登记、装卸、接收待办、确认原生输出和处理叫醒。单家安装用 `aigit setup --host <id>`。适配器自己保护原生文件，`disk` 对没有归属证据的文件保守保留。

[Claude Code 独立程序](../../aigit-plus/aigit-agent/adapters/claude/README.md)与 Python 示例可在独立仓库登记并进行正向回放。Rust 适配器另通过本机套接字模拟空闲、忙碌、会话不符与恢复后的叫醒。

新宿主可以独立接入。正式发布前，需在真实宿主上验证子任务归属、锁外延迟解析、跨目录事件、反向叫醒超时与结果未知的处理。

## 怎样复测和退回

- [离线安装走查](../../release/tests/README.md)验证包校验、安装目录切换、两个工作目录协作与卸载。两个包复用同一批可执行文件，只检验程序包的切换。数据只用当前格式验证中断恢复。遇到不支持的中心格式，非清除命令（`init`、`setup`、预演、检查、单宿主安装与普通 `--remove`）均拒绝并保全原仓库。切换版本时用 `aigit setup --remove --purge` 直接清除中心，再用新版 `aigit setup` 重建并保留工作树未提交文件。
- [冲突到回话的测量](../../aigit-plus/aigit-agent/bench/conflict_latency.md)覆盖 1、8、16 个目录。小样本只核对能否测量。正式比较需要同机交替跑基线和候选版，保留失败样本与负载记录。
- 当前验证环境为 WSL Ubuntu 24.04。宿主适配器样例、静态录制回放和真实宿主运行分别记结果。完整发布前仍需全量级、其他平台及各家真实安装验证。

## 其他回归记录

- 慢 `followCommand` 场景已接入 `runner_wakeup`。主检出首次跟随、其他目录跟随期间的第二笔无检查落地，以及已有检查用例的第二笔事件，均在回调返回前完成事件交付。默认与 `AIGIT_NO_LIB=1` 模式的相关测试均通过。
- 叫醒传输层已拆分响应解析。agy 的截断 HTTP、dsh 的截断或重复字段回执均保留待办并标为未确认。完整写出后的 EOF 不会自动重发。agy/dsh 叫醒与宿主协议回归两种 Git 模式通过。
- QueueV3 增加版本提交、候选提交、规则未变化和 `revert` 对照。`formal/check.sh` 通过，黄金轨迹为 61 条、570 步，真实 `queue_golden` 在两种 Git 模式通过。
- agy 项目级安装只按随包文件核对，包外用户文件不再使 `--check` 误报。同名包内软链接、缺失和手改文件仍拒绝，相关 setup 测试两种模式通过。
- 订阅者全忙时不再拉起空投递进程。慢订阅者超时期间快订阅者可以连续收到两批，相关 `plugin_dispatch` 测试两种模式通过。
- 早期以 `f743b07c4` 为起点的切换演练发现过混写配置被覆盖的风险。现行验收在当前版本上直接核对用户文件、配置和中断现场。
- 回执在途时，新编辑触发的其他文件继续排队。开场待办在回执丢失后重送。已移除旧的 `core::decide` 与消息模块转发，回放直接走生产入口。agy、dsh 读回复超时与截断共用 `Unconfirmed`，待办等正常 hook 交付。
- 自动观察用 `publish --agent-on-change`。切换宿主不复活已取消或已拒绝的落地，真实改动仍会落地。目录携带的版本落后于中心时，`aigit-agent` 不替协作者落地。旧 CLI 不支持此参数，轮末说明失败。配套升级后重复观察只补发一次。
- [安装程序](../plus/setup.md)和直接装卸都保留用户指定的 `.program`，自动登记只写 `.registered`。移除 `agent` 前先完成宿主卸载，失败时保留原清单。`demo-host` 已接入跨工作树忽略保护，独立部署回放同时复制入口与 `demo_host/` 包。
- 随包和单独登记的宿主共用 [写出回执](../plus/agent/delivery.md)。已删除仅凭生成回复就结算的旧入口。`host_receipts` 关闭原生回复管道后检查待办保留，再次编辑时成功交付，版本不变。
- [Claude Code 回放](../../aigit-plus/aigit-agent/examples/claude-host/smoke_lineage.py)使用模拟的本地任务记录，经过真实 `aigit-agent` 核对三代任务交接、父子证据缺失和写出失败重送。现行 `hosts --json` 列出随包程序，其他宿主按仓库登记使用。

## 正式切换前还要做什么

- Claude Code 仍要在真实客户端核实项目级与用户级并存时同一事件只触发一次，登记程序缺失时明确报错，整批安装能在时限内完成。更换宿主包可以要求重开会话。
- 按计划在同机交替比较基线与候选版，覆盖 1、8、16 个目录。先核对父子关系、落地和回话是否正确，再看延迟和进程数。补齐真实客户端、Windows 和两种长测。
- 升级后按新包重新装卸，确认原生事件只有一条生效路径。未结的写盘日志和旧格式会话只保全现场并明确拒绝自动接管。
