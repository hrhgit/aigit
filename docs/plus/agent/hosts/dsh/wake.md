# `dsh` 叫醒闲着的会话

DSH 没有外部 hook 免口令可用的发消息命令。`hosts/dsh/` bundle 在 DSH 进程中提供仅监听本机的
TCP 入口；独立 Rust adapter `aigit-agent-dsh` 负责通过该入口交付叫醒内容，并通过 host-wire v1
把结果回给 `aigit-agent`（整体规则见 [../../wake.md](../../wake.md)）。

## 入口与协议

1. **启动监听**：bundle 在 `wire` 时经 `net.createServer` 监听 `127.0.0.1:0`（随机空闲端口），
   生成 32 字节随机十六进制口令并调用 `server.unref()`（不阻碍 `headless` 自动退出）。卸载时经
   `ctx.effect` 关闭监听；启动失败仅记警告，不影响正常 hook。
2. **随 hook 上报地址**：bundle 调用 `aigit-agent-dsh hook <event>` 时，在 stdin JSON 里附带
   `aigit_wake: {"port": <端口>, "token": "<口令>"}`。adapter 将该地址作为 host-wire v1 的 wake
   witness 交给 `aigit-agent`；无需 `aigit agent wake-token`。
3. **Adapter 到 bundle 的协议**：
   - host-wire v1 `wake` 请求带有宿主名、session、directory、保存的地址与待交付文本。
   - adapter 连上 `127.0.0.1:<port>`（连接、读、写各 3 秒超时），发一行 JSON：
     `{"token":"<口令>","session":"<session_id>","text":"<要转交的话>"}\n`。
   - bundle 限请求体 1 MiB、读超时 5 秒，校验 JSON 与口令后查 `ctx.get('agents').get(session)`：
     - 口令错、格式错、会话不在进程内或 `agent.status !== 'idle'` 时回复
       `{"ok":false,"why":"<原因>"}\n` 并关闭连接。
     - 确认 `agent.status === 'idle'` 后，同步调 `agent.followup(...)` 开新一轮，再回复
       `{"ok":true}\n` 并关闭连接。
4. **回执映射**：
   - 没有地址、地址格式错、连接失败、写出失败或收到明确的 `ok:false`，adapter 返回 host-wire
     `failed`。`aigit-agent` 保留待办，允许之后重试，并在 `aigit agent status` 的 `woken.why` 记录原因。
   - 收到完整换行结尾且字段有效的 `ok:true` 回复，adapter 返回 `delivered`。
   - 请求已写出但读回复超时、对端无回复、读错、回复缺少换行、超限、非对象 JSON、格式错误或字段重复，
     adapter 返回 `uncertain`。`aigit-agent` 保留待办并置 `wake_unconfirmed`、`due_next_turn`，翻回 `Busy`
     （记 `woken.ok = false`）；同一待办不会自动重发，之后由正常 hook（如 `turn-start` 或 `turn-end`）送出。

## 用户要做什么

把 `aigit-agent` bundle 装进对应 DSH profile（如 `web`）即可。安装入口见
[README.md 的 setup 说明](README.md#3-setup)，无需额外配置环境变量或 `aigit agent wake-token`。

## 局限

- **界面显示**：外部 `followup` 送入的话在 DSH 界面上显示为折叠的 `Execution requested`。
- **重启后的旧会话**：DSH 重启后，旧会话需先在界面重新打开并触发一次 hook，记录新的端口与口令。
- **`headless` 模式**：单轮跑完即退出，没有常驻闲置态，无法从外部叫醒。
