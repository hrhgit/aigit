# `aigit-test`：落地之后测试，主干坏了往前修

## 先落地再测

测试只在落地之后对主干跑，不挡落地。aigit-plus 不在落地前跑测试，也不在版本一出来就先测：那只会多出测试量。暂时的坏是 agent 实时协作的代价，工作目录照旧跟最新的主干。

## 测多少：一个开关

`aigit-test.mode`：

| 值 | 意思 |
|---|---|
| `off` | 不测 |
| `part`（默认） | 只测这批落地影响到的那几块 |
| `all` | 每次整套都跑 |

**怎么分块。** 仓库把测试分成几块，每块写两样：跑什么命令，它依赖哪些文件（路径通配）；以后自动算，见下面的“自动分块”。另列一组全局文件（比如 `Cargo.lock`、构建配置、测试工具本身）。这些都写在 git 的配置里，不从落地的内容里读：这次落地跑哪些检查，不由这次改动自己定。改动本来就要放松测试的（删掉测试、改松断言）照常落地；要放松的是检查本身（某块不跑、换命令），就改配置，是单独的一步，不会夹在代码改动里顺带发生。

**`part` 怎么挑。** 和上次测过的主干比，某一块依赖的文件内容变了，这一块才跑。改到了不属于任何块的文件，或者改到了全局文件，整套跑；仓库没分块，也是整套跑。

**自动分块（负责人 2026-12-07 定的，分两步上）。** 每块依赖哪些文件不用手写，由两样拼起来：依赖图上，从这块测试的代码一路引用下去的文件（见 `graph.md`）；这块测试以前真跑起来时读过的文件（运行时读集）。第一步只核对，已做；第二步自动算，还没做。

- **读集。** 装了 `aigit-readfs`、`aigit-readfs check` 说这台机器能挂时，配了 `paths` 的命名块经 `aigit-readfs run --dir <测试目录> --out <json> -- sh -c <命令>` 跑（二分、确认时也是），只经它的命令和 JSON 来往；`aigit-test.cmd` 和没配 `paths` 的块本身按整棵树算、不需要核对 `paths`，直接原样跑，免付挂载开销（等第二步自动分块需要时再放开）。读集取 `read` 和 `stat`（构建缓存命中时源码只在 `stat` 里），只留主干树里有的文件；`missing` 里在树里某个目录下的路径也记下（以后出现了也会改变结果，第二步用）。存在 `state.db` 的 `read_sets` 里，平时按块只增不减（一次运行看到的可能不全，少读了不删）；`aigit test run --fresh` 通过时会用当次记录替换该块的读集（关闭 `readSet` 或未装 `aigit-readfs` 时清空），让重构删掉的旧依赖不再长期误报 `uncovered`。
- **挂不上就跳过。** 没装、`check` 不过（没有 FUSE、别的系统）、`aigit-test.readSet` 设成 `false`：命令照原样跑，不记读集，只核对依赖图。`check` 过了、真挂的时候却挂不上（`unsupported`、`mount`、`busy`，命令没跑）：这一次照原样再跑一遍，这次测试里不再试。命令跑了但没给出记录（超时被杀、卸不掉）：通过和超时照算；失败的照原样再跑一遍，免得把它自己的错算成测试失败。
- **依赖图。** 从这块手写的 `paths` 在主干树里匹配到的文件出发，沿引用一路走下去；改动前（上次测的主干）、改动后（这次测的主干）两张图都走，合起来。按名字对引用会连到别的包里的同名定义，在本仓库上从一个测试文件走下去几乎走遍整个仓库（343 个能解析的文件走到 330 个），所以只在同一个包里走（`Graph::transitive_dependencies_in_package`：包是离文件最近的、放着 `Cargo.toml`、`package.json`、`pyproject.toml` 或 `setup.py` 的目录）。跨包的依赖靠读集补。`aigit-test.graphCheck` 设成 `false` 就不看图。
- **报警。** 一块真跑了（不是复用结果）之后核对一次：读集里、图上走得到的文件，主干树里有、却不在这块的 `paths` 和 `aigit-test.global` 里的，记在 `state.db` 的 `uncovered` 里，`aigit test status` 的 `alarms` 里每块一条 `uncovered` 警报（`files` 列出每个文件的 `path`、`source`（`read`、`graph` 或 `read+graph`）、`since`），由 `aigit status` 汇总。配置补上了，下一次看 `status` 警报就没了，不用重跑。只报警，不改选块、不改缓存键。
- **第二步（还没做）：自动算，手写的可以不写。** 计划是配置项（默认关）打开后，一块依赖的文件 = 手写的 `paths` + 读集（含 `missing`）+ 两张图上走得到的；改到了图上和读集里都没有的文件、或者图上“不知道”的文件，照旧整套跑；缓存键也要换成这些文件。没做的原因：按名字对引用的误差大（见上），读集要先在真用的仓库上稳一阵。手动重建读集可跑 `aigit test run --fresh`；定时从干净构建自动重跑还没做。
- **开销。** 经挂载跑本仓库的 `cargo test`：2026-12-07 在本仓库量的（WSL2，同时有五个 agent 在编译，负载 25–56，数会抖）：构建缓存热着时整套 `cargo test` 直接跑 169 秒，经挂载 371 秒，慢了约 2.2 倍（前一轮两边都在同一处失败停下，132 对 272 秒，也是约 2 倍）；改一个文件再 `cargo build --tests` 1.8 秒对 8.9 秒。慢在构建目录 `target/` 也在测试目录里、经过挂载：测试程序和编译产物的每次读写都绕一圈用户态。一次 `cargo test` 记下树里的文件约 600 个，`read`、`stat`、`missing` 一共约 4600 条（多数在 `target/` 下，存之前就去掉了）。挂载点和构建缓存的路径每次一样，构建缓存照样有效；只是第一次换成经挂载跑时，`cargo` 认的绝对路径变了，要整个重编一次。想省这份开销，把 `aigit-test.readSet` 设成 `false`，只核对依赖图。原始数据和脚本不进仓库。

