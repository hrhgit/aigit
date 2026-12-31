# Antigravity（`agy`）适配器

`aigit-host-agy` 构建随包程序 `aigit-agent-agy`，宿主名为 `agy`。它通过 [v1 协议](../../../../docs/plus/agent/host-wire.md)向 `aigit-agent` 提供规范化事件、执行项目级与用户级装卸并处理空闲叫醒。`aigit-agent` 继续负责发布、落地、待办、交话与叫醒时机。完整安装步骤见 [Antigravity 插件包说明](../../hosts/agy/README.md)。

| 使用方式 | 启动入口 | 负责的范围 |
|---|---|---|
| 正向事件 | `aigit-agent-agy hook <Event>` | 解析 [hooks.json](../../hosts/agy/hooks.json) 登记的五个事件（`SessionStart`、`PreInvocation`、`PreToolUse`、`PostToolUse`、`Stop`），过滤普通 `PreToolUse`，按需调用 `aigit-agent host hook agy <绝对路径>`，响应 `wake_address`/`lineage` 查询，渲染回复并回报写出回执 |
| 装卸 | `aigit-agent-agy setup` | 接收 `aigit-agent` 的批量 `host setup` 请求，校验模板与独立冲突 hook，安全安装、检查或卸载项目级（`.agents/plugins/aigit-agent/`）和用户级（`~/.gemini/config/plugins/aigit-agent/`）插件 |
| 反向叫醒 | `aigit-agent-agy wake` | 通过配套 `aigit-agent wake-token --if-exists --json` 只读查询口令（缺少时不创建），按缓存端口或扫描日志定位本机 HTTP 端口，调用 `SendUserCascadeMessage` 并把不完整/超时/畸形回复报告为 `uncertain` 保留待办 |
| 停止原因 | `aigit-agent-agy stop-reason` | 从 agy CLI 日志读本轮的额度报错和重置时间，规则见[查额度和停止原因](../../../../docs/plus/agent/quota.md#停止原因字段) |

## 在仓库根目录复测

```sh
cargo test -p aigit-host-agy
cargo test -p aigit-agent --test all -- agy_events:: agy_tools:: agy_reply:: agy_e2e:: agy_wake:: host_parity_replay::
cargo test -p aigit-setup --test all -- agy_preserve:: claims:: hosts:: workdirs::
cargo test -p aigit-setup --test scale
```

## 约束与边界

- 同一事件只应保留一个生效入口（由 `aigit-agent-agy setup` 渲染的绝对路径），不要保留旧版 `aigit-agent hook agy` 或额外的独立 `hooks.json`。
- 协议版本不认识、字段非法、宿主名或范围不符时明确拒绝，不静默降级。
- 仅对本程序在生成物清单（`aigit-generated.json`）中证明归属的文件执行原地更新或卸载；项目级额外用户文件与预置同内容文件均原样保留；未纳管的旧/外部 `hooks.json`、软链接目录与 git 跟踪冲突文件均明确拒绝或备份保护。
- 反向叫醒沿用仓库级 `wake-token`（`<git-common-dir>/aigit/agent/wake-token`），启动 `agy` 时通过 `ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token)` 传入。
