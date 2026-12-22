# 共享黑板与智能体消息

`aigit-max` 是 aigit-pro 的外部插件。它提供共享键值板和指定机器的消息收件箱，不向内核增加数据或命令接口。

## 启用

每台参加共享的机器先接入同一多机远端，并启用现状单。自建裸仓库可按现有用法运行 `aigit multi install origin --no-drafts`，再运行：

```sh
aigit max setup
```

`aigit max setup` 会登记 `aigit-multi.fact.max=v1:both` 并创建本机共享状态。读黑板或收件箱前会尝试拉取最新内容，写入或发消息后会尝试推送。已有登录服务也会按自己的同步周期交换内容。若同步暂时失败，本机写入仍保留，JSON 结果会带同步错误，之后可以重试。

停止交换数据：

```sh
aigit max setup --remove
```

这只关闭该机器的事实发布和接收，不删除本机状态，也不清除其他机器已收到的内容。

## 黑板

```sh
aigit max board write task "检查同步状态"
aigit max board read task
aigit max board list
aigit max board log
aigit max board log task
aigit max board show <历史版本号>
aigit max board at <历史版本号>
aigit max board restore <历史版本号>
aigit max board delete task
```

黑板是共享键值表。每次写入或删除会推进逻辑序号。并发写同一个键时，所有机器按逻辑序号再按机器号选出同一个值。删除会作为一条记录传播，避免旧值在之后的合并中重新出现。

每次写入和删除都有不可变的历史记录，含编号、作者机器、agent、说明、父版本和内容。`log` 按新到旧列出记录，带键名时只看这个键；`show` 查看一次更新，`at` 查看该版本及其父版本合成的整张黑板。断网期间的更新会保留为并行分支，下次同步后都能在历史里看到，后续更新会同时接在各个分支后面。

`restore` 会把指定历史记录里的键值再写一次，并在新历史记录中指明来源。它不会抹掉后来写入的记录。这样恢复本身也能审阅和再次恢复。

## 直接消息

```sh
aigit multi status --json
aigit max message send <完整机器号> "请看一下共享板里的方案"
aigit max message send <完整机器号> "结果已更新" --to-agent codex/session-id
aigit max message inbox
```

收件机器号从 `aigit multi status --json` 的机器列表取得。当前会话的 `AIGIT_AGENT` 会作为发送方身份；也可用 `--from-agent` 指定。`--to-agent` 为空时发给该机器上所有 agent。收件箱列出发给本机的消息，重复读取不会删除或重复创建消息。

消息通过现状单和 Git 对象传递。发送命令会在保存后尝试同步，收件箱也会先尝试同步；收件方机器不在线时，发送方保留消息，收件方下一次同步后可以读到。消息按编号去重。

## 共享范围

这版没有按 agent、机器或工作流设置读写权限。启用 `max` 事实交换的机器都可以读到共享板及消息数据，工具只按收件机器和 agent 筛选收件箱。Git 远端的访问控制仍由远端和传输账号管理。

## 共用结构与边界

`aigit-max-kit` 只保存键值和消息模型、确定性合并规则。`aigit-max` 通过已有的 `multi-facts v1` 接口读写 Git 对象，不知道自建服务器的钩子或 GitHub API。后续增加某种远端方式时，可以复用这份结构，再把服务特有的接入方式留在独立适配插件里。

当前数据格式为 v2。遇到无法解析或不支持的格式会报错并保留原文件，旧格式不会自动转换。黑板记录和消息不会自动清理。
