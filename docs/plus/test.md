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

**怎么分块。** 仓库把测试分成几块，每块写两样：跑什么命令，它依赖哪些文件（路径通配）；以后可以由依赖图自动生成，见 `crosscheck.md`。另列一组全局文件（比如 `Cargo.lock`、构建配置、测试工具本身）。这些都写在 git 的配置里，不从落地的内容里读：一个改动不能把自己要过的检查改松。

**`part` 怎么挑。** 和上次测过的主干比，某一块依赖的文件内容变了，这一块才跑。改到了不属于任何块的文件，或者改到了全局文件，整套跑；仓库没分块，也是整套跑。

## 减轻测试量

1. **攒着一起测。** 测试在跑的时候进来的落地先攒着，下一次一起测，出了问题再二分。测试次数跟着“跑一轮要多久”走，不跟着落地次数走。
2. **只测受影响的块**（`part`）。
3. **按内容复用结果。** 一块测试依赖的文件内容和以前跑过的一样，直接用以前的结果；二分时也一样。
4. **二分只跑坏掉的那一块。**
5. **构建目录留着复用。** 验证用的目录放在固定位置，整份留着当下一次的缓存。

## 坏了怎么办

- **只抓新坏的。** 这一版按块的成败比（上次通过、这次失败才算新坏；按测试名字细分留待后续）。等修复的这段时间，已知的失败不会被算到后面的落地头上。
- **找出是哪次落地。** 在上次通过之后、这次失败之间的主干第一父提交线上二分（包括 `main_advanced` 里的非落地提交），只跑坏掉的那一块。分界两边各 fresh 确认两遍（绕过缓存），结果不一致就记为“时好时坏”，不怪任何一次落地，在 `aigit test status` 里说明。
- **往前修，不撤回。** 从那次落地的 `Aigit-Change` 和 `aigit show <改动> --json` 的 `dir` 找到工作目录（改动关了也有，插件自己不记），通过 `aigit -C <目录> agent tell --key aigit-test --todo --paths-from - --text "aigit-test：…" --main <测的主干提交>` 交给它，标准输入是那次落地改过的文件（落地提交对第一父提交的差别），附上失败命令输出的最后几十行。这是要它办的事，但不插话：它再改到那些文件时，在那次工具调用的结果里说；一直没改到，等它这一轮做完时交（见 `agent/README.md` 的“送话”）。没装 `aigit-agent`（`no_agent`）、目录已经没了（`dir_gone`，`dir.gone` 是 `true`）、目录在别的机器上（`dir_remote`，`dir.gone` 是 `null`）、中心没记着目录（`dir_unknown`，比如别处用 `aigit request` 交的版本）、或怪到非落地提交时（`external_commit`），把话留在 `aigit test status` 的 `held` 里。块重新通过时用 `aigit -C <目录> agent tell --key aigit-test --clear` 撤掉（同时撤掉留存的话）。哪个插件都不自动撤回；内核的 `aigit revert` 留着，只给人手动用。
- **“请修”只对测的那个主干成立。** `--main` 写明是在哪个主干提交上测坏的。主干前进、开始测新的主干时，先给每个说过“请修”、还坏着的目录说 `aigit -C <目录> agent tell --key aigit-test --checking`：修复可能已经落地，测完之前这句话先不说，回合结束也不交。测完，这个目录的失败变了就撤掉或带着新主干重说；没变就只给 `--main <新主干>` 确认，确认不了（话没了、没装 `aigit-agent`）就重说一遍。规则见 `agent/premise.md`；测试跑多久都行，最多等 `aigit-agent.checkWait`（默认 1800 秒，和 `aigit-test.timeout` 的默认一样）。
- **修不好就报警。** 同一块坏着，之后又测了 3 次主干（`aigit-test.alarmAfter`，默认 3）仍然坏（修复迟迟不落地或修了还不行），记一条警报在 `aigit test status` 的 `alarms` 里（`kind` 是 `failing`）；修好后撤掉。别的不做：不撤回、不挡落地。
- **修复不插队。** 主干坏着不挡别人落地，修复照常排队。
- **结果写在主干上。** 每次测完，用 `git notes --ref=aigit append` 把结果（`tests: pass` / `tests: fail` 及失败块、源自哪次落地）写到测的那个主干提交上，`aigit status` 的 `main_note` 会显示。

