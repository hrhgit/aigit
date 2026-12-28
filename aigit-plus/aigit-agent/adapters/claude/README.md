# Claude Code 适配器

`aigit-host-claude` 构建随包程序 `aigit-agent-claude`，宿主名为 `claude`。它通过 [v1 协议](../../../../docs/plus/agent/host-wire.md)向 `aigit-agent` 提供事实、执行操作和报告结果。`aigit-agent` 负责发布、落地、待办和交付确认。安装步骤见[Claude Code 使用说明](../../hosts/claude/README.md)。

| 使用方式 | 启动入口 | 负责的范围 |
|---|---|---|
| 正向事件 | `aigit-agent-claude hook <Event>` | 解析[市场包](../../hosts/claude/hooks/hooks.json)登记的十个事件，按需调用 `aigit-agent host hook claude <绝对路径>`，渲染回复并回执 |
| 装卸 | `aigit-agent-claude setup` | 接收 `aigit-agent` 的批量请求，核对市场和缓存，安装、检查或卸载项目与用户范围的配置 |
| 反向叫醒 | `aigit-agent-claude wake` | 按 `aigit-agent` 请求核对本机会话并报告投递结果 |
| 跨语言对照 | [Python 样例](../../examples/claude-host/) | 九个事件、子任务按需查询、写出回执和只读安装核对。没有 `PostToolBatch`、自动装卸和反向叫醒 |

`claude-code` 仅供 Python 样例使用。两种适配器在独立临时仓库中回放，真实客户端的同一事件只应配置一个入口。

## 在仓库根目录复测

下面的命令适用于 Linux 或 WSL，需有 Git、Rust 与 Python 3。测试脚本自动准备临时仓库和隔离的用户目录，使用模拟输入。反向叫醒测试使用本机 Unix 套接字。

```sh
cargo build --locked -p aigit -p aigit-agent -p aigit-host-claude -p aigit-setup
cargo test --locked -p aigit-host-claude
bin="${CARGO_TARGET_DIR:-target}/debug"
agent=aigit-plus/aigit-agent
python3 "$agent/examples/claude-host/smoke_parity.py" \
  --bin-dir "$bin" --lineage --git-mode both
python3 "$agent/adapters/claude/tests/smoke_wake.py" --bin-dir "$bin" --git-mode both
```

`smoke_parity.py` 默认比较随包程序和 Python 样例。`--adapter` 只替换样例一侧，指定的程序须实现 `claude-code` 身份。随包程序默认在同目录找 `aigit-agent`，测试时可用 `AIGIT_AGENT_BIN` 指定 `aigit-agent` 的绝对路径。

## 交接和升级

- 普通 `PreToolUse Edit` 在解析原生输入时就能返回，无需启动 `aigit-agent`。涉及占位、整文件写入或交付消息时，由 `aigit-agent` 根据规范化事实决定行动。
- `aigit-agent` 需要父子证据时，适配器才读取任务元数据。缺少记录、父子矛盾或路径经过链接时报告未知。原始会话记录留在适配器。
- 要交付消息时，适配器写完原生回复并刷新输出后才确认。没有携带消息的正常放行不会结清待办。
- `switch_during_stop` 暂停旧进程，在 `current` 指向新版后用同一会话号重开并加入新待办。旧请求的 `caller_file` 与登记路径不符，`aigit-agent` 在接触会话前拒绝它。随后新版可以交付并确认。这里核对文件身份，不能代替客户端对实际 hook 数量和安装状态的验证。
