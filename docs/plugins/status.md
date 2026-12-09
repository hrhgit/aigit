# 状态与查看

## 写给 `status` 看的话

查主干的插件（比如落地之后跑慢测试的）把结果写成主干提交上的 git notes，大家共用一个 notes 引用 `refs/notes/aigit`：

```
git notes --ref=aigit append -m "tests: pass" <主干上的提交>
```

用 `append` 而不是 `add`，几个插件写同一个提交时不会互相盖掉。`aigit status` 沿主干的第一父提交往回最多看 50 个，显示最新的一条有说明的（`main_note`：`commit` 哪个提交，`behind` 主干比它多走了几个提交，`text` 说明全文，`latest` 每个来源最后说的那一段；没有时是 `null`）。内核不读这些说明，它们只给人和 agent 看。

同一个提交上的说明是往后追加的：重测了、结果变了，就再 `append` 一段，前面的不改。`append` 在段和段之间空一行；每段第一行冒号前面的是来源（`tests: pass` 的来源是 `tests`）。`latest` 按来源各取最后一段（`source`、`text`），按说的先后排；给人看的 `status` 只说这些段的第一行，旧的不再显示。所以每段第一行用 `来源: 结果` 开头，同一个插件每次用同一个来源。

测试类插件（如 `aigit-test`）使用来源 `tests`：通过时第一行写 `tests: pass`（可带括号列块名），失败时第一行写 `tests: fail`，段内附给人看的明细行，并在有确定失败归因时附结构化 `culprit: <完整提交号>` 行（时好时坏不写 `culprit:`）。`aigit-plugin-kit::notes` 提供统一的按来源取末段与 `tests:` 段落读写实现，供测试插件写入、交叉检查和网页等插件直接读取（不再嵌套调 `aigit test status`）。

## 不起进程给 `aigit status` 报情况

登记在 `aigit.status` 里的插件，除了响应 `aigit-<名字> status --json`，还可以把同样结构的 JSON 原子写到自己数据目录下的 `.git/aigit/<名字>/status.json`（先写临时文件再 `rename` 到位）。`aigit status` 发现这个文件存在时直接读文件并按同样规则解析，不再起插件进程；文件不存在时照旧起 `aigit-<名字> status --json`。插件从 `status` 撤掉（`aigit plugin remove <名字>`）时，这个文件会一并删除。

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

`aigit plugin run` 现在就把欠着的事件送一遍。后台送事件的程序说的话在数据目录的 `plugin.log` 里。

拿掉一个插件：

```sh
aigit plugin remove <名字>
```
