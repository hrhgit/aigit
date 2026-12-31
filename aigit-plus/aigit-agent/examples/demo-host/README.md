# `demo-host`：外部宿主扩展协议 v1 模拟适配器示例

本目录提供一个独立可执行、无 Rust 依赖（仅 Python 3 标准库）的模拟外部宿主适配器 `aigit-agent-demo`，用于验证和回归 `aigit-agent` 外部宿主扩展协议 v1（安装、正向 hook + 回执确认、反向叫醒）。

## 文件一览

| 文件 | 用途 |
|---|---|
| `aigit-agent-demo` | 独立可执行适配器入口（`chmod +x`），与同目录 `demo_host/` 最小运行时包一并复制到任意绝对路径使用 |
| `demo_host/` | 适配器运行时模块（`common.py`、`exclude.py`、`setup.py`、`hooks.py`），仅用 Python 3 标准库 |
| `smoke.py` | 指定 `--bin-dir` 运行隔离端到端 smoke 的脚本（临时仓库 + 隔离 HOME + 隔离 PATH） |
| `demo_test_support.py` | 非运行时测试共用夹具（隔离环境、临时仓库/工作树、mock `aigit-agent` 脚本等，不供适配器运行时导入） |
| `mock_v1_bins.py` | 非运行时 mock v1 `aigit`/`aigit-setup`/`aigit-agent` 夹具，供 `test_smoke.py` 验证 `smoke.py` |
| `test_demo_host.py` | 适配器及 `demo_host/` 复制部署与 `setup` / `hook` / `wake` 协议自测（含失败场景与对照） |
| `test_demo_fastpath.py` | 普通 `before_tool` 零 `aigit-agent` 短路、异常事实、未知值与异常回复保全自测 |
| `test_demo_ownership.py` | 同路径重建工作树、git dir 独立归属证据、旧无证据修复提示与 `info/exclude` 保护回归 |
| `test_exclude_scope.py` | 跨工作树 Git 可见性、已跟踪同名路径、否定规则、等价外部规则、未闭合块与安全移除回归 |
| `test_smoke.py` | 用 `mock_v1_bins.py` 生成的临时 mock v1 二进制目录验证 `smoke.py` 自身逻辑与故障检测 |

## 显式登记与单命令装卸

用户必须在目标仓库显式登记适配器绝对路径（不加入内置名单，装卸原生 hook 不会改动该配置）：

```sh
git -C /tmp/my-repo config --local aigit-agent.host.demo.path /abs/path/to/aigit-agent-demo
```

登记后即可通过 `aigit setup` 预演、安装、检查和移除（所有演示务必在临时仓库与隔离 `HOME` 中进行）：

```sh
aigit -C /tmp/my-repo setup --only agent --project --dry-run   # 只读预演，不写任何文件
aigit -C /tmp/my-repo setup --only agent --project             # 首次安装 .demo-host/aigit-agent.json
aigit -C /tmp/my-repo setup --only agent --project             # 二次安装幂等（changed=false）
aigit -C /tmp/my-repo setup --only agent --project --check     # 只读检查配置完整性
aigit -C /tmp/my-repo setup --only agent --project --remove    # 卸载（不改用户的 host.demo.path 登记）
```

仅移除 `demo` 单家（保留仓库级 `aigit-agent` 登记与其他宿主）：

```sh
aigit -C /tmp/my-repo setup --host demo --project --remove
```

### 文件归属、独立证据与私密配置保护

