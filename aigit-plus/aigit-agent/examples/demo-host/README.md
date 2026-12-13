# `demo-host`：外部宿主扩展协议 v1 模拟适配器示例

本目录提供一个独立可执行、无 Rust 依赖（仅 Python 3 标准库）的模拟外部宿主适配器 `aigit-agent-demo`，用于验证和回归 `aigit-agent` 外部宿主扩展协议 v1（安装、正向 hook + 回执确认、反向叫醒）。

## 文件一览

| 文件 | 用途 |
|---|---|
| `aigit-agent-demo` | 独立可执行适配器（`chmod +x`），可单独复制到任意绝对路径使用 |
| `smoke.py` | 指定 `--bin-dir` 运行隔离端到端 smoke 的脚本（临时仓库 + 隔离 HOME + 隔离 PATH） |
| `test_demo_host.py` | 适配器 `setup` / `hook` / `wake` 协议自测（含失败场景与对照） |
| `test_smoke.py` | 用临时 mock v1 二进制目录验证 `smoke.py` 自身逻辑与故障检测 |

## 显式登记与单命令装卸

用户必须在目标仓库显式登记适配器绝对路径（不加入内置名单，装卸原生 hook 不会改动该配置）：

```sh
git -C /tmp/my-repo config --local aigit-agent.host.demo.path /abs/path/to/aigit-agent-demo
```

登记后即可通过 `aigit setup` 预演、安装、检查和移除（所有演示务必在临时仓库与隔离 `HOME` 中进行）：

```sh
aigit -C /tmp/my-repo setup --only agent --dry-run   # 只读预演，不写任何文件
aigit -C /tmp/my-repo setup --only agent             # 首次安装 .demo-host/aigit-agent.json
aigit -C /tmp/my-repo setup --only agent             # 二次安装幂等（changed=false）
aigit -C /tmp/my-repo setup --only agent --check     # 只读检查配置完整性
aigit -C /tmp/my-repo setup --only agent --remove    # 卸载（不改用户的 host.demo.path 登记）
```

仅移除 `demo` 单家（保留仓库级 `aigit-agent` 登记与其他宿主）：

```sh
aigit -C /tmp/my-repo setup --host demo --remove
```

### 文件归属与私密配置保护

- 仅声明 `"scopes": ["project"]`；收到 `scope: "global"` 时返回 `ok: false` 并以非零退出码拒绝。
- 在每个工作目录仅写入独占文件 `.demo-host/aigit-agent.json`（原生 hook 命令指向登记的适配器绝对路径），并在 `<git-common-dir>/info/exclude` 维护独立的 `# aigit-agent-demo start/end` 精确忽略块 `/.demo-host/aigit-agent.json`，不忽略 `.demo-host/` 下用户自己的其他文件。
- 遇到手改/混写、符号链接或已被 Git 跟踪的 `.demo-host/aigit-agent.json` 时，`plan`/`install` 拒绝覆盖，`remove_plan`/`remove` 保留原文件且不删除。

## 子命令与模拟原生输入

### 1. `aigit-agent-demo setup`（协议第 3 条）

仅接受 `argv = ["setup"]`，stdin/stdout 单轮 JSON：

```sh
printf '{"version":1,"id":"demo","op":"plan","scope":"project","dirs":["/tmp/wt1"],"program":"/abs/path/to/aigit-agent-demo"}\n' \
  | /abs/path/to/aigit-agent-demo setup
```

正常输出包含 `version: 1`、`id: "demo"`、`ok: true`、`items`（与 `dirs` 一一对应）、`scopes: ["project"]`、`wake: {"can_wake": true, "checks_idle": true}`。

### 2. `aigit-agent-demo hook [<hook_name>]`（协议第 4 条）

模拟宿主在工作目录触发原生 hook。适配器解析输入后：
- 明确的普通 `before_tool`（`edit`、`read`、`search` 且非后台）**直接快速短路退出 0**，不启动 `aigit-agent`；
- 其余事件以 `cwd=工作目录` 启动 `aigit-agent host hook demo <适配器绝对路径>`，发送一行 `HookInput` JSON（`version: 1`、`event.host: "demo"`、`event.raw: null`、附 `wake` 与 `wake_witness.address`），按底座返回的 `reply` 渲染原生输出；
- 当底座返回 `ack: true` 时，先将原生回复写出并 `flush`，再在原连接发 `{"version":1,"written":true}\n` 并等待 `confirmed`。

原生输出约定：`Nothing` 不输出（退出 0）；非空回复输出一行 JSON：
`{"action":"context","text":"..."}` / `{"action":"deny","reason":"..."}` / `{"action":"continue","reason":"..."}`。

模拟原生输入示例：

