# 测试分级与写法

测试按成本和覆盖面分为三级，照 git 测试套件的做法用环境变量控制重度项（对应 git 的 `EXPENSIVE` 和 `GIT_TEST_LONG`），不设任何环境变量就能直接跑平时开发用的一级。

## 三级测试

| 级别 | 运行命令 | 包含什么 | 什么时候跑 |
|---|---|---|---|
| 单元级 | `cargo test --lib --bins` | 各 crate 源码里的纯内存单元测试，不起外部进程，秒级完成 | 改纯计算函数、宿主协议适配器时随手跑 |
| 默认级 | `cargo test` | 单元级 + 全部功能与回归集成测试（覆盖 `acceptance/` 全部可自动化的编号）+ 轻量属性测试（IO 属性测试少量用例、纯内存属性测试中等用例）；跳过标了重度的项 | 平时改完代码就跑；目标：默认 ≤ 1 分 30 秒，`AIGIT_NO_LIB=1` ≤ 2 分钟 |
| 全量级 | `AIGIT_TEST_LONG=1 cargo test` | 默认级 + 所有重度项（高压并发、大批量差分、外部宿主 CLI 安装冒烟等）+ 高用例数属性测试 | 提交前、发版前、或排查并发/边界问题时跑 |

另外，内置 git 库开关与级别正交，各级都可以加上 `AIGIT_NO_LIB=1` 验证纯外部 `git` 进程路径：

- 默认级（纯 git 进程）：`AIGIT_NO_LIB=1 cargo test`
- 全量级（纯 git 进程）：`AIGIT_NO_LIB=1 AIGIT_TEST_LONG=1 cargo test`

在落地前检查或 hook 里跑也安全：[`.cargo/config.toml`](../../.cargo/config.toml) 让 cargo 启动测试前清掉 `GIT_DIR` 等变量，测试不会写进真仓库。这只对 Linux 和 macOS 上经 cargo 启动的程序有效，直接运行编好的测试程序时要自己清。

属性测试也照旧认 `PROPTEST_CASES=<N>` 环境变量；显式设了 `PROPTEST_CASES` 时以它为准，否则跟 `AIGIT_TEST_LONG` 走。

## 怎么标记级别

所有测试 crate 在各自的 `tests/common/mod.rs` 里提供统一的入口，从测试本身一眼就能看出属于哪一级：

1. **普通集成测试（默认级）**：函数开头不加门控，默认就会跑。
2. **重度测试（全量级，对应 git 的 `EXPENSIVE`）**：函数第一行写：
   ```rust
   if !common::expensive() {
       return;
   }
   ```
   `common::expensive()` 读取 `AIGIT_TEST_LONG`（设了且不是空、`0`、`false`、`no` 时为真）。
   同一个测试若平时只需要跑小规模、全量时跑大规模（如 `paths_diff.rs` 的多操作差分循环），也在开头根据 `common::expensive()` 选择轮数。
3. **属性测试**：在 `proptest!` 块开头统一写：
   ```rust
   #![proptest_config(common::proptest_config(default_cases, long_cases))]
   ```
   - 涉及临时 git 仓库与子进程的属性测试：一般用 `(4, 16)`；
   - 纯内存属性测试：一般用 `(64, 256)`。
4. **需要本机外部程序的测试**（如 `mergiraf`、`claude`、`codex`、`agy`、`dsh`）：重度的安装冒烟测试先用 `if !common::expensive() { return; }` 归入全量级，再检查对应外部程序是否在 `PATH` 上，避免在未安装该宿主的机器上阻断默认测试。
5. **产品 bug 临时跳过**：仍使用 Rust 原生的 `#[ignore = "bug: <一句话>"]`，不与分级混用。

## 新测试该放哪一级

- **优先放单元级**：不依赖文件系统或外部进程的纯逻辑（解析、状态机、路径分类、冲突块求解）写成 `src/` 里的 `#[cfg(test)]` 单元测试。
- **核心功能与验收编号放默认级**：`docs/core/acceptance/` 里的每一条验收情况、每个命令和插件的核心行为与边界条件，都必须有默认级测试覆盖，确保平时 `cargo test` 就能兜住。
- **什么时候标 `common::expensive()`**：
  - 多工作目录多轮高压并发压测（基础并发正确性已有默认级覆盖）；
  - 需要构造数百文件或数十步循环的大规模差分测试（默认级保留单轮全操作覆盖）；
  - 启动真实外部宿主 CLI（如 `claude`、`codex`、`agy`、`dsh`）做插件包安装/卸载冒烟的慢测试。
- **什么时候写属性测试**：
  - 适合有真实状态空间或结构组合的不变量（如随机主干历史改写、随机队列交错取消与故障点、纯内存 diff3 解析/求解、随机 JSON 抗崩溃）；
  - 不要把只有固定分支的回归用例套上无关随机字符串写成 16 遍端到端属性测试——写成一条清晰的确定性测试更快、定位更准。

## 集成测试入口

