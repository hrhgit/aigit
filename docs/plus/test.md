# `aigit-test`：落地之后测试，主干坏了往前修

在本目录可[按改动选块或指定测试命令](test-local.md)。落地后，测试插件用独立检出验证主干，失败按条目分别查找来源并统一对账待办（详见[按失败条目归因与待办对账](test-failures.md)）。仓库也可以另配[快速编译](test-fast.md)，在慢测试完成前给出可核对的诊断。

## 工作目录里的单次测试

本仓库在 Mac 上默认[复用测试程序](test-warm.md)。

先用 `aigit test local --plan` 查看受影响的块，`aigit test local` 执行可缩小的范围。已知要跑的命令也可直接用 `aigit test exec -- cargo test -p api`。这会在当前目录运行一次命令，支持 `-C`，不要求配置主干测试。命令和参数写在 `--` 后，直接传给程序。需要管道等 shell 语法时显式使用 `sh -c`。标准输入关闭，默认沿用终端输出和命令的退出码，不另设超时。用 `exec --json -- …` 时，测试输出转往标准错误，标准输出只给 `ok`、`passed` 和 `exit_code`。

单次测试不切换版本、不改主干记录、不发通知。直接运行 `cargo test` 等命令仍由原工具管理，aigit 不会事后根据名称或目录猜测哪些进程属于那次测试。

用 `exec --compare` 可以[对照输入是否相同、逐条核对实际结果](test-compare.md)。开启后命令照常执行。打开 `aigit-test.shadow` 后，每次 `exec` 自动记录，用 `aigit test repeats` [看有多少测试是重复的](test-shadow.md)。要测的范围写大了会[自动缩小到改到的包](test-narrow.md)。

在甲目录开会话、到乙目录测试时，用 `aigit -C ../乙 test exec -- cargo test`，或先进入乙再运行 `aigit test exec -- cargo test`。排队期间目录可以跟上主干。轮到后，`exec` 在启动程序前用 `aigit hold` 占住实际启动目录所属的工作目录，直到本次进程组收尾。测试过程中主干的新内容暂缓自动并入，本目录仍可落地。最后一条命令放开后，下次自动并入或 `aigit publish --catch-up` 即可跟上。

