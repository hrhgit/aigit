# 主干编译或测试失败时停下和放回

`aigit-park` 从 `aigit-test` 取得已找到来源的编译错误和稳定测试失败，算出去掉有关落地后的主干，在独立检出里检查。通过后，插件把这份内容接到主干历史末尾，其他目录可以继续落地。

## 开启

把 `aigit-park`、`aigit-test` 和 `aigit-daemon` 放在 aigit 能找到的目录。源码可用 `cargo build -p aigit-park -p aigit-test -p aigit-daemon` 构建，独立包可用 `release/package.sh --plugin park` 打包。[插件查找规则](../plugins/README.md#怎么找到插件程序)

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
- 修复沿用 `aigit-test` 的[自动安排](test-failures.md#自动安排修复)。原作者可以直接修改，换人时接手人先在自己的目录运行 `aigit park join <编号>`。有一张派修卡在做时，原卡接着做。未开启派工时，由 `aigit-test` 给作者发待办。
- 修好后提交或运行 `aigit publish` 记下版本。插件把停下的内容、接手目录和作者的修复以及主干的新进展合在一起检查，通过就放回、结清修复并放开目录。
- 编译失败时快检通过就停下，之后由主干检查运行整套测试。若新的测试失败归到停下提交，插件继续保留停放，在状态里列出失败。

放回遇到冲突、没有修好或引入新的失败时，继续停着。若停下的候选本身判不过，主干继续采用现有提交，`aigit-test` 照常通知。

## 跨机器

启用多机同步的仓库先指定一台[共享测试运行机](../multi/facts.md)。参与停放的机器都使用支持跨机停放的 `aigit-multi`、`aigit-test` 和 `aigit-park`，运行 `aigit park install`，并配置本机可用的 `fastCmd`。等各机器的停放能力随同步可见后，运行机就能停下对方的落地。涉及没有登记停放能力的机器时，仍沿用测试通知。

作者机在更新本机主干前占住有关目录。停放后台正忙时，多机同步等占位确认后再更新本机主干。作者直接修好并记下新版本，换人接手时也在来源落地的机器运行 `aigit park join <编号>`。这台机器比较三个提交，判过后放回。若作者机无法重现原错误，要等作者记下更新的版本、其他原错误判过且没有新增错误才放回。运行机随后照常复查。[具体设计](../plan-native/park.md#跨机器)

## 事先声明的接口升级

升级前在任务卡上用 `--alters` 写明约定变化。若这次落地引起编译失败并被停下，插件给报错文件最近落地的目录发待办。各目录运行 `aigit park join <编号>`，改好分到的文件后运行 `aigit publish`。插件等各目录都交齐改动，再合到最新主干复编，一起放回。

`aigit park status --json` 的 `upgrade.targets` 列出每个目录要改的文件，`waiting` 列出还在等的目录，`upgrade.unassigned` 列出找不到本机目录的文件，`tell_errors` 列出未送达的待办。

## 查看和管理

| 命令 | 用途 |
| --- | --- |
| `aigit park status [--json]` | 查看停着的落地、文件、占位、最近一次放回判定和停下后出现的测试失败。停满 24 小时会在 `aigit status` 报警。 |
| `aigit park check [--json]` | 试算并检查候选，查看当下能不能停。 |
| `aigit park join <编号>` | 把停下的内容合入当前已接入的目录，并占住目录等待放回。遇到冲突会指出相关文件。 |
| `aigit park drop <编号>` | 放弃这次放回并释放占位。原来的提交仍在 Git 历史里。 |
| `aigit park uninstall` | 撤掉自动核对和占位，结清停下后的修复交接。 |

占位由后台底座续期，底座停止后占位会到期。每次停下和放回都接在经过检查的主干上。有别的落地先到时，插件按新主干重新合并和检查。[停放设计与验收](../plan-native/park.md)