集成测试源文件仍按主题留在各包的 `tests/`。使用 `autotests = false` 的包在 `Cargo.toml` 显式登记入口，多数包用 `tests/all.rs`。运行一个文件里的场景用 `cargo test -p <包> --test all <文件名>::`，精确运行一个用 `cargo test -p <包> --test all <文件名>::<测试名> -- --exact`。

`aigit` 的四个主题入口在 `crates/aigit/tests/`。每个入口文件列出归入该组的模块：

| 入口 | 范围 |
|---|---|
| `kernel_and_queue` | 内核请求、事件、冲突检查、队列与参考模型重放 |
| `workdirs` | 工作目录、路径与快照、记版本和跟随 |
| `main_recovery` | 主干与分支对齐、落地后的撤回、中断恢复 |
| `cli_plugins` | 命令行输出、配置与插件调用 |

性能测量、需要进程隔离的测试和源码规范检查等独立入口列在各自的 `Cargo.toml`，例如 `cargo test -p aigit --test no_prose_match`。新增测试文件时，把 `mod <文件名>;` 加到相应入口。确需独立进程时，在 `Cargo.toml` 里登记 `[[test]]` 并说明原因。源码检查会报出未登记的文件。

## 随机场景

并发和断电叠在一起的情况，靠人挑场景测不全。内核要调 Git 进程并访问实际的存储文件，把时钟、磁盘、调度全换成假的等于重写，所以不做完整的确定性模拟，在现有的故障点（`AIGIT_FAILPOINT`）和暂停点（`AIGIT_TEST_PAUSE`）上加随机，测试在 `crates/aigit/tests/sim/`（`cargo test --test sim`）：

- 一个 `u64` 种子决定整个场景（`rng.rs`）：2～4 个工作目录交替记版本、请求落地、撤回（取消排队或撤回已落地）、关掉（`close`/`abandon`/删工作树）、同步与读事件；hook 确定性地答放行、不放行或还要等（放开后转成终态）；随机挑内核/工作目录的全部故障点中途退出、模拟断电（丢掉未落盘的最新版本/改动/事件尾、截断或删除 `aigit-work.json`、回退中心的 `last_main` 水位，做法同 `power.rs`），或通过暂停点把并发进程排好先后（不靠 `sleep`，部分并发场景还会叠加故障点）；之后跑两遍恢复。
- 每个场景跑完调六条独立的不变量函数（`invariants.rs`、`snapshot.rs`，以后多机同步的模拟也能复用）：主干只往前走到后代（`check_main_descendant_monotonic`，不要求留在旧的第一父提交线上）；落地记录和主干够得着的历史按批规则对得上；记过的版本不丢；事件序号只增、不重复；恢复跑两遍和跑一遍结果一样；hook 最终会回答时，排队的请求最终都离开队列。
- 失败时打印种子、完整操作序列、执行轨迹和重放命令。用 `AIGIT_SIM_SEED=<种子> cargo test --test sim -- --nocapture` 重放出同样的操作和故障。
- 轮数控制：默认级跑 12 个场景，全量级（`AIGIT_TEST_LONG=1`）跑 64 个场景，整夜长跑用 `AIGIT_SIM_COUNT=<数>`（也可与 `AIGIT_SIM_SEED` 合用，从该种子起连续跑多轮）。

## 参考模型

负责人 2026-12-07 定的。Lean 4 写的模型放在仓库的 `formal/`，单独检查（`formal/check.sh`），不进 `cargo test`（要装 Lean）。`check.sh` 编译所有证明、列出用到的公理，有 `sorry` 就失败。各文件证明了什么、用到哪些前提、设计里还要补的地方，见 `formal/README.md`。

撤回重开、跨机同步、工作目录恢复、停放与放回、存储、派工与回执的 60 组场景随默认级 Rust 测试重放。新底座另有 6 组送话场景由 Go 测试重放。各项前提、反例和定向测试命令见[场景验证](../../formal/scenarios.md)。

- **旧版的三份**原样留着：排队的改动不会永远卡住（对旧服务器的队列）；冲突时“谁迁就谁”不成环；并行预先验证时落地的一定是验过的那棵树。等“一次验证多个候选”要做时再用并行那一份。
- **多机同步**（`formal/AigitFormal/Upstream/`，已停用，留作参考）：对应已停用搁置的 `aigit-upstream`（`../plus/upstream/`），不再对着现在的内核；留作以后按外置服务重做多机同步时的参考（原模型证了落地只由服务器做、信箱最多跑一次、本机请求不丢与取消防护等，不再生成对照文件或重放测试）。
- **新队列**（`formal/AigitFormal/QueueV3/`）：按现在内核的排队做法建模（内核只管条目、候选与结论，不起检查程序、不看钟；重问和报警在内核外面）。证了同一版本未撤回时最多落一次、死机后经 `reconcile` 补记已落候选、落地时必需检查均已放行、结局唯一且不可变、已取消条目与关掉的改动不再产生新落地、全部写操作幂等且死机重放一致、撤掉结论等价于从未说过，以及版本级/候选级结论放行时的活性；另有反例说明仅对候选说话在主干持续前进时可能饿死、后排先收齐结论可先落地。内核已按此落地，见 `merge.md` 第 3–4 节。
- **对照文件**：`QueueV3/Trace.lean`、`QueueV3/ContentModel.lean`、`QueueV3/Golden.lean` 和 `QueueV3/RulesGolden.lean` 生成 `formal/queue-v3-golden.jsonl`（61 条轨迹包含 19 条固定规则定向、12 条固定种子随机和 30 条规则变化定向，共 570 步），`formal/check.sh` 核对文件和模型一致并用 `formal/verify_queue_v3_golden.py` 按内容模型独立复算，默认级测试 `crates/aigit/tests/queue_golden/` 拿真 `aigit` 程序逐步重放、每步核对（验收 162）。

