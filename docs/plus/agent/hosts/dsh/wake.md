# `dsh` 叫醒闲着的会话

`dsh` 没有外部 hook 进程免凭据可用的发消息命令，因此由跑在 `dsh` 进程里的桥接包 `aigit-dsh`（`aigit-plus/aigit-agent/hosts/dsh/`）提供一个仅监听本机的 TCP 入口，供 `aigit-agent` 在会话闲着时把要办的事交过去（整体规则见 `../../wake.md`）。

## 入口与协议

1. **启动监听：** 桥接在 `wire` 时通过 `net.createServer` 监听 `127.0.0.1` 的随机空闲端口（端口 `0`），生成 32 字节随机十六进制口令，并调用 `server.unref()`（不阻碍 `headless` 跑完自动退出）。插件卸载时通过 `ctx.effect` 关闭监听；如果启动监听失败，只记一条警告，不影响正常 hook。
2. **随 hook 上报地址：** 桥接每次调用 `aigit-agent hook dsh <hook>` 时，在 stdin JSON 载荷里附带 `aigit_wake: {"port": <端口>, "token": "<口令>"}`（入口未启动时不带）。Rust 侧 `Dsh::wake_address` 将该对象原样序列化为字符串交由核心按目录保存，换会话时自动清空；不需要也不会用到 `aigit agent wake-token`。
3. **单连接单请求协议：**
   - 客户端连上 `127.0.0.1:<port>`（连接、读、写各 3 秒超时），发一行 JSON：
     `{"token": "<口令>", "session": "<session_id>", "text": "<要转交的话>"}\n`
   - 桥接限制单次请求体不超过 1 MiB、读超时 5 秒，校验 JSON 与口令后，经 `ctx.get('agents').get(session)` 取活着的 `Agent`：
     - 口令不对、JSON 格式错、会话不在当前进程里，或 `agent.status !== 'idle'`（正忙）时，一律拒绝，不调用 `followup`，回一行 `{"ok": false, "why": "<中文原因>"}\n` 后关连接。
     - 确认 `agent.status === 'idle'` 后，在同一个同步调用里执行 `agent.followup({id, role: 'user', content: [{type: 'text', text}], source: {kind: 'aigit'}})` 立刻开启新一轮，回一行 `{"ok": true}\n` 后关连接。
   - 若核心未记下 `aigit_wake`（旧版桥接或入口未开），`Dsh::wake` 不发起连接，直接返回失败原因；连接失败（如 `dsh` 已退出）或收到 `ok: false` 时，核心保留空闲标记和待说的话，并在 `aigit agent status` 的 `woken.why` 里记下中文原因。

## 用户要做什么

把包含叫醒入口的 `aigit-dsh` 桥接装进对应的 `dsh` profile（如 `web`）即可，不需要额外配置环境变量，也不需要运行 `aigit agent wake-token`。

## 局限

- **界面显示样式：** 外部通过 `followup` 送进去的话在 `dsh` 界面上会显示为折叠的 `"Execution requested"`。
- **重启后的旧会话：** `agents.get(session)` 只能找到当前进程里已加载的会话；`dsh` 重启后，旧会话需要先在界面里重新打开（并触发一次 hook 记下新端口与口令）才能被叫醒。
- **`headless` 模式：** `dsh --profile headless` 一轮跑完即退出进程，不存在常驻的闲置状态，因此不会有从外面叫醒的机会。