## 减轻测试量

1. **攒着一起测。** 测试在跑的时候进来的落地先攒着，下一次一起测，出了问题再二分。测试次数跟着“跑一轮要多久”走，不跟着落地次数走。
2. **只测受影响的块**（`part`）。
3. **按内容复用结果。** 一块测试依赖的文件内容和以前跑过的一样，直接用以前的结果；二分时也一样。
4. **二分只跑坏掉的那一块。**
5. **构建目录留着复用。** 验证用的目录放在固定位置，整份留着当下一次的缓存。

## 坏了怎么办

- **只抓新坏的。** 这一版按块的成败比（上次通过、这次失败才算新坏；按测试名字细分见下面的“单个测试和只进不退”）。等修复的这段时间，已知的失败不会被算到后面的落地头上。
- **找出是哪次落地。** 在上次通过之后、这次失败之间的主干第一父提交线上二分（包括 `main_advanced` 里的非落地提交），只跑坏掉的那一块。攒了多次落地时先对最新主干 fresh 重跑一次，通过就直接记为“时好时坏”，省去整轮二分；分界两边先测坏侧再测好侧、各 fresh 确认两遍（绕过缓存），结果不一致就记为“时好时坏”，不怪任何一次落地，在 `aigit test status` 里说明。记为“时好时坏”的块在后续主干上再次失败时仍会复核并二分，稳定复现后升为正常失败并归因通知，不会因为先前偶发抖动而吞掉之后的真实失败。
- **往前修，不撤回。** 从那次落地的 `Aigit-Change` 和 `aigit show <改动> --json` 的 `dir` 找到工作目录（改动关了也有，插件自己不记），通过 `aigit -C <目录> agent tell --key aigit-test --todo --paths-from - --text "aigit-test：…" --main <测的主干提交>` 交给它，标准输入是那次落地改过的文件（落地提交对第一父提交的差别），附上失败命令输出的最后几十行。这是要它办的事，但不插话：它再改到那些文件时，在那次工具调用的结果里说；一直没改到，等它这一轮做完时交（见 `agent/README.md` 的“送话”）。目录在别的机器上（`dir.gone` 是 `null`）时，改用多机同步的信箱 `aigit upstream at <改动> -- agent tell --key aigit-test …` 送过去（信没有标准输入，文件写成 `--path`），之后的 `--checking`、确认和撤话也这样送；信放进信箱就算确认了，那边的话丢了这边不知道。没装 `aigit-agent`（`no_agent`）、目录已经没了（`dir_gone`，`dir.gone` 是 `true`）、目录在别的机器上却送不过去（`dir_remote`：没装 `aigit-upstream`，或者它报错）、中心没记着目录（`dir_unknown`，比如别处用 `aigit request` 交的版本）、或怪到非落地提交时（`external_commit`），把话留在 `aigit test status` 的 `held` 里；其中可恢复的留存（`no_agent`、`tell_failed`、`dir_remote`）在后续主干测试时（包括 `part` 模式下该块未重跑的轮次）会自动重试送出。块重新通过时用 `aigit -C <目录> agent tell --key aigit-test --clear` 撤掉（同时撤掉留存的话）。哪个插件都不自动撤回；内核的 `aigit revert` 留着，只给人手动用。
- **“请修”只对测的那个主干成立。** `--main` 写明是在哪个主干提交上测坏的。主干前进、开始测新的主干时，先给每个说过“请修”、还坏着的目录说 `aigit -C <目录> agent tell --key aigit-test --checking`：修复可能已经落地，测完之前这句话先不说，回合结束也不交。测完，这个目录的失败变了就撤掉或带着新主干重说；没变就只给 `--main <新主干>` 确认，确认不了（话没了、没装 `aigit-agent`）就重说一遍。规则见 `agent/premise.md`；测试跑多久都行，最多等 `aigit-agent.checkWait`（默认 1800 秒，和 `aigit-test.timeout` 的默认一样）。
- **修不好就报警。** 同一块坏着，之后又测了 3 次主干（`aigit-test.alarmAfter`，默认 3）仍然坏（修复迟迟不落地或修了还不行），记一条警报在 `aigit test status` 的 `alarms` 里（`kind` 是 `failing`）；修好后撤掉。别的不做：不撤回、不挡落地。
- **修复不插队。** 主干坏着不挡别人落地，修复照常排队。
- **结果写在主干上。** 测完一个新的主干提交，用 `git notes --ref=aigit append` 把结果（经 `aigit-plugin-kit::notes` 组装：`tests: pass` / `tests: fail`、失败块明细，以及有确定归因时的结构化 `culprit: <完整提交号>` 行；时好时坏不写 `culprit:`）写到那个提交上，`aigit status` 的 `main_note` 会显示。同一个提交重测时按 `tests` 来源取最后一段比较（不受其他插件追加的说明影响），结果变了（失败变通过、失败的块变了）才再追加一段；结果没变不写。所以 `tests` 来源的最后一段总是最新的结果。

