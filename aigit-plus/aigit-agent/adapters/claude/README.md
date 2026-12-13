# Claude Code 适配器

`aigit-host-claude` 是原生事件解析、回复渲染和反向叫醒的 Rust 库。正式入口和进程实验都调用这个库。修工具判定、任务父子关系或叫醒证据时，先改本目录的实现，再用同一批事件核对两种调用方式。

| 使用方式 | 启动入口 | 负责的范围 |
|---|---|---|
| 随包交付 | [市场包](../../hosts/claude/hooks/hooks.json)的 `aigit-agent hook claude <Event>` | 十个原生事件、反向叫醒。安装、检查和卸载仍由 `aigit-setup` 负责 |
| 独立进程实验 | [Cargo 示例](examples/claude-code.rs)的 `claude-code hook <Event>` 和 `claude-code wake` | 用 [v1 协议](../../../../docs/plus/agent/host-wire.md)连接底座。没有 `setup` 子命令，发行包不包含该程序 |
| 跨语言对照 | [Python 样例](../../examples/claude-host/) | 九个事件、子任务按需查询、写出回执和只读安装核对。没有 `PostToolBatch`、自动装卸和反向叫醒 |

两个实验都用 `claude-code` 这个名字，测试各建一个临时仓库。正式宿主名 `claude` 保留。请勿同时在真实客户端给同一事件配置两个入口。

## 在仓库根目录复测

下面的命令适用于 Linux 或 WSL，需有 Git、Rust 与 Python 3。测试脚本自动准备临时仓库和隔离的用户目录，使用模拟输入。反向叫醒测试使用本机 Unix 套接字。

```sh
cargo build --locked -p aigit -p aigit-agent
cargo build --locked -p aigit-host-claude --example claude-code
cargo test --locked -p aigit-host-claude
bin="${CARGO_TARGET_DIR:-target}/debug"
agent=aigit-plus/aigit-agent
python3 "$agent/examples/claude-host/smoke_parity.py" \
  --bin-dir "$bin" --adapter "$bin/examples/claude-code" --lineage --git-mode both
python3 "$agent/adapters/claude/tests/smoke_wake.py" --bin-dir "$bin" --git-mode both
```

省略 `--adapter` 可用 Python 样例运行同一组正向回放。Cargo 采用自定义构建目录时，将 `bin` 设为含有 `aigit`、`aigit-agent` 和 `examples/claude-code` 的目录。示例从 `AIGIT_AGENT_BIN` 读取底座程序的绝对路径，未提供时按 Cargo 布局在 `examples/` 的上一级查找。

## 交接和升级

- 普通 `PreToolUse Edit` 在解析原生输入时就能返回，无需启动底座。涉及占位、整文件写入或交付消息时，由底座根据规范化事实决定行动。
- 底座需要父子证据时，适配器才读取任务元数据。缺少记录、父子矛盾或路径经过链接时报告未知。原始会话记录留在适配器。
- 要交付消息时，适配器写完原生回复并刷新输出后才确认。没有携带消息的正常放行不会结清待办。
- `switch_during_stop` 暂停旧进程，在 `current` 指向新版后用同一会话号重开并加入新待办。旧请求的 `caller_file` 与登记路径不符，底座在接触会话前拒绝它。随后新版可以交付并确认。这里核对文件身份，不能代替客户端对实际 hook 数量和安装状态的验证。