每次运行有独立的 `aigit-test-exec-…` 占位，可用 `aigit hold --list` 查看。占位有效期 15 秒，运行期间每 5 秒续一次。启动失败、命令报错、正常结束或收到可处理的中断都会释放。执行器被强杀后，最后一次占位到期即失效。某次没续上时提醒一次，命令照常跑，之后每秒重试。占位真的断过，结束时会说明目录可能并进了主干的新内容，退出码仍是命令自己的。未接入的目录或找不到 `aigit` 时，独立的 `aigit-test exec` 仍可运行。程序启动后在脚本内部再换目录，保护范围仍是启动时的工作目录。宿主能提供哪些目录信息见[目录占位](agent/holds.md#命令在哪个目录运行)。

## 查看和安排本机测试

`aigit test jobs` 按取号顺序显示本账号各仓库正在运行和等候的测试。每项列出发起目录、入口、进程号、已知提交、实际命令、提交时间、Agent、累计排队和预计执行用时。加 `--recent 10` 同时看最近结束的 10 次请求，按结束时间倒序列出，程序读取加 `--json`。

不设并发上限。任务要用的目录和锁空着就开跑，CPU 按跑了多久分，见[怎样分 CPU](#怎样分-cpu)。命令中启动的 AIGit 测试同属原来那一项，所以自己的测试可以临时建仓库再跑 AIGit。等候不计入单条测试命令的超时。状态保存在 `${XDG_STATE_HOME:-$HOME/.local/state}/aigit/test/`，无需启动常驻程序。

`exec`、实际执行的 `local`、本机 `run`、后台测试、手工和自动快检、复核以及本机接到的远程测试共用这条队列。`local --plan` 和查状态不进队列。直接在终端启动的程序只有通过 `aigit test exec -- <程序> <参数…>` 进入插件才参与调度。

### 谁先用同一个目录

只有要用同一个编译目录、工作目录或检查锁的任务才需要排队。登记时持锁取号。先按原号处理内嵌调用、已持锁或执行过命令的续跑请求，再给新任务排先后。等候者在 `jobs --json` 中为 `waiting`。每 100 毫秒核对一次，放开队列锁后才启动程序。

新任务按「提交时刻 + 预计用时」从小到大选择，同分按票号。短任务可以先用，长任务等的时间超过两者用时之差后轮到它。未知用时按正在等的任务里已知估计的中位数算，偶数时取偏大的那个。正在执行的命令会跑完。有先后关系的步骤应顺序提交。

### 怎样分 CPU

命令刚开始时是正常优先级。跑满 10 秒降一档，之后每翻一倍再降一档，每档 `nice` 加 2，最低到 19。机器有空闲时，长命令照样全速。CPU 不够时，新来的短命令几乎不受跑了很久的命令影响。最低档仍能分到一点 CPU，所以长命令总会跑完。这样不需要预先知道要跑多久。

降的是命令所在的整个进程组。里面再启动的 AIGit 测试是另一组，会跟着外层降。Windows 上暂不调整优先级。档位怎么选的、和其他办法比各要多久，见[测试怎么排](../plan-native/test-scheduling.md)。

在 `claude-code-dev`（2 核）实测，3 秒的计算单独跑要 3.8 秒。旁边有 4 个刚开始的满载命令时 11.6 秒，这 4 个跑了约 40 秒后再来只要 4.6 秒。

### 怎样记用时

前台命令优先读取 `AIGIT_AGENT`，再由 Agent 插件识别当前会话。嵌套的前台命令沿用正在运行的上层身份。后台自动任务单独登记。指定运行机的 `run --on` 在提交端记录会话和时间，运行机选中这项请求后带着原记录进本机队列。

估计按仓库公共目录、相对路径、入口和参数区分。同仓库不同工作目录的 Agent 可以共用历史。单次 `exec` 还区分 `AIGIT_TEST_LONG`、`AIGIT_NO_LIB`、`PROPTEST_CASES` 和 `NEXTEST_PROFILE`。`local` 选块后按选出的块和命令估时。首次取实际用时，随后每次将最新用时按三分之二、上次估计按三分之一加权。只累计真正启动的命令运行时间。命中缓存、没有执行、中断和超时均不会当作一次快速完成。自动唤醒后没有执行命令的空轮次略过。

队列目录下的 `jobs-history.db` 保存本账号历史，命令参数只参与计算 `test_key`。`jobs --recent N --json` 的 `recent` 中，`agent` 表示会话，`submitted_at_ms`、`started_at_ms`、`finished_at_ms` 分别是提交、首条命令启动和结束时的 Unix 毫秒时间。用结束减提交可算总耗时。`wait_ms` 是本机登记和等待资源的累计毫秒数，`run_ms` 是实际执行用时，`estimated_ms` 是本次使用的历史估计。缺少相应记录时用 `null`。

### 嵌套命令和资源占用

`root` 相同的是同一次测试里的内嵌调用。调度器沿直接上层（`parent`）和请求的输出目录查找依赖，让子命令重用上层目录，也让交叉等待对方目录的两路编译能继续。上层对无关任务仍保留预约。例如测试用着 X，子命令要 Y，另一条新来的 `cargo clean` 仍要等 X。兄弟命令使用同一输出时按取号顺序排队。并行发起子任务、同时自己继续写同一目录的程序仍需自行协调。

运行中的任务要换用别的目录或锁时重新等候，等候期间放开原来的目录。排队时 `resource` 表示当前请求，`held_locks` 记录该次申请时已持有的锁，只有持有子命令要等的锁才可据此借用上层目录。例如快检拿到锁后在等上层的输出，而上层又发起了同仓快检，前一次快检就能先跑完并解锁。快检目录和共享检查始终按实际文件锁互斥。

- 同仓库各工作目录的 `fast` 和自动快检共用 `test/fast`。每次手工查询都按请求的提交和块返回。每次自动唤醒都保留，轮到时再看最新主干，历史查询期间的落地也能被检查。普通测试使用单独的检出，只有实际需要快检时才争用快检目录。跨仓共用检查等候时另有 `waiting_for_shared_check: true`。
- `exec` 直接运行 Cargo 的 build、check、test、clippy、bench、run、doc、rustc、rustdoc、nextest、clean 等命令以及 `cargo-nextest nextest run` 时，按 `--target-dir`、`CARGO_TARGET_DIR`、Git 工作目录根下的 `target` 依次确定输出。仓库外默认用当前目录下的 `target`。独立工作目录默认可以并行。配置的单条命令按实际执行目录和环境计算，支持 `--target-dir 'my output'` 和 `--target-dir="my output"`。遇到管道、组合命令或变量展开时，只按环境和默认目录预约，不从脚本中提取参数。快检沿用自己的输出目录。
- make、ninja、pytest 以及 go、lake、npm、pnpm、yarn 的 build、test、run、check 按工作目录互斥。其他 `exec` 命令不排队。调度器不展开 shell 脚本、Cargo 配置文件或另一个 manifest 的工作区，复杂脚本内部的并发由脚本自己管理。

需要复用独立仓库之间的编译结果时，见[本机共用快检](test-fast.md#本机共用快检)。

## 每条测试命令自己收尾

`local`、`exec`、`run`、快速编译、后台测试和二分复核共用一套收尾逻辑。每次启动时单独分组，在系统临时目录里给这条命令一个独立的临时目录（`TMPDIR`、`TMP`、`TEMP`）。它不放在仓库里，否则被测的程序会把外层仓库当成自己的。通过、失败、超时或收到可处理的中断时，先结束同组残留进程，再删本次临时目录。只操作自己启动的组和创建的目录，不查询整台机器的进程，不申请管理员权限，也不会顺带清除已有的 `target`、共享缓存或工作目录。

- macOS 和 Linux 按进程组回收。主动脱离进程组的服务不在其中。Windows 先把启动器加入独立作业，再启动测试，关闭作业时系统会结束它的进程。
- 主干测试记录正在运行的命令。执行器被强制终止后，下次接管测试时收回上次登记的资源。前台的 `exec` 和 `local` 没有后台接管记录，强制杀死执行器可能留下资源。
- `exec` 跑完 Cargo 命令后会清掉不会再用到的旧编译结果，见[编译后清掉旧结果](test-trim.md)。整块缓存的清理规则见[磁盘插件](disk/README.md)。

## 先落地再测

主干测试只在落地之后跑，不挡落地。aigit-plus 不在落地前跑测试，也不在版本一出来就先测：那只会多出测试量。暂时的坏是 agent 实时协作的代价，工作目录照旧跟最新的主干。

## 多机共用测试

默认每台机器独立测。共用时用 `aigit settings set aigit-test.runner <机器名>` 定一次，各机自动跟着换，见[统一设置](settings.md)。主干上没有 `.aigit/config` 的仓库，在运行机执行 `aigit test install --runner self --environment linux-ci`，在接收机执行 `aigit test install --runner <完整机器号> --environment linux-ci`。参与者都需交换现状单并使用相同的套件定义。只共享主干和测试时可以用 `aigit setup --remote origin --no-drafts`。

运行机按下面的规则选块、二分和读 JUnit。接收机核对运行机、主干提交、定义指纹、环境与是否核实，单独在 `test/received/state.db` 结算，按本机目录投递或撤销提示。接收机的 `test run` 等待时返回 2。用 `test run --on <运行机> --fresh` 请求它重测。`aigit test install --runner local` 切回独立测试。配置、失效和查状态见 [共用测试](../multi/facts.md)。

## 测多少：一个开关

`aigit-test.mode`：

| 值 | 意思 |
|---|---|
| `off` | 不测 |
| `part`（默认） | 只测这批落地影响到的那几块 |
| `all` | 每次整套都跑 |

**怎么分块。** 仓库把测试分成几块，每块写两样：跑什么命令，它依赖哪些文件（路径通配）；以后自动算，见下面的“自动分块”。另列一组全局文件（比如 `Cargo.lock`、构建配置、测试工具本身）。这些都写在 git 的配置里，不从落地的内容里读：这次落地跑哪些检查，不由这次改动自己定。改动本来就要放松测试的（删掉测试、改松断言）照常落地；要放松的是检查本身（某块不跑、换命令），就改配置，是单独的一步，不会夹在代码改动里顺带发生。

**`part` 怎么挑。** 和上次 `part` 轮次测过的主干比，某一块依赖的文件内容变了，这一块才跑。改到了全局文件就整套跑；改到了不属于任何块的文件时，如果全部这类文件都命中 `aigit-test.ignore`（默认不配）则跳过不测，否则整套跑。`global` 和显式块 `paths` 优先于 `ignore`。仓库没分块时也是整套跑。

**按块结算：结论要有依据。** “上次测到哪个主干”只说明测试轮次走到哪，每块的结论各自要有依据：这一块的当前定义在某个主干上测出来的结果，而且之后它依赖的东西没变。定义是除文件内容外决定结果的配置：命令、`paths`、全局文件、报告通配和依赖策略（`autoBlocks`、`graphCheck`）；块测出结论时，定义的指纹随本轮状态一起记进 `state.db`（`unit_defs`）。判断集中在一处（`evidence.rs`），按一条规则：

- **缺依据就补测。** `part` 需要每个命名块的依据，`all`、`--all` 或没分块时只需要整套的依据。当前库里某个必需的块没有记录、缺少定义指纹或定义已经变化，主干没动也要核实这一块。第一次只跑 `--all` 不会建立 `part` 基线。第一次执行 `part` 时，先跑整套，再各跑一次命名块，建立各自的依据。
- **按当前模式判断是否还有工作。** 前台 `aigit test run` 直接补测。后台进程醒来时，若配置指纹变化或当前模式必需的块在 `unit_defs` 里缺当前定义，即使主干没变也有一轮要测。模式外未跑的块不会引起空转。单个块的定义指纹缺失时，其他块的有效依据仍可沿用。
- **定义指纹缺失或变化时重新建立基线。** 只有当前定义的依据齐全，才沿用二分和 JUnit 用例基线。重新建基线时，新出现的失败不怪任何落地，用例变少也不报 `tests_gone`。原来的失败、归因和挂出去的话照旧保留，通过时照常撤话。结果缓存的键里从 `v4` 起含定义指纹，旧定义下的结果不会被复用，哪怕匹配到的文件一样。读集照旧只增不减，旧定义多记的依赖只会让选块更保守。
- **全局约定照旧。** `part` 模式下改到全局文件或不属于任何块的文件，照旧只跑整套，不把每个命名块都重跑一遍：已有自己依据的命名块，结论随整套通过沿用，但它们的记录不改写（不记成在这个提交上跑过，也不拿整套的通过当它们的二分基线）；自己记着失败（含时好时坏）的块，本轮补测一次，按它自己的结果结算。整套失败时，坏着的命名块照“又测了一次仍坏”记。
- **`--all` 和 `mode=all` 只验证整套命令。** 配了 `aigit-test.cmd` 又分了块时，这种轮次只跑整套，命名块既不跑也不改写、不加失败次数，整套的失败归到同一肇事提交上已在记的命名块时，那条记录代表这次失败。若有命名块已在当前主干确认失败（当前定义在 `unit_defs` 有依据、未被上一轮留作 `unverified`，且已在当前主干直接测过或经当前主干的 `part` 轮次沿用结算），保留失败结论、不覆写成 `tests: pass` 也不推进 `last_passed`；若有未在当前主干确认的命名块失败（在 `status` 里标 `unverified: true`），或 `mode=part` 下单独跑 `--all` 而命名块尚未在当前主干核实（`part_tested` 落后于主干或有块缺当前定义），本轮按待复核处理，不写 `tests: pass`、不新写未经确认的 `tests: fail`（整套未失败时也不改写提交上已有说明）、不推进 `last_passed`，后台进程也会继续补齐 `part` 轮次。下一次 `part` 轮次不从这种轮次算起，而是和上一次 `part` 轮次测的主干比（`meta` 里的 `part_tested`），期间改到的块、缺依据的块都会核实。
- **整套失败不往新提交上盖。** `aigit-test.cmd`（`@all`）按整棵树算，坏着时主干一动它的结论就没了依据：本轮在跑完被选中的块之后主动复核一次整套，有结论才写说明。复核通过就撤掉失败；仍失败照“还坏着”记（失败次数加一，不再二分，不重复归因）；旧失败一直留在原来的提交和说明上，不转写成新提交的失败。同一轮只复核一次，攒着的多次落地合并成对最新主干的一次复核。没配 `paths` 的命名块同样按整棵树算，同样复核。
- **复核超时不算结论，下一轮再复核。** 已有失败（当前定义下未通过，不论是整套补复核、全局改动后的命名块复核，还是直接被选中的坏块）复核时超时了：记录原样保留（失败次数不加、原失败原因和输出不覆盖），复核既不复用旧的超时缓存也不把这次超时写进缓存，`aigit test run` 按没测成退出 2，`units[]` 和 `status` 的 `failures[]` 里这块标 `unverified: true`；这一轮不写 `tests: pass`，也不为它新写 `tests: fail`（别的块有确认过的失败时照写那些）。之后任何一轮（下一次落地，或手动 `aigit test run`，同一主干也算，含带 `paths` 的命名块）都会从 `meta['unverified']` 读回并真的再跑一次复核；同一主干和测试定义，后台最多自动补跑一轮。程序重启后沿用已落盘的补跑记录。额度用完后等新的主干或定义，仍可手动重跑。新加或改了定义的块第一次就超时，照普通超时算。
- 输入没变的块沿用结论：命名块依赖的文件没改，上次的结果照旧算数（坏着的照旧算“之后又测了一次仍坏”）。

**自动分块（负责人 2026-12-07 定的，分两步，均已实现）。** 每块依赖哪些文件不用手写，由两样拼起来：依赖图上，从这块测试的代码一路引用下去的文件（见 `graph.md`）；这块测试以前真跑起来时读过的文件（运行时读集）。第一步只核对；第二步由 `aigit-test.autoBlocks`（默认 `false`）打开，自动选块并进缓存键。

- **读集。** 稳定包默认不带 `aigit-readfs`（已冻结，见 `readfs.md` 与 `../release.md`；Linux 如需使用，用 `release/package.sh --with-readfs` 打包或从源码编译）。没装 `aigit-readfs` 时（`ReadFs::probe()` 探不到，命令直接原样跑、不记读集）：`autoBlocks = false` 下只按手写 `paths` 选块并用依赖图核对；`autoBlocks = true` 下因各命名块没有通过时记下的读集，按冷启动安全退回全跑。装了 `aigit-readfs`、`aigit-readfs check` 说这台机器能挂时，需要记读集的命名块经 `aigit-readfs run --dir <测试目录> --out <json> -- sh -c <命令>` 跑（二分、确认时也是），只经它的命令和 JSON 来往。默认（`autoBlocks = false`）只对配了 `paths` 的命名块挂挂载；打开 `autoBlocks = true` 后，所有命名块（含未配 `paths` 的）都记读集，`aigit-test.cmd`（`@all`）按整棵树算、仍直接原样跑，免付挂载开销。读集取 `read` 和 `stat`（构建缓存命中时源码只在 `stat` 里），只留主干树里有的文件；`missing` 里在树里某个目录下的路径也记下（以后出现了会触发重测并使缓存键失效）。存在 `state.db` 的 `read_sets` 里，块通过后记下 `read_set_at`，平时按块只增不减（一次运行看到的可能不全，少读了不删）；`aigit test run --fresh` 或定期干净重跑通过时会用当次记录替换该块的读集（关闭 `readSet` 或未装 `aigit-readfs` 时清空），让重构删掉的旧依赖不再长期残留。
- **挂不上就跳过。** 没装、`check` 不过（没有 FUSE、别的系统）、`aigit-test.readSet` 设成 `false`：命令照原样跑，不记读集，只核对依赖图。`check` 过了、真挂的时候却挂不上（`unsupported`、`mount`、`busy`，命令没跑）：这一次照原样再跑一遍，这次测试里不再试。命令跑了但没给出记录（超时被杀、卸不掉）：通过和超时照算；失败的照原样再跑一遍，免得把它自己的错算成测试失败。
- **依赖图。** 从这块手写的 `paths` 在主干树里匹配到的文件出发（`autoBlocks = true` 时同时从该块读集里存在的文件出发），沿引用一路走下去；改动前（上次测的主干）、改动后（这次测的主干）两张图都走，合起来。按名字对引用会连到别的包里的同名定义，在本仓库上从一个测试文件走下去几乎走遍整个仓库（343 个能解析的文件走到 330 个），所以只在同一个包里走（`Graph::transitive_dependencies_in_package`：包是离文件最近的、放着 `Cargo.toml`、`package.json`、`pyproject.toml` 或 `setup.py` 的目录）。跨包的依赖靠读集补。`aigit-test.graphCheck` 设成 `false` 就不看图。
- **第一步报警（`autoBlocks = false`）。** 一块真跑了（不是复用结果）之后核对一次：读集里、图上走得到的文件，主干树里有、却不在这块的 `paths` 和 `aigit-test.global` 里的，记在 `state.db` 的 `uncovered` 里，`aigit test status` 的 `alarms` 里每块一条 `uncovered` 警报（`files` 列出每个文件的 `path`、`source`（`read`、`graph` 或 `read+graph`）、`since`），由 `aigit status` 汇总。配置补上了，下一次看 `status` 警报就没了，不用重跑。只报警，不改选块、不改缓存键。打开 `autoBlocks = true` 后依赖已自动纳入，不再报 `uncovered`。
- **第二步自动选块与缓存键（`autoBlocks = true`）。**
  - **选块**：每块依赖集 = 手写的 `paths` ∪ 记下的读集（`seen` 与 `missing`）∪ 改动前后两张依赖图上走得到的包内依赖（`graphCheck = true` 时）。未配 `paths` 的命名块也按自动依赖集参与选块。
  - **安全退回全跑**：任意命名块还没有通过时记下的读集（冷启动，含未装 `aigit-readfs` 或关了 `readSet`），或者改动碰到 `aigit-graph` 标为 `unknown` 的文件（`unsupported_language`、`binary`、`parse_error`，`graphCheck = true` 时），或者改动落在全局文件 / 不属于任何块依赖集的文件上，或者主干历史被改写：安全退回全跑（冷启动时依次跑全部命名块以建立各块读集）。
  - **缓存键**：非整树模式下纳入自动依赖集内所有存在文件的模式、对象号与路径，并把自动依赖集里此刻不存在的路径单独编入缓存键（含读时不存在的文件，以后出现或再次删除都会准确失效或复用缓存）；尚未记下读集的冷启动命名块（含主干未动时刚切开 `autoBlocks`、或未装 `aigit-readfs` 的无 `paths` 块）始终按整树 OID 算键，绝不落成空依赖键；缓存版本号当时升至 `v3/<版本>`，不复用旧键（现为 `v5`，见“按块结算”）。
  - **定期干净重跑**：读集只增不减会越积越大。打开 `autoBlocks`、`readSet` 可用且当前无已知失败块时，距上次刷新达到 `aigit-test.readSetRefreshDays` 天（默认 `7`，写 `0` 关闭）或累计增量测试达到 `aigit-test.readSetRefreshRuns` 轮（默认 `50`，写 `0` 关闭）时，下一轮自动先清理测试目录里的未跟踪构建缓存（`git clean -fdx`）、置环境变量 `AIGIT_TEST_CLEAN=1`，绕过结果缓存全量重跑全部命名块，通过的块用当次新读集替换旧读集（全部通过后重置计时与计数）。
- **开销与构建目录外置。** 经挂载跑本仓库的 `cargo test`：2026-12-07 在本仓库量的（WSL2，同时有五个 agent 在编译，负载 25–56，数会抖）：构建缓存热着时整套 `cargo test` 直接跑 169 秒，经挂载 371 秒，慢了约 2.2 倍（前一轮两边都在同一处失败停下，132 对 272 秒，也是约 2 倍）；改一个文件再 `cargo build --tests` 1.8 秒对 8.9 秒。慢在构建目录 `target/` 也在测试目录里、经过挂载：测试程序和编译产物的每次读写都绕一圈用户态。**开启读集时应把构建产物目录放到挂载点外**（例如 Rust 在测试命令里设 `CARGO_TARGET_DIR=<AIGIT_DIR>/test/target`，其他语言同理；见 `readfs.md` 与 `performance/readfs.md`），源码仍经挂载正常记入读集，编译产物不再走 FUSE，耗时与直接跑基本一致；外置缓存若也要随定期干净重跑一并清理，可在命令里按 `AIGIT_TEST_CLEAN=1` 判断（如 `test -n "$AIGIT_TEST_CLEAN" && cargo clean`）。想完全省去挂载开销，把 `aigit-test.readSet` 设成 `false`。原始数据和脚本不进仓库。

## 减轻测试量

1. **攒着一起测。** 测试在跑的时候进来的落地先攒着，下一次一起测，出了问题再二分。测试次数跟着“跑一轮要多久”走，不跟着落地次数走。
2. **只测受影响的块**（`part`）。
3. **按内容复用结果。** 一块测试依赖的文件内容和以前跑过的一样，直接用以前的结果；二分时也一样。
4. **二分只跑坏掉的那一块。**
5. **构建目录留着复用。** 验证用的目录放在固定位置，整份留着当下一次的缓存。

## 坏了怎么办

失败按条目（`compile`、`test`、`block`）分别判定、找来源和对账待办，命令没跑起来（`not_run`）单独报警不算失败，详见[按失败条目归因、重跑与待办对账](test-failures.md)。块级约定如下：

- **修不好就报警。** 同一块坏着，之后又测了 3 次主干（`aigit-test.alarmAfter`，默认 3）仍然坏，记一条警报在 `aigit test status` 的 `alarms` 里（`kind` 是 `failing`）；修好后撤掉。不撤回、不挡落地，修复照常排队。
- **结果写在主干上。** 测完新的主干提交，结果随本轮状态原子持久化到 `state.db`（`pending_note_*`），再经 `git notes --ref=aigit append` 幂等追加：通过写 `tests: pass`；全为时好时坏写 `tests: flaky`；没跑起来写 `tests: 没跑起来`；有失败写 `tests: fail`、按来源提交列简短明细及结构化 `culprit: <完整提交号>` 行。进程中断后重启会自动补刷；同一提交重测结果相同不重复写。

## 单个测试和只进不退

只看每块命令的退出码时，测试坏了看得见，测试没了看不见（比如一个测试文件没挂进测试列表，从此不跑，退出码照样是 0）。配了报告后按单个测试比：

- **认得单个测试。** 每块可配 `aigit-test.block.<名字>.report`，整套可配 `aigit-test.report`（相对测试检出目录的路径通配，可多值，默认不配）。块命令跑前先清掉匹配旧文件，跑完后读匹配到的 JUnit XML 报告（认 `testsuites`、`testsuite`、`testcase` 及 `failure`、`error`、`skipped`；测试名拼成 `<classname>::<name>`，无 `classname` 时只用 `<name>`）。没配报告的块照旧只看退出码。报告缺失或解析失败时按“只看退出码”处理，不覆盖已存测试基线，在 `aigit test status` 的 `alarms` 里记 `report_error` 说明原因（下次解析正常后撤掉）。
- **和这块上一次比。** 上次通过、这次失败：走上面的“请修”，话里和 `status` 的 `failures` 都列出失败的测试名。上次通过、这次没了或被跳过：归只进不退管（块曾失败后再被删掉或跳过也照样抓出）。这次没跑的块不比，沿用上次的结果。
- **不挡落地，只让人知道。** 找到让测试消失或被跳过的那次落地（攒了多次落地或经合并提交并入时，按第一父提交线的步并深入合并提交的侧边提交复用缓存二分），给作者经 `aigit agent tell` 送一条附注（不加 `--todo`，键名 `aigit-test-gone:<块名>`，挂在那次落地改过的文件和 JUnit `file` 属性上；都没有时退回块配置里的路径/目录前缀；仍无具体路径或送不出去时留在 `aigit test status` 的 `held` 里，随警报恢复或到期一并撤掉），列出不再存在或被跳过的测试，写明“是有意删的就不用管，不是就补回来”；改名会显成一删一加，两边一起列。同时在 `aigit test status` 的 `alarms` 里记一条 `tests_gone` 警报，由 `aigit status` 汇总到总览里；保留 `aigit-test.goneDays` 天（默认 14 天）后自动不再列，测试补回通过、警报过期或块从配置移除且该目录同块已无其余未结 `tests_gone` 警报时，也会自动经 `--clear` 撤掉送出的附注，不用人确认。改动有意放松测试的照常落地，只是看得见（见上面“怎么分块”）。

## 命令

| 命令 | 做什么 |
|---|---|
| `aigit test local [--plan] [--json]` | 按工作目录实际基线选块，范围无法缩小时报告原因并停下 |
| `aigit test exec [--json] [--full <理由>] -- <命令及参数>` | 在当前目录运行指定命令并收回该次测试资源。`--full` 表示这次不[缩小范围](test-narrow.md) |
| `aigit test trim [-n] [--json]` | 清掉本工作目录 `target` 里不会再用到的[旧编译结果](test-trim.md)，`-n` 只说会清什么 |
| `aigit test install`（运行机选项见上文） | 把 `test` 登记到 `aigit.onEvent`、`aigit.status` 和 `aigit.daemon.test`，只订阅 `landed`、`main_advanced` 和 `reverted`（幂等，加 `--json` 输出 `ok`、`installed`、`changed`） |
| `aigit test uninstall` | 经 `aigit plugin remove test --on-event --status` 从 `aigit.onEvent` 和 `aigit.status`、`aigit.daemon.test` 撤掉 `test` 和共享测试的事实登记（加 `--json` 输出 `ok`、`installed`、`changed`） |
| `aigit test status [--json]` | 显示模式、登记状态、上次测过/通过的主干提交、正在跑什么、攒着没测的落地（`untested`）、已知失败（`failures`，含时好时坏）、顶层还没交出去的话（`held`）和警报（`alarms`，每项有 `kind`、`text`、`since` 及块信息；`uncovered` 另有 `files`）；未配命令时提示“没有配测试命令”。`--json` 字段契约见下节 |
| `aigit test history [提交] [--json]` | 查主干完整测试的逐轮记录，默认当前主干。见[共享记录与按需取日志](../multi/facts.md#查同一提交的每次测试) |
| `aigit test log <尝试号> [--publish] [--json]` | 核对并给出原始输出路径。远端缺日志时自动向运行机索取并下载，等待时返回 `log_pending`。运行机也可用 `--publish` 主动发布 |
| `aigit test run --on <机器> [--all] [--fresh] [--json]` | 排队测试发起时的主干，立即返回测试号。机器可填名称、机器号或其前缀 |
| `aigit test status <测试号>`、`aigit test status --on <机器>` | 查进展、结果和尝试号，或按运行机列出跨机测试 |
| `aigit test stop <测试号>` | 停止本机发起的跨机测试。同步收到运行机的结果后显示最终状态 |
| `aigit test run [--all] [--fresh] [--json]` | 前台测一次最新主干再返回（`--all` 无视 `mode` 强制整套跑；`--fresh` 这一次不用缓存的结果，`part` 下连同所有命名块一起重跑、`all`/`--all` 下重跑整套，跑出来的照样存进缓存，块通过时同时重建该块的 `read_sets`）；测试通过退出 0；测试失败退出 1；没测成退出 2（没配测试命令、`mode` 为 `off`、命令起不来，或失败的块都是超时；只要有一块真失败就算失败，退出 1）。`--json` 的输出内容不变 |
| `aigit-test on-event` | 由 aigit 调用：收到 `landed` / `main_advanced` / `reverted` 时按配置分别唤起普通测试和快速编译，然后退出 |

### `aigit test status --json` 契约

字段只加不改：

- 顶层：`ok`、`configured`、`installed`、`mode`、`main`、`last_tested`、`last_passed`、`running`、`untested`、`failures`、`held`、`alarms`、`notice`、`registration`、`notifications`。多机共享可附 `shared`，已配置且有对应结果时附 `fast`。
- `notifications[]` 含 `dir`、`key`、`main`、`block`、`culprit_commit`。仅列已投递或确认、有本机目录且已核实的失败。`aigit status` 用当前主干和归因提交核对后才显示已通知。
- `running`：后台在跑时为对象 `{"pid", "commit", "phase", "block", "started_at", "target_commit"?}`（`phase` 为 `starting`、`testing`、`bisecting` 等；`target_commit` 仅在二分/确认时给出），否则为 `null`。
- `untested`：`{"count", "commits": [...]}`。`rest_until`：正在歇时是到期的 Unix 秒，否则为 `null`。
- `failures[]`：每块一条，含 `block`、`state`（`"failing"` 或 `"flaky"`）、`since_commit`、`last_good_commit`、`culprit`（取最早来源）、`subsequent_failures`、`timed_out`、`output_tail`、`updated_at`、`items`（逐条失败明细，见[`test-failures.md`](test-failures.md)），按单个测试失败时附 `failed_tests`；未在最近测的主干上确认时附 `unverified: true`。
- `aigit test run --json` 的 `units[]` 里，复核超时或没跑起来的那块附 `unverified: true`（没跑起来另附 `not_run: true`）。
  - `culprit`：找不到或时好时坏时为 `null`；找到时为**对象** `{"commit", "change", "dir", "external"}`（`commit` 是完整提交号，`change` 与 `dir` 找不到时为 `null`，`external` 为 `true` 表示非落地提交）。
- `held[]`：`{"dir", "key", "todo", "paths", "text", "reason", "since", "block", "commit", "change"}`。
- `alarms[]` 在能确定本机目录时附 `dir`，基础字段为 `{"kind", "text", "since", "block", "subsequent_failures", "culprit_commit"}`，按种类附 `gone_tests`/`skipped_tests`/`added_tests`（`tests_gone`）或 `files: [{"path", "source", "since"}]`（`uncovered`）。`kind` 取值：`failing`、`not_run`、`report_error`、`tests_gone`、`uncovered`。

## 配置

可选的 `aigit-test.fastCmd` 和 `aigit-test.block.<名字>.fastCmd` 见[快速编译](test-fast.md)。

全部读自 git 配置，不读落地内容；不写任何配置也能运行（未配测试命令时不跑测试，`status` 给出提示）。

| 配置键 | 默认值 | 说明 |
|---|---|---|
| `aigit-test.mode` | `part` | `off`（不测）/ `part`（只测受影响的块）/ `all`（每次整套跑） |
| `aigit-test.cmd` | 无 | 整套测试命令（`sh -c`，Windows 用 git 自带 `sh.exe`） |
| `aigit-test.report` | 无 | 整套测试的 JUnit XML 报告路径通配（相对测试检出目录，可多值） |
| `aigit-test.rerun` | 无 | 整套的单条重跑命令（需配 `report`，占位符 `{class}`、`{name}`、`{file}`，见[`test-failures.md`](test-failures.md)） |
| `aigit-test.block.<名字>.cmd` | 无 | 分块测试命令；只配块、不配 `aigit-test.cmd` 时，“整套跑”会依次跑全部块 |
| `aigit-test.shareFast` | `true` | 允许本机独立仓库共用同样的 Cargo 快检，见[本机共用快检](test-fast.md#本机共用快检) |
| `aigit-test.block.<名字>.paths` | 无 | 该块依赖的路径通配（可多值，支持 `*`、`?`、`**`、`[...]`、目录前缀） |
| `aigit-test.block.<名字>.report` | 无 | 该块的 JUnit XML 报告路径通配（相对测试检出目录，可多值） |
| `aigit-test.block.<名字>.rerun` | 无 | 该块的单条重跑命令（需配同块 `report`，见[`test-failures.md`](test-failures.md)） |
| `aigit-test.block.<名字>.merge` | 无 | 可选命令前缀（如 `cargo test`、`pytest`）。同一轮选中多块共享相同前缀（无 JUnit 报告且不走 `aigit-readfs`）时合成一条命令跑；通过则全部记通过并各自缓存，失败或超时则逐块重跑以精确定位 |
| `aigit-test.global` | 无 | 全局文件路径通配（可多值）；改动命中时触发整套跑，且纳入各块内容缓存键 |
| `aigit-test.ignore` | 无 | 忽略文件路径通配（可多值）；优先级低于 `global` 和块 `paths`，仅在改到的未归类文件全部命中时跳过测试 |
| `aigit-test.timeout` | `1800` | 单次测试命令超时秒数；超时算失败、注明超时，Unix 先给进程组发 `SIGTERM` 宽限 3.5 秒（让 `aigit-readfs` 干净卸载）再 `SIGKILL` |
| `aigit-test.jobs` | 核数的一半（至少 1） | 通过环境变量 `AIGIT_TEST_JOBS` 传给测试命令，插件不额外限 CPU |
| `aigit-test.env` | 无 | 只属于这台机器的环境变量，写成 `名字=值`（可多值），运行测试命令时带上，如构建目录 `CARGO_TARGET_DIR=/data/target`。命令本身归仓库共用（见[统一设置](settings.md)），快速检查仍用自己的构建目录 |
| `aigit-test.dir` | `<AIGIT_DIR>/test/work` | 固定测试检出目录，保留未跟踪构建缓存供复用；相对路径按主仓库根目录算（裸仓库按公共目录算），各工作目录与后台进程一致 |
| `aigit-test.shadow` | `false` | 记下每次 `exec` 的输入指纹和结果，不跳过任何测试，见[影子记录](test-shadow.md) |
| `aigit-test.narrow` | `true` | `exec` 要测的范围写大了，就只测改到的包，见[自动缩小](test-narrow.md) |
| `aigit-test.trimBuilds` | `true` | `exec` 编译后清掉旧结果，见[编译后清掉旧结果](test-trim.md) |
| `aigit-test.alarmAfter` | `3` | 块失败后，再经过多少次仍失败的主干测试触发警报 |
| `aigit-test.packagesCmd` | `cargo test {packages}` | [按包选](test-local.md#按包选)时的测试命令 |
| `aigit-test.restHours` | `0` | 后台测完一轮主干后，至少歇这么多小时再测。期间的落地攒在一起，下次测最新主干，坏了再二分。`aigit test run` 不受影响，快速编译照常。`status` 的 `rest_until` 是歇到什么时候 |
| `aigit-test.goneDays` | `14` | `tests_gone` 警报在 `status` 里自动保留的天数 |
| `aigit-test.readSet` | `true` | 装了 `aigit-readfs` 且能挂时，经它跑块命令、记读集（稳定包默认不带 `aigit-readfs`；没装时直接原样跑，`autoBlocks` 下退回全跑） |
| `aigit-test.graphCheck` | `true` | 沿依赖图核对块的 `paths`（`autoBlocks = true` 时同时纳入自动依赖集并检出 `unknown` 文件） |
| `aigit-test.autoBlocks` | `false` | 自动分块第 2 步开关：按手写 `paths` ∪ 读集（含 `missing`）∪ 依赖图自动选块、算缓存键 |
| `aigit-test.readSetRefreshDays` | `7` | `autoBlocks` 开启时，距上次读集刷新超过多少天触发一次干净构建全量重跑（`0` 关闭） |
| `aigit-test.readSetRefreshRuns` | `50` | `autoBlocks` 开启时，每多少轮增量测试触发一次干净构建全量重跑（`0` 关闭） |

主干普通测试与快速编译都设置环境变量 `AIGIT_TEST_JOBS`、`AIGIT_TEST_COMMIT`、`AIGIT_TEST_BLOCK`（定期干净重跑时另设 `AIGIT_TEST_CLEAN=1`），各自一次只跑一条命令。`local` 在本工作目录设置任务数和块名。

## 状态与后台进程

- **格式校验。** `<AIGIT_DIR>/test/state.db` 使用 SQLite WAL。只有空库可以初始化。已有库必须同时匹配 `meta['format']`（当前为 `"4"`）和 `PRAGMA user_version` 里的表结构指纹。`status` 和写入入口共用这项检查，任一不符都报 `format` 并保留原库，不补表、不迁移旧数据。`status` 只在拿到 `worker.lock` 并在锁内复核后才初始化空库或把损坏库移作 `state.db.bad`，避免干扰正在运行的 worker。
- **显式修复。** `aigit setup --repair` 按警报调用 `aigit test install --repair`。插件取得现有测试锁后同时核对本机 `test/state.db` 和接收库 `test/received/state.db`，将不兼容的库及其配套文件移到同目录的 `incompatible/`，建立新库。正在运行测试时返回 `busy`。

- **测试记录。** `state.db` 存块状态（`block_state`）、逐条失败（`failures`）、已送达与暂留待办（`tells`、`held_tells`）、单个测试基线（`test_cases`）、`tests_gone` 警报及待发队列（`gone_alarms`、`pending_tells`）、读集（`read_sets`）、未覆盖文件（`uncovered`）、运行历史（`run_history`，保留 90 天）与块定义指纹（`unit_defs`）。每轮状态改动、定义指纹、`tests_gone` 队列与待写主干说明（`pending_note_*`）在同一笔 `BEGIN IMMEDIATE` 事务里原子落盘；失败待办对账在事务外持 `test/tells.lock` 进行。
- **结果缓存。** 整套、`mode=all`、历史改写和自动分块退回全跑时用整树 OID。手动分块用 `paths` 与全局文件的模式、对象号和路径。自动分块纳入自动依赖集及 `missing` 存在性，配了报告时纳入报告通配。临时报告解析失败不进缓存。缓存键还含跑测试的方式号、aigit-test 版本（`bisect.rs` 的 `CACHE_VERSION`，现为 `v6/<版本>`）和块的定义指纹。跑法或键结构改了，新程序不用旧结果。
- 每个仓库的普通测试同一时间只运行一轮，使用 `test/worker.lock`。快速编译另用 `test/fast/worker.lock`；前台 `aigit test run` 抢到 `worker.lock` 后会重新加载 git 配置再执行（避免排队等待期间配置变化时沿用旧配置、误删新块或覆写失败），释锁后若持锁期间有新落地或配置变化也会按需唤醒后台进程；进程异常退出时操作系统立即释放锁，新进程拿到锁后先按 `running` 里的记录完成上次收尾，再使用共享测试目录。
- 固定测试目录使用独立的 `.git` 加 `objects/info/alternates` 指向主仓库对象库，不占用主仓库 worktree 列表，也不受 `.git/aigit/` 路径影响。

## 测部分会漏什么

块依赖的文件写不全（测试读的数据文件、构建脚本、环境），或者一个改动影响全局（比如新加的包挡住了标准库里同名的包），`part` 会漏测。后面没有全量兜底，漏掉的要等以后有改动碰到那一块才暴露。想补，在外面定时跑一次全量（`aigit test run --all`），不给开关加第四档。
