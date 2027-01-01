# 主干编译或测试失败时停下和放回

`aigit-park` 从 `aigit-test` 取得已找到来源的编译错误和稳定测试失败，算出去掉有关落地后的主干，在独立检出里检查。通过后，插件把这份内容接到主干历史末尾，其他目录可以继续落地。

## 开启

把 `aigit-park`、`aigit-test` 和 `aigit-daemon` 放在 aigit 能找到的目录。源码可用 `cargo build -p aigit-park -p aigit-test` 和 `go build ./aigit-plus/aigit-daemon` 构建，独立包可用 `release/package.sh --plugin park` 打包。[插件查找规则](../plugins/README.md#怎么找到插件程序)

`aigit setup` 默认装好底座和停放，能登记登录服务的机器不用再跑下面的 `install`。

在已接入的仓库中配置编译命令。下面是 Rust 的写法，按块检查也可以配置各块的 `fastCmd`。[快速编译](test-fast.md)

```sh
git config aigit-test.fastCmd 'cargo check --message-format=json'
git config aigit-test.cmd 'cargo test'
aigit test install
aigit daemon install
aigit park install
```

测试失败也要停时，配置全仓库的 `aigit-test.fastCmd`，并给对应的测试块配好 JUnit 报告和单条复跑命令。插件复编并单独复跑原用例，再检查候选有没有新增失败。时好时坏、未配 `rerun` 或去掉落地会引入其他失败时，主干保留现有提交。[单条复跑配置](test-failures.md#只重跑那一条rerun与-nextest-配法)

## 停着时怎么做

- 最早引入错误的落地和后续碰到同一批文件的落地会整次停下。Markdown 和生成文件（包括 `Cargo.lock`）不参与扩大范围。
- 插件占住这些落地的作者目录、已记改动碰到这些文件的目录，以及试合后会因停下而出现新错误的目录。它们保留眼下的文件和草稿。其余目录跟进主干，照常落地。
- 停下前用 `aigit fix take --by park` 接手[修复](fix.md)，放回或放弃时用 `aigit fix release --by park` 结束交接。原作者可以直接修改，换人时接手人先在自己的目录运行 `aigit park join <编号>`。有一张派修卡在做时，原卡接着做。未开启派工时，`aigit-fix` 也等作者这轮结束再交待办。
- 修好后提交或运行 `aigit publish` 记下版本。若参与目录的最新版本是后台补记，保留占位并在 `status` 报 `backfill`，等明确发布修复后再放回。插件把停下的内容、接手目录和作者的修复以及主干的新进展合在一起检查，通过就放回、结清修复并放开目录。
- 编译失败时快检通过就停下，之后由主干检查运行整套测试。若新的测试失败归到停下提交，插件继续保留停放，在状态里列出失败。

放回遇到冲突、没有修好或引入新的失败时，继续停着。若停下的候选本身判不过，主干继续采用现有提交，`aigit-test` 照常报给 `aigit-fix`。

### 放回时同一行有冲突

在 `aigit park status` 里找到编号和当前主干提交号，换到一个已经跟上主干的独立干净目录，运行状态里给出的命令。

```sh
aigit park join <编号> --resolve <完整主干提交号>
```

检查列出的文件，合好两边的内容，去掉冲突标记后运行 `aigit publish`。主干继续前进时，插件重新合并和复验。如果作者或接手人又交了新版本，按最新提示在另一个干净目录重新取出，旧目录保留原文件。

## 跨机器

启用多机同步的仓库先指定一台[共享测试运行机](../multi/facts.md)。参与停放的机器都使用支持跨机停放的 `aigit-multi`、`aigit-test` 和 `aigit-park`，运行 `aigit park install`，并配置本机可用的 `fastCmd`。等各机器的停放能力随同步可见后，运行机就能停下对方的落地。涉及没有登记停放能力的机器时，仍沿用测试通知。

作者机在更新本机主干前占住有关目录。离线卸载了停放插件，重连时还有待接入的停放，则本机等重新运行 `aigit park install` 并确认占位后再同步。停放后台正忙时，多机同步等占位确认后再更新本机主干。

在另一台机器上接手时，两边都要启用草稿同步。等本机 `aigit park status` 列出这次停放，在已跟上停放提交的目录运行 `aigit park join <编号>`。命令核对来源落地，合入停下的文件并占住目录。重复运行沿用已有接手。修好后运行 `aigit publish`，让正常同步把版本送回来源机。

接手结果的 `source` 列出机器、改动、原版本、落地和停放提交。外机版本用 `park-join-<编号>` 标签记录这些信息。来源机核对标签、接手机器和版本基线，连同本地修复合入最新主干，复验通过后由来源机放回。放回提交的 `Aigit-Park-Repair` 记录实际采用的外机改动和版本。其他机器同步到放回提交后释放占位。放回冲突在来源机用 `--resolve` 处理。

若作者机无法重现原错误，作者版本的基线要已包含出错落地，实际改到停下的文件，其他原错误判过且没有新增错误才放回。离线期间已经记下的修复也算。运行机随后照常复查。[具体设计](../plan-native/park.md#跨机器)

## 事先声明的接口升级

升级前在任务卡上用 `--alters` 写明约定变化。若这次落地引起编译失败并被停下，插件按编译报错列出适配文件。测试报告里的文件名仅用于定位测试。

本机负责放回时，会通知本机有关目录。原目录已删除或属于别的机器，作者可以直接改，也可以由其他目录运行 `aigit park join <编号>` 接手。用 `aigit publish` 交回，等版本的实际改动覆盖全部已分配文件，再合到最新主干复编，一起放回。

`aigit park status --json` 的 `waiting_paths` 列出还欠的文件，`waiting` 列出原分配目录，`upgrade.targets` 记录最初分配，`upgrade.unassigned` 列出交给最终编译核对的文件，`tell_errors` 列出未送达的待办。

## 查看和管理

| 命令 | 用途 |
| --- | --- |
| `aigit park status [--json]` | 查看停着的落地、文件、占位、最近一次放回判定和停下后出现的测试失败。停满 24 小时会在 `aigit status` 报警。 |
| `aigit park check [--json]` | 试算并检查候选，查看当下能不能停。 |
| `aigit park join <编号>` | 把停下的内容合入当前已接入的目录，并占住目录等待放回。遇到冲突会指出相关文件。 |
| `aigit park drop <编号>` | 放弃这次放回并释放占位。原来的提交仍在 Git 历史里。 |
| `aigit park uninstall` | 撤掉自动核对和占位，结清停下后的修复交接。 |

占位由后台底座续期，底座停止后占位会到期。每次停下和放回都接在经过检查的主干上。有别的落地先到时，插件按新主干重新合并和检查。[停放设计与验收](../plan-native/park.md)