- 仅声明 `"scopes": ["project"]`；收到 `scope: "global"` 时返回 `ok: false` 并以非零退出码拒绝。
- 在每个工作目录仅写入独占文件 `.demo-host/aigit-agent.json`（原生 hook 命令指向登记的适配器绝对路径），并在该工作树自己的 git 目录写入独立归属证据 `<worktree-git-dir>/aigit-agent-demo-owned.json`（绑定 `format: 1`、`host`、规范化 `worktree`、`git_dir`、`path`、`kind: "file"`、`program` 与 `sha256:` 内容摘要）。该证据随工作树删除一并消失，另建同路径工作树不会继承归属；适配器**不写入** `aigit-generated.json` 或 `aigit.generated`，不把文件交给 `aigit-disk`，确保 `aigit disk prune` 安全保留工作树。
- 识别归属只认当前工作树 git 目录中的有效独立证据，**绝不按文件内容猜归属**：
  - 遇到预存同内容文件、旧版无证据安装、安装后被篡改的配置、符号链接/非普通文件（配置、`.demo-host` 目录、证据文件或 `.git`）、已被 Git 跟踪的文件，以及损坏/未知格式/跨工作树复制/移位/宿主不匹配的证据时，`plan`、`install` 和 `check` 均以 `ok: false` 与非零码拒绝并给出可执行修复命令（核对无自定义内容后 `rm -f` 再 `aigit setup --host <id>`），避免与干净未安装状态（`check` 返回 `ok: true`、`installed: false`）混淆；
  - `plan`、`check`、`remove_plan` 严格零写入（只读 git 命令均带 `--no-optional-locks`）；
  - `remove_plan`/`remove` 只移除已证实归属的 `.demo-host/aigit-agent.json`（及空 `.demo-host` 和自身有效证据），对无证据旧文件、预置文件、篡改文件、链接与损坏证据一律原样保留并给出修复提示，不阻碍正常卸载与清理后重装。
- 跨工作树 Git 可见性与 `<git-common-dir>/info/exclude` 保护（全程复用 `git check-ignore --no-index -v -z --stdin`、`git ls-files -z`、`git worktree list --porcelain -z` 与不裁剪尾空格的 `git rev-parse`，不自建忽略规则解释器）：
  - 仅在目标工作树未被外部规则忽略时维护独立的 `# aigit-agent-demo start/end` 精确块（仅含 `/.demo-host/aigit-agent.json`），从不改动块外用户规则或其他插件块；若目标工作树已由 `.gitignore`、块外 `info/exclude`（含目录/通配符）或 `core.excludesFile` 覆盖，则不改写 `info/exclude`；
  - 遇到以下任一无法安全忽略的情形时，`plan`、`install` 和 `check` 均以 `ok: false` 与非零码拒绝且严格零写入（绝不静默成功导致生成配置被提交到主干）：
    1. 任意工作树存在当前对 Git 可见的未归属 `.demo-host/aigit-agent.json`（普通文件、符号链接或同名目录内容）；
    2. 任意工作树已跟踪（已提交或已暂存）同名路径 `.demo-host/aigit-agent.json`；
    3. `.gitignore`、`info/exclude` 或 `core.excludesFile` 存在针对 `.demo-host/aigit-agent.json` 的否定规则（如 `!/.demo-host/aigit-agent.json`），拒绝覆盖或重排；
    4. `info/exclude` 存在未闭合/重复/顺序错误的 `# aigit-agent-demo` 标记、块内含未知或被修改行，或 `info`/`info/exclude` 为符号链接等不可安全读写状态；
  - 实装时在写入任何文件前复核工作树与 `info/exclude` 状态，先写入 `info/exclude` 再写归属证据与配置（若尚未写入配置前失败则回滚新加的忽略块）；每次改写（安装、回滚与移除）仅在“重读最新文件、复核并合并本方块、原子替换”的短区间持 `<canon_common_dir>/aigit-info-exclude.lock`（与 `aigit-setup` 共用同一锁路径与 OS 锁原语，Git 查询与重算均在锁外，只读操作不建锁，锁失败/超时明确报错）；若已安装配置失去 Git 忽略，`check` 返回 `installed: false`、`plan`/`install` 自动补齐；
  - `remove_plan` 与 `remove` 复用同一只读判定：无块时原样不动（零改写），遇异常标记块或符号链接时原样保留并说明；仅当任意剩余工作树（含目录名带尾空格的工作树）中仍有仅靠本块隐藏的未跟踪路径时才保守保留该块并在 `message` 中仅列出受保护路径与原因（不输出文件内容）；若他处仅剩已跟踪或已由外部规则忽略的文件，则安全移除本块。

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
- 仅在明确无歧义的普通 `before_tool`（单一工具名为 `edit`/`read`/`search`，`tool_input`/`arguments` 缺省或为对象，无 `task_id`，且所有 `background`/`run_in_background` 严格为 `false`/`null`/缺省）时**直接快速短路退出 0**，额外 `aigit-agent`/`aigit`/`git` 进程数为 0；
- 异常或信息不足的 `before_tool`（如非布尔 `background: 0`/`"true"`、相互冲突的 `background` 标志、非对象 `tool_input`/`arguments`、冲突或非法 `tool_name`/`name`、`task_id`、未知工具名）绝不短路且不盲猜 `background=false`；冲突或非法的 `hook`/`event` 字段直接报错退出；`write` 携带全部 `path`/`file_path` 交 `aigit-agent`，写之前附上这个文件的说明，盖掉的内容在写完后说（有效路径下不附带多余占位），`after_tool` 中缺失/非布尔/冲突的 `ok`/`background` 与不完整局部读范围保持未知，不盲猜成功或整文件已读；
- 其余事件以 `cwd=工作目录` 启动 `aigit-agent host hook demo <适配器绝对路径>`，发送一行 `HookInput` JSON（`version: 1`、`event.host: "demo"`、`event.raw: null`、附 `wake` 与 `wake_witness.address`），按 `replies` 能力与 `aigit-agent` 返回的 `reply` 渲染原生输出；
- 严格校验 `aigit-agent` `ack`（须为布尔值）与 `reply` 结构：当 `ack: true` 时先将原生回复写出并 `flush`，再在原连接发 `{"version":1,"written":true}\n` 并等待 `confirmed`；若回复未知/格式异常/空内容/不被本次 `replies` 允许或写出 `stdout` 失败，绝不虚报 `written: true`，而是回发 `{"version":1,"written":false}\n`（或断开）以保全待办并以非零码退出。

