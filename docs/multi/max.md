# 共享黑板与智能体消息

`aigit-max/` 是 aigit-pro 里的整合包目录，里面的 `aigit-board` 和 `aigit-message` 是两个可以分别安装、登记和卸载的插件。它们都只通过已有的 `aigit-multi` 事实接口交换数据，不向内核增加数据或命令接口。

## 启用

每台参加共享的机器先接入同一多机远端，并启用现状单。自建裸仓库可按现有用法运行 `aigit multi install origin --no-drafts`，然后分别启用需要的插件：

```sh
aigit board setup
aigit message setup
```

两个命令分别登记 `aigit-multi.fact.board=v1:both` 和 `aigit-multi.fact.message=v1:both`，并创建各自的本机状态。读黑板或收件箱前会尝试拉取最新内容，写入或发消息后会尝试推送。已有登录服务也会按自己的同步周期交换内容。若同步暂时失败，本机写入仍保留，JSON 结果会带同步错误，之后可以重试。

停止其中一项交换：

```sh
aigit board setup --remove
aigit message setup --remove
```

这只关闭对应插件在该机器上的事实发布和接收，不删除本机状态，也不清除其他机器已收到的内容。

## 黑板

```sh
aigit board write task "检查同步状态"
aigit board read task
aigit board list
aigit board log
aigit board log task
aigit board show <历史版本号>
aigit board at <历史版本号>
aigit board restore <历史版本号>
aigit board delete task
```

黑板是共享键值表。每次写入或删除会推进逻辑序号。并发写同一个键时，所有机器按逻辑序号再按机器号选出同一个值。删除会作为一条记录传播，避免旧值在之后的合并中重新出现。

每次写入和删除都有不可变的历史记录，含编号、作者机器、agent、说明、父版本和内容。`log` 按新到旧列出记录，带键名时只看这个键；`show` 查看一次更新，`at` 查看该版本及其父版本合成的整张黑板。断网期间的更新会保留为并行分支，下次同步后都能在历史里看到，后续更新会同时接在各个分支后面。

`restore` 会把指定历史记录里的键值再写一次，并在新历史记录中指明来源。它不会抹掉后来写入的记录。这样恢复本身也能审阅和再次恢复。

## 直接消息

```sh
aigit multi status --json
aigit message send <完整机器号> "请看一下共享板里的方案"
aigit message send <完整机器号> "结果已更新" --to-agent codex/session-id
aigit message inbox
```

收件机器号从 `aigit multi status --json` 的机器列表取得。当前会话的 `AIGIT_AGENT` 会作为发送方身份，也可用 `--from-agent` 指定。`--to-agent` 为空时，收件机上所有已登记的本地 agent 都会收到同一条待办。消息插件在 `inbox` 时先保存消息，再通过 `aigit-plugin-kit` 的统一 `aigit agent tell` 接口把它交给本机 agent，不直接适配 Claude、Codex、agy 或 dsh。没有匹配的本地会话时，消息仍保留在收件箱里。

消息通过现状单和 Git 对象传递。发送命令会在保存后尝试同步，收件箱也会先尝试同步。收件方机器不在线时，发送方保留消息，收件方下一次同步后可以读到。消息按编号去重，重复打开收件箱不会创建新的消息记录。

## 共享范围

这版没有按 agent、机器或工作流设置读写权限。启用对应事实交换的机器都可以读到该插件的数据，工具只按收件机器和 agent 筛选内容。Git 远端的访问控制仍由远端和传输账号管理。

## 共用结构与边界

`aigit-max-kit` 只保存黑板和消息的数据模型、确定性合并规则。黑板和消息插件各自拥有状态文件、锁和事实引用，分别是 `refs/aigit/facts/board` 与 `refs/aigit/facts/message`。它们都不知道自建服务器的钩子或 GitHub API。GitHub 集成位于 `aigit-integrations/aigit-github`，当前暂停扩展。

当前两个状态文件都是新的独立格式。遇到无法解析或不支持的格式会报错并保留原文件，不自动把旧的合并状态拆分。黑板记录和消息不会自动清理。