```sh
# 1) 会话开始（携带临时 wake 收件箱地址）
printf '{"hook":"session_start","session":"demo-s1","cwd":"/tmp/wt1","source":"startup","wake_inbox":"/tmp/inbox/demo.jsonl"}\n' \
  | /abs/path/to/aigit-agent-demo hook session_start

# 2) 普通 BeforeTool 快速短路（0 次底座进程；把 AIGIT_AGENT_BIN 指向不存在路径仍退出 0）
printf '{"hook":"before_tool","session":"demo-s1","cwd":"/tmp/wt1","tool_name":"edit","tool_input":{"path":"src/a.txt"}}\n' \
  | AIGIT_AGENT_BIN=/nonexistent /abs/path/to/aigit-agent-demo hook before_tool

# 3) 进入完整判断的 BeforeTool（整文件覆写 write / 前台命令 shell / 后台调用）
printf '{"hook":"before_tool","session":"demo-s1","cwd":"/tmp/wt1","tool_name":"write","tool_input":{"path":"src/a.txt"}}\n' \
  | /abs/path/to/aigit-agent-demo hook before_tool
printf '{"hook":"before_tool","session":"demo-s1","cwd":"/tmp/wt1","tool_name":"shell","tool_input":{"command":"pytest"}}\n' \
  | /abs/path/to/aigit-agent-demo hook before_tool

# 4) 模拟文件编辑后的 AfterTool（写完文件后调用）
printf '{"hook":"after_tool","session":"demo-s1","cwd":"/tmp/wt1","tool_name":"edit","tool_input":{"path":"src/a.txt"},"ok":true}\n' \
  | /abs/path/to/aigit-agent-demo hook after_tool

# 5) 不能交的场景（replies 全部置 false，消息留待后续可交时机）
printf '{"hook":"after_tool","session":"demo-s1","cwd":"/tmp/wt1","tool_name":"edit","tool_input":{"path":"src/b.txt"},"can_reply":false}\n' \
  | /abs/path/to/aigit-agent-demo hook after_tool
printf '{"hook":"turn_end_final","session":"demo-s1","cwd":"/tmp/wt1","outcome":"normal","background":false}\n' \
  | /abs/path/to/aigit-agent-demo hook turn_end_final

# 6) 回合结束（正常带 ack，或注入断开丢回执）
printf '{"hook":"turn_end","session":"demo-s1","cwd":"/tmp/wt1","outcome":"normal","background":false,"can_continue":true}\n' \
  | /abs/path/to/aigit-agent-demo hook turn_end
printf '{"hook":"turn_end","session":"demo-s1","cwd":"/tmp/wt1","outcome":"normal","background":false,"can_continue":true,"fault":"drop_ack"}\n' \
  | /abs/path/to/aigit-agent-demo hook turn_end
```

故障注入开关：
- 断开丢回执：在原生输入传 `"fault": "drop_ack"`（写出前断开）或 `"fault": "drop_ack_after_write"`（写出后不发 `written: true`），或设置环境变量 `AIGIT_DEMO_DROP_ACK=1|after_write`。
- 指定 `aigit-agent` 路径：默认查 `PATH`，可用 `AIGIT_AGENT_BIN` 显式覆盖。

### 3. `aigit-agent-demo wake`（协议第 5 条）

仅接受 `argv = ["wake"]`，不读取也不要求内部 token，仅将唤醒内容追加写入 `address` 指定的临时 JSONL 文件（不发给任何真实宿主）：

```sh
printf '{"version":1,"id":"demo","session":"demo-s1","dir":"/tmp/wt1","address":"/tmp/inbox/demo.jsonl","text":"请处理待办"}\n' \
  | /abs/path/to/aigit-agent-demo wake
```

- `address` 可为普通临时文件绝对路径，或 JSON 字符串 `{"inbox":"/tmp/inbox/demo.jsonl","session":"demo-s1","force_outcome":"failed"|"uncertain"}`（绑定 `session` 时拒绝不匹配的会话）。
- 也可用 `AIGIT_DEMO_WAKE_OUTCOME=failed|uncertain` 注入失败或结果未知场景。

## 运行自测与真实 Smoke

```sh
# 1. 协议自测（不依赖 Rust 构建）
python3 aigit-plus/aigit-agent/examples/demo-host/test_demo_host.py -v
python3 aigit-plus/aigit-agent/examples/demo-host/test_smoke.py -v

# 2. 运行端到端测试
python3 aigit-plus/aigit-agent/examples/demo-host/smoke.py \
  --bin-dir /path/to/target/debug --json
```

`smoke.py` 会在临时目录中建立隔离仓库、工作目录、隔离 `HOME` 与临时收件箱，并用仅含 `git`/`python3`/`sh`/`env` 的最小 `PATH` 隔离真实宿主，完整演练：预演 → 两次安装 → 检查 → 接入工作目录 → 会话与普通 `BeforeTool` 短路 → 模拟编辑与不能交时机 → `ack` 与断开丢回执 → 空闲反向 `wake` → 移除单家并保护用户文件与登记。