## 测试稳定性四条规则

1. **停住短暂状态再测**：测“正在落地”“还在排队”等后台随时会变的状态时，靠不放行的 `pre-land` 钩子、拿住对应锁或停掉后台 runner（`AIGIT_NO_RUNNER=1`）让它真的停在那里，不抢时机也不用直接改库来伪造。
2. **等看得见的条件**：用测试公共帮手里的统一截止时间（`WAIT_LIMIT = 120s`，如 `wait_for_ok` / `wait_until_ok`）轮询目标条件并在超时时报出所等条件与最后状态，不用固定 `sleep` 当同步，断言“某事没发生”也等到进程退出或锁释放等确定时刻再看。
3. **测试与环境无关**：子进程一律跑本次编译出的 `aigit` 和插件（不从宿主 `PATH` 找），时间取自单一来源且避开整秒边界，并隔离用户的全局与系统 git 配置。
4. **外部阻塞自带截止时间**：可能卡在 FUSE 挂载、子进程等外部资源上的步骤（如 `run_output_timeout`、`wait_child_output`）必须设截止时间，到点杀掉并报出卡在哪。

## 写测试的几点约定

- **少用固定 `sleep`**：等后台状态或跨进程同步用轮询条件或门控文件（`reached`/`go`），需要跨 Unix 秒边界时用 `common::next_second()`，避免硬睡整秒。
- **防后台 runner 竞态**：凡未带 `AIGIT_NO_RUNNER=1` 的 `aigit` 命令（不仅 `land`/`revert`，也包括 `init`、`connect`、刚把主干往前带或刚删 `cli/state.db` 后的 `ls`/`status`、以及触发 `on-event` 的命令）返回时，后台队列处理程序（`aigit queue run`）或事件投递程序（`aigit plugin run`）可能仍在持锁对齐分支、铺主干或写状态。紧接着若要做下面任一件，必须先等它们结束（`lab.settle()` / `scene.settle()` / `drain_plugins()` / `settle_repo()`，或在搭建与纯手驱步骤里传 `AIGIT_NO_RUNNER=1`）：
  1. 直接跑会改引用、分支、索引或工作树的 git 命令（`commit`、`reset`、`update-ref`、`checkout`/`switch`、`rebase`、`merge`、`pack-refs`、`worktree remove`）或直接写/删工作目录里的文件；
  2. 修改或删除 `.git/aigit/` 里的文件、钩子、状态库或切换 `aigit.*` 配置；
  3. 删除/卸载工作目录或裸中心（含自定义路径中心在 `Drop` 前）；
  4. 断言“主干 / 分支 / 记号 / 目录**还没**变”；
  5. 断言“紧接着的这一条命令当场对齐了分支、当场说了某句话、或当场跑完 `queue run` / `plugin run`”，或给该命令挂 `GIT_TRACE2_EVENT`、故障点（`AIGIT_FAILPOINT`）或暂停点（`AIGIT_TEST_PAUSE`）。
  测环境初始化的公共帮手（`Lab::new`、`TestRepo::init_aigit`、`Scene::new` 等）和封装 `land` 的公共帮手统一用 `AIGIT_NO_RUNNER=1` 做初始化并排空，避免把竞态留给每个测试。
- **验证真正触发了路径**：用门控/暂停点测竞态时必须断言 `reached` 确实发生过；测缓存/内置库/过滤逻辑时必须断言目标路径确实生效，防止删掉被测代码后测试仍“静默通过”。
- **子进程的身份**。CLI 测试一律通过 `Lab::command` 启动受测命令，非 UTF-8 的参数直接用 `.arg(OsString)`。插件测试的 `TestRepo::command` 和主干测试执行器共用 `aigit_plugin_kit::test_env::isolate_test_env`，清掉外层 `AIGIT_AGENT`、会话回话地址、hook 上下文与 Git 仓库指向，保留工具链、配置目录和 `AIGIT_TEST_*`。需要验证作者的用例再给那一条命令显式设置身份。
- `TestRepo` 在自己的临时目录持有排他锁，并通过 `AIGIT_RUN_LOCK` 把锁文件的绝对路径传给子进程。多机和 Web 服务只读探测这把锁，文件消失或已可取锁时正常退出。夹具先放锁再清目录，测试进程被强杀时由系统释放锁。未设置变量的服务沿用原有生命周期。
- **文件大小**：遵守 `AGENTS.md`，单个测试文件按主题划分，超过 600 行及时拆分、不超过 1000 行。
