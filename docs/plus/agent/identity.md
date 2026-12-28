# 当前会话身份

运行 `aigit agent whoami` 查看本机、宿主、会话号和识别来源。加 `--json` 时，`machine` 是机器名，`machine_id` 是当前中心的机器号，`agent` 是可用于回复的完整地址，`host` 和 `session` 是地址的两部分。缺失的字段用 `null` 表示。

| `source` | 依据 |
| --- | --- |
| `env` | 调用者明确传入了非空的 `AIGIT_AGENT` |
| `host` | 宿主适配器直接提供了当前会话号 |
| `directory` | 宿主确认命令来自它，当前工作目录只有该宿主的一个请求正在运行 |
| `machine` | 当前只能确定机器，包括普通终端、多个候选或来源不明 |

`aigit message send` 可用 `--from-agent` 覆盖自动识别。`aigit card new` 和按当前卡操作的命令也使用这套判断。宿主的记录钩子继续以事件及已登记的会话为准，用同一种 `宿主/会话号` 格式记版本。手动运行内核的 `aigit publish` 仍按其现有约定读取 `AIGIT_AGENT`。经 `aigit agent start` 启动的会话由新宿主提供身份，父进程的 `AIGIT_AGENT` 和 `CODEX_THREAD_ID` 会在启动时清掉。

| 随包宿主 | 自动识别 | 此次验证 |
| --- | --- | --- |
| Codex | 适配器读取 `CODEX_THREAD_ID`，无需会话历史 | 隔离仓库端到端验证了识别、任务卡归属、hook 记版本、发件保存、收件箱读取和按会话回复 |
| Claude Code | 适配器没有报告当前会话或独立的 Agent 来源 | 已构建。仅验证通用 `AIGIT_AGENT` 显式身份路径 |
| Antigravity | 适配器没有报告当前会话或独立的 Agent 来源 | 已构建。仅验证通用 `AIGIT_AGENT` 显式身份路径 |
| DSH | 适配器没有报告当前会话或独立的 Agent 来源 | 已构建。仅验证通用 `AIGIT_AGENT` 显式身份路径 |

四家随包适配器都采用相同的 `current-session` 命令协议。目录回退用模拟适配器覆盖了来源确认、唯一活跃会话和多会话不确定三种情况。没有把 Claude Code、Antigravity 或 DSH 的真实运行环境验证成能提供当前会话的能力。


## 适配器接口

`aigit-agent` 对随包和仓库登记的程序调用 `current-session`。该命令无需输入，返回一行 JSON，例如 `{"version":1,"id":"codex","current_session":"<会话号>","in_agent":false}`。直接提供会话号时无需再声明 `in_agent`。Codex 的 `sessions` 继续返回原有的 `current_session` 字段，两处读取同一个来源。

适配器可以在没有会话号时用 `"in_agent":true` 声明有独立证据表明命令确实来自该宿主。此时才检查当前工作目录的请求记录，读取本机回合记录，按工作目录、宿主和仍在运行的回合筛选。目录里有活跃会话本身无法证明命令来源。已有适配器如果没有该命令，仍可通过显式身份使用。多家同时给出当前会话时，保留机器身份。
