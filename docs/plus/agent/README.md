# `aigit-agent`：接各家 agent

面向各家 coding agent 的版本协作插件：多个工作目录接到同一个 aigit 中心，
改完文件自动记版本，发现冲突及时告诉正在改的 agent，到落地时机就排队原子落地。

`aigit-agent` 配四家随包宿主：[Claude Code](../../../aigit-plus/aigit-agent/adapters/claude/README.md)、[Codex](hosts/codex.md)、[Antigravity（`agy`）](../../../aigit-plus/aigit-agent/adapters/agy/README.md) 和 [`dsh`](hosts/dsh/README.md)。四家均为独立适配程序（`aigit-agent-claude`、`aigit-agent-codex`、`aigit-agent-agy`、`aigit-agent-dsh`），统一经[宿主适配器协议 v1](host-wire.md) 接入，`aigit-agent` 不再保留内置宿主入口或保留宿主名。
核心只经命令和 JSON 与 `aigit` 来往，不依赖内核源码，也不起常驻服务。

## 同目录多个会话

同一目录里，多个 Claude 或不同宿主可以同时干活。每个具名主会话各自登记，第一次加入时会看到同伴名单。文件只有一份，测试会互相影响，改动可能在同一次落地里进入主干。需要隔离时用 `aigit connect <目录>` 另开目录。

工具写完就记版本，可用 `aigit who <文件>` 查每次上报。自动落地会等其他会话写完这一轮。用 `aigit agent status --json` 查看各目录的 `sessions`。

## 给会话发消息

用 `aigit agent sessions --json` 查看本项目的会话号。以 Codex 为例，`session_steer` 和 `session_queue` 分别表示宿主提供插话和排队能力。是否有正在进行的回合，由宿主在发送时核实。

```sh
aigit agent steer codex <会话号> --text "先看 Windows 上的失败用例"
aigit agent queue codex <会话号> --text "这轮结束后再跑一次测试"
aigit agent note --key windows --path src/lib.rs --text "改到这个文件时留意 Windows 路径"
```

`steer` 先停下当前回合，再在原会话用这句话开始新回合。派工会话由派工程序停下并续做。加 `--turn <回合号>` 时由宿主核对要停下的回合。会话空闲、已换轮或宿主无法停下时，命令会报告原因。`queue` 把消息排到下一轮。`note` 与 `tell` 共用挂话、替换、撤回规则。自动提醒仍按文件和轮末时机交付。

用 [`aigit agent whoami`](identity.md) 查看本机、当前会话和识别来源。发消息和任务卡共用这套判断。

## 分篇地图

| 篇 | 讲什么 |
|---|---|
| [hooks.md](hooks.md) | 接进宿主、hook 时刻表、热路径开销、`aigit agent tell` 与读记录 |
| [who.md](who.md) | 查询 hook 记录到的文件修改者、前后文件内容标识和关联版本 |
| [turns.md](turns.md) | `aigit agent turns` 查看每次请求的原话、起止和结果，别的机器能看到哪些 |
| [landing.md](landing.md) | 落地原则与四个时机、同一版本不重交、成功不出声与退回只在边界说、冲突与主干并入 |
| [holds.md](holds.md) | 目录占位（`hold`）规则与回合结束统一决策表 |
| [delivery.md](delivery.md) | 不插话原则、唯一队列 `inbox.notes`、`Note::finished()` 与动态警报 |
| [premise.md](premise.md) | 话看的是哪一版：`--version`、`--main`、`--checking` 与前提判断 |
| [state.md](state.md) | 状态文件、侧车、单条读路径、损坏重建、锁、配置与 `status` |
| [context.md](context.md) | 中心级共用上下文的第一阶段命令、边界和后续注入建议 |
| [subagents.md](subagents.md) | 子 agent 唯一登记表 `session.agents`、遗忘淘汰与单遍目录定位 |
| [quota.md](quota.md) | 查模型额度和指定轮次的停止原因，宿主如何接入 |
| [launch.md](launch.md) | 指定宿主启动或续开会话，选择模型与思考强度 |
| [wake.md](wake.md) | 叫醒闲着的会话：触发、新鲜度、4 轮警报、口令与局限 |
| [hosts/README.md](hosts/README.md) | 四家随包宿主对照表（回话能力、回合判定、叫醒、前端与子 agent） |
| [host-wire.md](host-wire.md) | 外部宿主适配器协议 v1（登记、装卸、正向 hook、回执、换会话、反向叫醒与诊断） |
| [host-setup.md](host-setup.md) | 外部宿主批量装卸协议（`aigit-agent host setup`） |

## 名词对照

- **工作目录（`workdir`）**：接入中心的一个工作目录；`worktree` 仅在特指 git worktree 时用。
- **闲着（已确认／未确认）**：代码为 `IdleState::Idle { since, confirmed }`。
- **回合结束分类**：由 `outcome` 与 `background` 算出唯一的 `TurnDisposition`。
- **占位（`hold`）**：内核目录占锁（挡住主干并入）；没交出去的话代码里叫 `undelivered`，
  `status --json` 字段名保持 `"held"` 不变。
- **主干并入（`caught_up`）**：内核把主干新提交并进工作目录。
- **叫醒（`wake`）与口令（`token`）**：会话闲着时从外面开一轮把话交过去。
- **主 agent／子 agent／子 agent 的子 agent**：统一不再使用“子会话”“孙会话”。
- **快照（`Snapshot`）、局部读记录（`looklog`）、话（`Note`）、模板（`texts`）**：
  `Place` 仅指本地工作目录。
