# 状态与查看

## 状态快照

插件可将 `status --json` 的回答原子写到 `<git-common-dir>/aigit/<名字>/status-snapshot.json`。顶层的 `format` 为 `2`，`read_at` 是开始计算回答时的 Unix 秒，`answer` 是返回的 JSON 对象，`basis` 记下计算所依据的状态。

| `basis` 字段 | 取值 |
|---|---|
| `program` | `[绝对程序路径, [修改时间, 字节数]]`。路径解析符号链接后保存，并与现在按插件查找规则选中的程序核对 |
| `env` | 名字以 `GIT_CONFIG` 开头的环境变量，以及 `HOME`、`XDG_CONFIG_HOME`，只记录已设置的值 |
| `refs` | `refs/` 开头的完整引用名到对象号的映射。无法解析时为 `null` |
| `files` | 文件绝对路径到 `[修改时间, 字节数]` 的映射，含 Git 读过的配置文件。文件不存在时为 `null` |
| `locks` | 数组。每项含锁文件的绝对路径 `path` 和可空的协调锁路径 `probe_guard` |

修改时间用 Unix 纳秒。探测锁使用已有文件，探测完成即释放。若设置了协调锁，探测已有的锁文件期间须先持有协调锁。两个文件都不存在时视为无锁。

快照超过 60 秒、时间在未来、格式不支持、数据损坏或依据对不上时，读者运行插件命令。`AIGIT_NO_SNAPSHOT` 设为非空时直接运行命令。插件用 `aigit-plugin-kit::snapshot::answer` 写入，其他程序可用 `snapshot::read` 读取。`aigit status` 按同一格式独立核对。字段只加不改。

## 安装时修复

插件的 `status --json` 可以在警报上声明 `"repair":"install"`，表示当前状态阻碍插件工作，可由插件自己的 `install --repair --json` 恢复。即使读取状态失败，插件也可随错误返回这条警报和登记情况。`setup --check` 会报告问题，普通安装提示修复，显式 `setup --repair` 才调用修复命令。插件在返回值的 `preserved` 数组列出原文件移入的目录。

## 文字分组与投递记录

工作目录里的 `aigit status` 先给本目录状态和警报，再给主干摘要与中心警报。本目录与中心两组各取每个插件的前 3 条首行。其他目录只报总数。`--all` 或裸中心列出各目录全部警报，目录重名时显示路径。`--no-plugins` 仍读取 git notes。插件出错、队列和分支对齐异常始终可见。

`--json` 的 `plugins[]` 完整保留 `alarms`、`held` 与计数，插件给出 `notifications` 数组时原样附上。测试插件每份投递记录含 `dir`、`key`、`block`、`main` 和 `culprit_commit`。只有插件查询成功、最新 `tests: fail` 在当前主干、该记录的 `main` 与主干相同，且 `culprit_commit` 命中这段说明的 `culprit: <完整提交号>` 时，文字才标明该目录哪些块已通知。投递记录表示 agent 已接收或确认待办，阅读状态由 agent 管理。

## 写给 `status` 看的话

查主干的插件（比如落地之后跑慢测试的）把结果写成主干提交上的 git notes，大家共用一个 notes 引用 `refs/notes/aigit`：

```
git notes --ref=aigit append -m "tests: pass" <主干上的提交>
```

用 `append` 而不是 `add`，几个插件写同一个提交时不会互相盖掉。`aigit status` 沿主干的第一父提交往回最多看 50 个提交，按来源各自往回找最新的一段（新提交上别的来源的说明不会盖掉较早提交上本来源的说明）：`main_note` 顶层给出最新有说明的提交（`commit`、`behind`、`text` 全文），`latest` 列出每个来源各自最新的一段，每项带 `source`、`outcome`、`text`、`commit`、`behind`；没有说明时是 `null`。内核不读这些说明，它们只给人和 agent 看。

同一个提交上的说明是往后追加的：重测了、结果变了，就再 `append` 一段，前面的不改。每段整行开头用 `来源: ` 开头（例如 `tests: pass` 的来源是 `tests`），正文里的冒号不算新来源；一段里面有空行时，没有来源前缀的后续段落归到前一个来源，不会变成空来源覆盖别人的段落。`latest` 按来源各取最后一段，并从首行冒号后的结构化结论词认出 `outcome`（`pass`、`ok`、`flaky`、`fail`，不认识或无来源前缀时为 `null`，不靠正文措辞去猜）。默认文字只说这些段的第一行（`--all` 或裸中心另列失败正文首段，最多 5 行，超出时指向 git notes）：落在当前主干（`behind == 0`）上的说明照报；较早提交（`behind > 0`）上的说明只在结构化结论是 `fail` 时显示，标明“非当前主干”并写清之后还有几个提交未测（`tests` 来源）或无新说明；`pass`、`ok`、`flaky` 或无失败结论的旧说明不再在主干前进后常驻，旧的失败也被更新结果盖掉（`--json` 的 `main_note.latest` 仍保留各来源最新一段）。所以每段第一行用 `来源: 结果` 开头，同一个插件每次用同一个来源。

测试类插件（如 `aigit-test`）使用来源 `tests`：通过时第一行写 `tests: pass`（可带括号列块名），全为时好时坏时第一行写 `tests: flaky（时好时坏，不怪任何落地）`，失败时第一行写 `tests: fail`，段内附给人看的明细行，并在有确定失败归因时附结构化 `culprit: <完整提交号>` 行（时好时坏不写 `culprit:`）。`aigit-plugin-kit::notes` 提供统一的按来源取末段与 `tests:` 段落读写实现，供测试插件写入、交叉检查和网页等插件直接读取（不再嵌套调 `aigit test status`）。

## 不起进程给 `aigit status` 报情况

登记在 `aigit.status` 里的插件仍响应 `aigit-<名字> status --json`。快照可用时 `aigit status` 直接读取，否则照常运行插件命令。旧的 `status.json` 不再读取或清理。

插件报给 `aigit status` 的 `alarms` 遵守 `conventions.md` 的两条规则：内核转述警报时会冠上插件名（`aigit-<名字>：`），`alarms[].text` 里不再写插件自己的名字；`alarms[].dir` 只指本机中心的工作目录，别处机器上的位置改给 `machine` + `path`。

## 看插件的情况

```
$ aigit plugin ls
落地前问 aigit-log
有事件时告诉 aigit-log
有事件时告诉 aigit-tell
问情况 aigit-test
```

加 `--json` 能看到每个程序在哪个点（`point`：`pre-land`、`on-event`、`status`），找到的位置（`path`，登记时记下的那个），找不到的原因（`problem`），被告诉事件的程序还有多少个事件没送到（`behind`），上次为什么没接住（`failed`：从哪个序号起、什么时候、连着几次、它说了什么）。

要列出“装了哪些能问情况的插件”，读 `point` 是 `status` 的那几行，不用自己记一份插件名单。

`aigit plugin run` 现在就把欠着的事件送一遍。后台送事件的程序说的话在数据目录的 `plugin.log` 里，一行一条 JSON，用 `aigit logs --level info` 看（见 [logs.md](logs.md)）。

拿掉一个插件：

```sh
aigit plugin remove <名字>
```
