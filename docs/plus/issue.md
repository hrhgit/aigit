# 问题记录：`aigit issue`

把发现但当次不修的问题，和干活时因为缺功能绕了路的需求，按统一写法记进仓库，各台机器共用。问题就是主干上的普通文件，写法见[问题记录](../issues/README.md)，不装插件也能看、能改。

## 命令

```sh
aigit issue list [--area <哪一块>] [--kind bug|need] [--all] [--main]
aigit issue new <英文短名> --area … --title … --what … [--repro …] [--impact …] [--cause …] [--from <候选号>]
aigit issue new <英文短名> --kind need --area … --title … --what … --want … [--impact …]   # 需求
aigit issue seen <名字>                       # 又碰到了，补一行时间、机器和提交
aigit issue close <名字> "<怎么修的>" [--as wontfix|duplicate]
aigit issue skip <候选号>                     # 不值得记，不再提
aigit issue report <名字> [--full]            # 整理给别的项目，只打印不发送
```

- **`new`、`seen`、`close` 都改当前工作目录里的文件，** 随这次改动一起提交和落地。所以修复被撤回时，状态也跟着退回。
- **需求用 `--kind need`，** 必须写 `--want`，故障不写。查相近、`seen`、`close` 都和故障一样。JSON 每条带 `kind`，文件里没写的算 `bug`。
- **`new` 写完就列出相近的几条，** 按同一块没解决的，或用词差不多的找。是不是同一件由写的人判断。
- **名字写其中一段就行，** 对得上几条时停下让人写全。
- **`list` 顺带指出写法不对的文件，** 不动它们。`--main` 看主干上的，不看当前目录。
- **`report` 默认略去代码块和看得出的绝对路径，** 加上 aigit、git 和系统的版本。认不全，发之前要人看一遍。

以上命令装了程序就能用，不用登记。

## 自动收集

`aigit setup` 默认启用。用 `aigit settings off issue` 停用，记下的问题都留着。

后台底座每十分钟收集一次登记在 `aigit.status` 里的插件状态。同名插件每轮只问一次。有[有效快照](../plugins/status.md)就直接读，其余并行查询，沿用 `aigit status` 的摘要模式，同时读取测试插件的 `failures`。以下三种情况会成为候选。

| 收什么 | 什么时候算 |
|---|---|
| 时好时坏的测试 | `aigit-test` 判定后马上算 |
| 警报 | 一周内出现三次，或者挂了一天以上。同一次警报只算一次 |
| 插件答不上自己的情况 | 一周内坏三次，或者坏了一天以上 |

- **只提候选，不自己建问题。** 候选列在 `aigit issue list` 和网页上。
- **候选合成一条警报放进 `aigit status`，给人看，** 记下或略过就消失。不交给正在干活的 agent，这些事多半和它手上的无关（负责人 2027-01-02 定，原来在落地后交给它）。自己这条警报不再算成候选。
- 三十天没再出现的候选自动去掉。候选只在本机，不同步。

## 设置

都归仓库，见[统一设置](settings.md)。

| 配置键 | 默认值 | 说明 |
|---|---|---|
| `aigit-issue.dir` | `docs/issues` | 问题放在仓库的哪个目录 |
| `aigit-issue.collect` | `true` | 自动攒候选 |

## 网页

`aigit web start` 后打开“问题记录”，看主干上的问题和本机的候选，可以按状态、故障或需求、模块和文字筛选。只看不改。网页经 `aigit issue list --all --main --json` 取数，没装这个插件时说明原因。

## 自带的 skill

[`skills/aigit-issue`](../../skills/aigit-issue/SKILL.md) 告诉 agent 什么时候记、怎么记、修好后怎么了结。安装包把它和 `aigit` 的 skill 一起装进各家 agent。只装单独的插件包时，skill 在包里的 `skill/` 目录，要自己复制。