## 单个测试和只进不退

只看每块命令的退出码时，测试坏了看得见，测试没了看不见（比如一个测试文件没挂进测试列表，从此不跑，退出码照样是 0）。配了报告后按单个测试比：

- **认得单个测试。** 每块可配 `aigit-test.block.<名字>.report`，整套可配 `aigit-test.report`（相对测试检出目录的路径通配，可多值，默认不配）。块命令跑前先清掉匹配旧文件，跑完后读匹配到的 JUnit XML 报告（认 `testsuites`、`testsuite`、`testcase` 及 `failure`、`error`、`skipped`；测试名拼成 `<classname>::<name>`，无 `classname` 时只用 `<name>`）。没配报告的块照旧只看退出码。报告缺失或解析失败时按“只看退出码”处理，不覆盖已存测试基线，在 `aigit test status` 的 `alarms` 里记 `report_error` 说明原因（下次解析正常后撤掉）。
- **和这块上一次比。** 上次通过、这次失败：走上面的“请修”，话里和 `status` 的 `failures` 都列出失败的测试名。上次通过、这次没了或被跳过：归只进不退管（块曾失败后再被删掉或跳过也照样抓出）。这次没跑的块不比，沿用上次的结果。
- **不挡落地，只让人知道。** 找到让测试消失或被跳过的那次落地（攒了多次落地时沿第一父提交线复用缓存二分），给作者经 `aigit agent tell` 送一条附注（不加 `--todo`，键名 `aigit-test-gone:<块名>`，挂在那次落地改过的文件和 JUnit `file` 属性上；都没有时退回块配置里的路径/目录前缀；仍无具体路径或送不出去时留在 `aigit test status` 的 `held` 里，随警报恢复或到期一并撤掉），列出不再存在或被跳过的测试，写明“是有意删的就不用管，不是就补回来”；改名会显成一删一加，两边一起列。同时在 `aigit test status` 的 `alarms` 里记一条 `tests_gone` 警报，由 `aigit status` 汇总到总览里；保留 `aigit-test.goneDays` 天（默认 14 天）后自动不再列，测试补回通过、警报过期或块从配置移除且该目录同块已无其余未结 `tests_gone` 警报时，也会自动经 `--clear` 撤掉送出的附注，不用人确认。改动有意放松测试的照常落地，只是看得见（见上面“怎么分块”）。

