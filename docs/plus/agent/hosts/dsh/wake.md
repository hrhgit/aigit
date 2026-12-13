# `dsh` 叫醒闲着的会话

`dsh` 没有外部 hook 免口令可用的发消息命令，因此由跑在 `dsh` 进程里的桥接包
`aigit-agent`（`aigit-plus/aigit-agent/hosts/dsh/`）提供一个仅监听本机的 TCP 入口，
供 `aigit-agent` 在会话闲着时把要办的事交过去（整体规则见 [../../wake.md](../../wake.md)）。

## 入口与协议

1. **启动监听**：桥接在 `wire` 时经 `net.createServer` 监听 `127.0.0.1:0`（随机空闲端口），
   生成 32 字节随机十六进制口令并调用 `server.unref()`（不阻碍 `headless` 自动退出）。
   卸载时经 `ctx.effect` 关闭监听；启动失败仅记警告，不影响正常 hook。
2. **随 hook 上报地址**：桥接每次调 `aigit-agent hook dsh <hook>` 时，在 stdin JSON 里
   附带 `aigit_wake: {"port": <端口>, "token": "<口令>"}`。`Dsh::wake_address` 按目录保存，
   换会话时清空；无需 `aigit agent wake-token`。
3. **单连接单请求协议**：
   - 客户端连上 `127.0.0.1:<port>`（连接、读、写各 3 秒超时），发一行 JSON：
     `{"token": "<口令>", "session": "<session_id>", "text": "<要转交的话>"}\n`。
   - 桥接限请求体 1 MiB、读超时 5 秒，校验 JSON 与口令后查 `ctx.get('agents').get(session)`：
     - 口令错、格式错、会话不在进程内或 `agent.status !== 'idle'` 一律拒绝，
       回 `{"ok": false, "why": "<中文原因>"}\n` 后关连接。
     - 确认 `agent.status === 'idle'` 后，同步调 `agent.followup(...)` 开新一轮，
       回 `{"ok": true}\n` 后关连接。
   - 未记下 `aigit_wake`、地址格式错、连接失败、写出失败，或收到完整换行结尾的合法 JSON 对象
     `{"ok": false, ...}\n` 明确拒绝时归 `Failed`，保留空闲状态和待办（允许重试），
     并在 `aigit agent status` 的 `woken.why` 里记下原因。
   - 收到完整换行结尾的合法 JSON 对象 `{"ok": true}\n` 时归 `Delivered`。
   - 完整写出请求后读回复超时（3 秒）维持 `Uncertain`；若对端读取后无回复关连接、发生非超时读错、
     返回缺换行或超限的半截回复、非 JSON、非 JSON 对象（如数组）或字段重复、类型不合法的回复，归 `Unconfirmed`：
     保留待办并置 `wake_unconfirmed`、`due_next_turn`、翻回 `Busy`（记 `woken.ok = false`），
     后续 `tell`、并发 `wake_dirty` 或重新空闲均不再自动重发该待办，留待下一次正常 hook
     （如 `turn-start` 或 `turn-end`）送出。

## 用户要做什么

把 `aigit-agent` 桥接装进对应的 `dsh` profile（如 `web`）即可，无需额外配置环境变量
或 `aigit agent wake-token`。

## 局限

- **界面显示**：外部 `followup` 送入的话在 `dsh` 界面上显示为折叠的 `"Execution requested"`。
- **重启后的旧会话**：`dsh` 重启后，旧会话需先在界面重新打开并触发一次 hook 记下新端口与口令。
- **`headless` 模式**：单轮跑完即退出，无常驻闲置态，不会从外面叫醒。
