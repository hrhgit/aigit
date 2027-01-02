# 这个系列拆成哪几个插件

多机归 aigit-pro，按 2026-12-10 约定拆分。所有跨机 Git 推拉由 `aigit-multi` 调度。其它程序用本机命令、引用与 [v1 JSON 接口](protocol.md) 交接，因此只需要一个地方决定主干、重试和推送节流。

## 程序与分工

| 程序 | 装在哪 | 职责 |
|---|---|---|
| `aigit-multi` | 参与同步的每台机器 | 主干合并与让路、现状单、按来源取对象、推送、通知、登录启动、状态 |
| `aigit-versions` | 共享草稿的每台机器 | 收集本机版本和落地保留清单，按对方现状单在本机发布、等待或关闭 |
| `aigit-server` | 自建 Git 远端 | [裸仓库安装、接收检查和 SSH 传输身份](server.md) |
| `aigit-max/aigit-max-kit` | 编入使用它的程序 | 远端无关的共享黑板与消息数据模型 |
| `aigit-max/aigit-board` | 需要黑板的每台机器 | [共享黑板](max.md)，通过独立事实接口传递数据 |
| `aigit-max/aigit-message` | 需要消息的每台机器 | [智能体消息](max.md)，通过独立事实接口传递数据 |
| `aigit-github` | 选用 GitHub 接入的每台机器 | [私有仓库、规则集、候选检查和查询](github.md)，代码位于 `aigit-integrations/`；目前暂停扩展 |
| `aigit-sample` | 采集或查看数据的机器 | [采样记录](../plus/sample.md)按仓库交换，保留离线采集时间 |
| `aigit-test`、`aigit-web` | 需要它们的机器 | aigit-plus 的现有插件。测试程序按配置发布或接收结论，网页从本机中心和插件读机器总览 |

`aigit-multi-kit` 是共享库，编入需要的程序，复用现状单、引用、版本、通知与本机查询。它和各插件都通过 `aigit-plugin-kit` 及命令使用本机接口。删除同步登记时，各插件独立管理自己的登记。

## 共享哪些内容

| `setup --remote` 或 `multi install` 的选项 | 主干 | 现状单和已登记事实 | 未落地版本 |
|---|---|---|---|
| `--main-only` | 是 | 否 | 否 |
| `--no-drafts` | 是 | 是 | 否 |
| `--drafts` | 是 | 是 | 是 |

普通远端初次接入默认共享草稿。`aigit github setup` 默认仅主干，明确指定 `--check` 后需要候选分支及现状单，显式 `--drafts` 才启用草稿。模式切换见 [上手](usage.md)。

只共用主干也能合并和让路。落地提交随历史到达，即便本机没收到过那一版，也能按落地提交号撤回。提前报告草稿冲突需要双方都打开版本交换。

## 装卸与升级

- 发行包带上多机程序、`aigit-message` 和已冻结的 `aigit-board`，`aigit-board` 默认不装，`release/package.sh --without-multi` 去掉它们。`multi install` 按所选能力核对本机程序，缺少所需程序会在安装时说明。
- `aigit versions uninstall` 暂停本机草稿收发，下轮现状单写 `drafts_paused`。其它机器暂存已见的改动，收到新单后按最新状态接续。`aigit versions install` 恢复。
- `aigit test install --runner local` 恢复各机单独测试。`aigit github uninstall` 撤掉本机的 GitHub 接入和检查登记。远端管理员管理服务器的钩子与规则集。
- 可执行程序独立升级。v1 的调用者检查操作名和协议号，按结构化结果处理。各程序的进程、远端连接、状态文件和安装位置见 [上手](usage.md)。

## 智能体通信

共享黑板和点对点消息由 `aigit-board` 与 `aigit-message` 提供，当前通过 `aigit-multi` 的两个事实接口交换。详细命令、合并规则和可见范围见[黑板与消息](max.md)。消息收件后经统一的 `aigit agent say` 交给本机 agent，不改变多机主干同步流程。