## 命令

| 命令 | 做什么 |
|---|---|
| `aigit test install` | 经 `aigit plugin add test --on-event` 把 `test` 登记到 `aigit.onEvent`（幂等，加 `--json` 输出 `ok`、`installed`、`changed`） |
| `aigit test uninstall` | 经 `aigit plugin remove test --on-event` 从 `aigit.onEvent` 撤掉 `test`（加 `--json` 输出 `ok`、`installed`、`changed`） |
| `aigit test status [--json]` | 显示模式、登记状态、上次测过/通过的主干提交、正在跑什么、攒着没测的落地（`untested`）、已知失败（`failures`，含时好时坏）、顶层还没交出去的话（`held`）和警报（`alarms`，每项有 `kind`、`text`、`since` 及块信息；`uncovered` 另有 `files`）；未配命令时提示“没有配测试命令”。`--json` 字段契约见下节 |
| `aigit test run [--all] [--fresh] [--json]` | 前台测一次最新主干再返回（`--all` 无视 `mode` 强制整套跑；`--fresh` 这一次不用缓存的结果，每块都重跑，跑出来的照样存进缓存，块通过时同时重建该块的 `read_sets`）；测试通过退出 0；测试失败退出 1；没测成退出 2（没配测试命令、`mode` 为 `off`、命令起不来，或失败的块都是超时；只要有一块真失败就算失败，退出 1）。`--json` 的输出内容不变 |
| `aigit-test on-event` | 由 aigit 调用：收到 `landed` / `main_advanced` / `reverted` 时确保有一个后台测试进程在跑，然后马上退出 0 |

### `aigit test status --json` 契约

字段只加不改：

- 顶层：`ok`、`configured`、`installed`、`mode`、`main`、`last_tested`、`last_passed`、`running`、`untested`、`failures`、`held`、`alarms`、`notice`。
- `running`：后台在跑时为对象 `{"pid", "commit", "phase", "block", "started_at", "target_commit"?}`（`phase` 为 `starting`、`testing`、`bisecting` 等；`target_commit` 仅在二分/确认时给出），否则为 `null`。
- `untested`：`{"count", "commits": [...]}`。
- `failures[]`：每块一条，含 `block`、`state`（`"failing"` 或 `"flaky"`）、`since_commit`、`last_good_commit`、`culprit`、`subsequent_failures`、`timed_out`、`output_tail`、`updated_at`，按单个测试失败时附 `failed_tests`。
  - `culprit`：找不到或时好时坏时为 `null`；找到时为**对象** `{"commit", "change", "dir", "external"}`（`commit` 是完整提交号，`change` 与 `dir` 找不到时为 `null`，`external` 为 `true` 表示非落地提交）。
- `held[]`：`{"dir", "key", "todo", "paths", "text", "reason", "since", "block", "commit", "change"}`。
- `alarms[]`：`{"kind", "text", "since", "block", "subsequent_failures", "culprit_commit"}`，按种类附 `gone_tests`/`skipped_tests`/`added_tests`（`tests_gone`）或 `files: [{"path", "source", "since"}]`（`uncovered`）。`kind` 取值：`failing`、`report_error`、`tests_gone`、`uncovered`。

## 配置

全部读自 git 配置，不读落地内容；不写任何配置也能运行（未配测试命令时不跑测试，`status` 给出提示）。

