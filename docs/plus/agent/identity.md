# 当前会话身份

运行 `aigit agent whoami` 查看本机、宿主、会话号和识别来源。加 `--json` 时，`machine` 是机器名，`machine_id` 是当前中心的机器号，`agent` 是可用于回复的完整地址，`host` 和 `session` 是地址的两部分。缺失的字段用 `null` 表示。

| `source` | 依据 |
| --- | --- |
| `env` | 调用者明确传入了非空的 `AIGIT_AGENT` |
| `host` | 宿主适配器直接提供了当前会话号 |
| `directory` | 宿主确认命令来自它，当前工作目录只有该宿主的一个请求正在运行 |
| `machine` | 当前只能确定机器，包括普通终端、多个候选或来源不明 |

`aigit message send` 可用 `--from-agent` 覆盖自动识别。`aigit card new` 和按当前卡操作的命令也使用这套判断。宿主的记录钩子继续以事件及已登记的会话为准，用同一种 `宿主/会话号` 格式记版本。直接运行 `aigit publish`、`aigit land`、`aigit revert` 时，命令行优先使用显式的 `AIGIT_AGENT`，未设置时询问 `aigit agent whoami --json`。空值、插件缺失或无法识别时留空。自动观察用的 `publish --agent-on-change` 沿用调用方给的身份。经 `aigit agent start` 启动的会话由新宿主提供身份，父进程的 `AIGIT_AGENT` 和各家声明的会话变量会在启动时清掉。

| 随包宿主 | 读哪个环境变量 | 验证 |
| --- | --- | --- |
| Codex | `CODEX_THREAD_ID` | 隔离仓库端到端验证了识别、任务卡归属、hook 记版本、发件保存、收件箱读取和按会话回复 |
| Claude Code | `CLAUDE_CODE_SESSION_ID` | 2026-12-28 真实会话识别正确 |
| Antigravity | `ANTIGRAVITY_ROOT_CONVERSATION_ID`，没有时用 `ANTIGRAVITY_CONVERSATION_ID` | 2026-12-28 真实会话识别正确。子会话算在主会话名下，和 hook 一致 |
| DSH | `DSH_SESSION_ID` | 2026-12-28 真实会话识别正确。子会话报的是它自己的号 |

**一家宿主里又直接启动另一家时**，外层的变量会带进来，两家都报出会话号。这时认在当前工作目录里有请求正在运行的那一家。两家都在这个目录里干活，或都不在，就保留机器身份。

[派工](../dispatch.md)的提示里写明了卡号，做完交结果不靠这套识别，报不出会话号的宿主也能用。

## 适配器接口

`aigit-agent` 对随包和仓库登记的程序调用 `current-session`。该命令无需输入，返回一行 JSON，例如 `{"version":1,"id":"codex","current_session":"<会话号>","in_agent":false,"session_env":["CODEX_THREAD_ID"]}`。直接提供会话号时无需再声明 `in_agent`。`session_env` 列出这家用来告诉命令会话号的环境变量，启动另一家宿主时照它清理。用 `aigit-host-kit` 写的适配器只需声明这些变量名。Codex 的 `sessions` 继续返回原有的 `current_session` 字段，两处读取同一个来源。

适配器可以在没有会话号时用 `"in_agent":true` 声明有独立证据表明命令确实来自该宿主。此时才检查当前工作目录的请求记录，读取本机回合记录，按工作目录、宿主和仍在运行的回合筛选。目录里有活跃会话本身无法证明命令来源。已有适配器如果没有该命令，仍可通过显式身份使用。