原生输出约定：`Nothing` 不输出（退出 0）；非空回复输出一行 JSON：
`{"action":"context","text":"..."}` / `{"action":"deny","reason":"..."}` / `{"action":"continue","reason":"..."}`。

模拟原生输入示例：

```sh
# 1) 会话开始（携带临时 wake 收件箱地址）
printf '{"hook":"session_start","session":"demo-s1","cwd":"/tmp/wt1","source":"startup","wake_inbox":"/tmp/inbox/demo.jsonl"}\n' \
  | /abs/path/to/aigit-agent-demo hook session_start

# 2) 普通 BeforeTool 快速短路（0 次 aigit-agent 进程；把 AIGIT_AGENT_BIN 指向不存在路径仍退出 0）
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
# 1. 协议、归属保护与快速路径自测（不依赖 Rust 构建）
python3 aigit-plus/aigit-agent/examples/demo-host/test_demo_host.py -v
python3 aigit-plus/aigit-agent/examples/demo-host/test_demo_fastpath.py -v
python3 aigit-plus/aigit-agent/examples/demo-host/test_demo_ownership.py -v
python3 aigit-plus/aigit-agent/examples/demo-host/test_exclude_scope.py -v
python3 aigit-plus/aigit-agent/examples/demo-host/test_smoke.py -v

# 2. 运行端到端测试
python3 aigit-plus/aigit-agent/examples/demo-host/smoke.py \
  --bin-dir /path/to/target/debug --json
```

`smoke.py` 会在临时目录中建立隔离仓库、工作目录、隔离 `HOME` 与临时收件箱，并用仅含 `git`/`python3`/`sh`/`env` 的最小 `PATH` 隔离真实宿主，完整演练：预演 → 两次安装 → 检查 → 接入工作目录 → 会话与普通 `BeforeTool` 零进程短路 → 后台/异常 `BeforeTool` 占位与整文件 `write` 送达 → 模拟编辑与不能交时机 → `ack` 与断开丢回执 → 空闲反向 `wake` → 移除单家并验证同路径重建工作树预置同内容配置保护、不写入 `aigit-generated.json` 与重装恢复。