| 配置键 | 默认值 | 说明 |
|---|---|---|
| `aigit-test.mode` | `part` | `off`（不测）/ `part`（只测受影响的块）/ `all`（每次整套跑） |
| `aigit-test.cmd` | 无 | 整套测试命令（`sh -c`，Windows 用 git 自带 `sh.exe`） |
| `aigit-test.report` | 无 | 整套测试的 JUnit XML 报告路径通配（相对测试检出目录，可多值） |
| `aigit-test.block.<名字>.cmd` | 无 | 分块测试命令；只配块、不配 `aigit-test.cmd` 时，“整套跑”会依次跑全部块 |
| `aigit-test.block.<名字>.paths` | 无 | 该块依赖的路径通配（可多值，支持 `*`、`?`、`**`、`[...]`、目录前缀） |
| `aigit-test.block.<名字>.report` | 无 | 该块的 JUnit XML 报告路径通配（相对测试检出目录，可多值） |
| `aigit-test.global` | 无 | 全局文件路径通配（可多值）；改动命中时触发整套跑，且纳入各块内容缓存键 |
| `aigit-test.timeout` | `1800` | 单次测试命令超时秒数；超时算失败、注明超时，并终止整个子进程树 |
| `aigit-test.jobs` | 核数的一半（至少 1） | 通过环境变量 `AIGIT_TEST_JOBS` 传给测试命令，插件不额外限 CPU |
| `aigit-test.dir` | `<AIGIT_DIR>/test/work` | 固定测试检出目录，保留未跟踪构建缓存供复用；相对路径按主仓库根目录算（裸仓库按公共目录算），各工作目录与后台进程一致 |
| `aigit-test.alarmAfter` | `3` | 块失败后，再经过多少次仍失败的主干测试触发警报 |
| `aigit-test.goneDays` | `14` | `tests_gone` 警报在 `status` 里自动保留的天数 |
| `aigit-test.readSet` | `true` | 装了 `aigit-readfs` 且能挂时，经它跑块命令、记读集 |
| `aigit-test.graphCheck` | `true` | 块跑完后沿依赖图核对它的 `paths` |

执行测试命令时同时设置环境变量 `AIGIT_TEST_JOBS`、`AIGIT_TEST_COMMIT`、`AIGIT_TEST_BLOCK`，一次只跑一个测试命令。

## 状态与后台进程

- 状态目录在 `<AIGIT_DIR>/test/`：SQLite（WAL 模式）`state.db` 存测试记录、分块状态、单个测试基线（`test_cases`，`WITHOUT ROWID` 按块聚簇，单次事务只写增量变化）、`tests_gone` 警报（`gone_alarms`）、每块的读集（`read_sets`）、核对出的没写进配置的文件（`uncovered`）、待发给 `aigit-agent` 的通知队列（`pending_tells`），以及按内容哈希（整套、`mode=all` 和历史改写用整树 OID，分块用匹配文件及全局文件的模式+对象号+路径，配了报告时纳入报告通配；临时报告解析失败不进缓存）的结果缓存。每轮状态改动与 `pending_tells` 在同一笔 `BEGIN IMMEDIATE` 事务里原子落盘，轮次中途出错或进程被杀不会撕裂状态、重启后会继续发完待同步的通知或撤话。缓存键里还带着跑测试的方式号和 aigit-test 的版本（`bisect.rs` 的 `CACHE_VERSION`）：跑法改了（比如 `v1` 的程序没清 `AIGIT_DIR`，留下了错的失败），新程序不用旧结果；`status` 以只读方式打开并校验 `PRAGMA user_version`，只在拿到 `worker.lock` 并在锁内复核后才执行迁移或把损坏库移作 `state.db.bad`，绝不干扰运行中的 worker。
- 同一仓库同时只有一个后台测试进程，由操作系统排他文件锁 `worker.lock` 保证；进程异常退出时操作系统立即释放锁，新进程或 `status` 能立刻认出并接手。
- 固定测试目录使用独立的 `.git` 加 `objects/info/alternates` 指向主仓库对象库，不占用主仓库 worktree 列表，也不受 `.git/aigit/` 路径影响。

## 测部分会漏什么

块依赖的文件写不全（测试读的数据文件、构建脚本、环境），或者一个改动影响全局（比如新加的包挡住了标准库里同名的包），`part` 会漏测。后面没有全量兜底，漏掉的要等以后有改动碰到那一块才暴露。想补，在外面定时跑一次全量（`aigit test run --all`），不给开关加第四档。