## 命令

| 命令 | 做什么 |
|---|---|
| `aigit test install` | 把 `test` 登记到 `aigit.onEvent`（幂等，加 `--json` 输出 `ok`、`installed`、`changed`） |
| `aigit test uninstall` | 从 `aigit.onEvent` 撤掉 `test`（加 `--json` 输出 `ok`、`installed`、`changed`） |
| `aigit test status [--json]` | 显示模式、登记状态、上次测过/通过的主干提交、正在跑什么、攒着没测的落地（`untested`）、已知失败（`failures`，含时好时坏）、还没交出去的话（`held`）、警报（`alarms`）；未配命令时提示“没有配测试命令” |
| `aigit test run [--all] [--json]` | 前台测一次最新主干再返回（`--all` 无视 `mode` 强制整套跑）；测试通过退出 0；测试失败退出 1；没测成退出 2（没配测试命令、`mode` 为 `off`、命令起不来，或失败的块都是超时；只要有一块真失败就算失败，退出 1）。`--json` 的输出内容不变 |
| `aigit-test on-event` | 由 aigit 调用：收到 `landed` / `main_advanced` / `reverted` 时确保有一个后台测试进程在跑，然后马上退出 0 |

## 配置

全部读自 git 配置，不读落地内容；不写任何配置也能运行（未配测试命令时不跑测试，`status` 给出提示）。

| 配置键 | 默认值 | 说明 |
|---|---|---|
| `aigit-test.mode` | `part` | `off`（不测）/ `part`（只测受影响的块）/ `all`（每次整套跑） |
| `aigit-test.cmd` | 无 | 整套测试命令（`sh -c`，Windows 用 git 自带 `sh.exe`） |
| `aigit-test.block.<名字>.cmd` | 无 | 分块测试命令；只配块、不配 `aigit-test.cmd` 时，“整套跑”会依次跑全部块 |
| `aigit-test.block.<名字>.paths` | 无 | 该块依赖的路径通配（可多值，支持 `*`、`?`、`**`、`[...]`、目录前缀） |
| `aigit-test.global` | 无 | 全局文件路径通配（可多值）；改动命中时触发整套跑，且纳入各块内容缓存键 |
| `aigit-test.timeout` | `1800` | 单次测试命令超时秒数；超时算失败、注明超时，并终止整个子进程树 |
| `aigit-test.jobs` | 核数的一半（至少 1） | 通过环境变量 `AIGIT_TEST_JOBS` 传给测试命令，插件不额外限 CPU |
| `aigit-test.dir` | `<AIGIT_DIR>/test/work` | 固定测试检出目录，保留未跟踪构建缓存供复用 |
| `aigit-test.alarmAfter` | `3` | 块失败后，再经过多少次仍失败的主干测试触发警报 |

执行测试命令时同时设置环境变量 `AIGIT_TEST_JOBS`、`AIGIT_TEST_COMMIT`、`AIGIT_TEST_BLOCK`，一次只跑一个测试命令。

## 状态与后台进程

- 状态目录在 `<AIGIT_DIR>/test/`：SQLite（WAL 模式）`state.db` 存测试记录、分块状态、按内容哈希（整套用树 OID，分块用匹配文件及全局文件的模式+对象号+路径）的结果缓存；若数据库损坏会移作 `state.db.bad` 并重建重算。
- 同一仓库同时只有一个后台测试进程，由操作系统排他文件锁 `worker.lock` 保证；进程异常退出时操作系统立即释放锁，新进程或 `status` 能立刻认出并接手。
- 固定测试目录使用独立的 `.git` 加 `objects/info/alternates` 指向主仓库对象库，不占用主仓库 worktree 列表，也不受 `.git/aigit/` 路径影响。

## 测部分会漏什么

块依赖的文件写不全（测试读的数据文件、构建脚本、环境），或者一个改动影响全局（比如新加的包挡住了标准库里同名的包），`part` 会漏测。后面没有全量兜底，漏掉的要等以后有改动碰到那一块才暴露。想补，在外面定时跑一次全量（`aigit test run --all`），不给开关加第四档。
