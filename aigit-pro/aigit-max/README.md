# aigit-max 整合包

这里收纳一组可以一起发布、也可以分别安装的多机插件：

- `aigit-board` 提供带历史记录的共享黑板，命令是 `aigit board`。
- `aigit-message` 提供跨机器消息。只有收件机配置并公布了 `aigit-message.defaultAgent` 时才能省略 `--to-agent`。未指定会话时由收件机派工新开会话。指定会话时优先向当前回合插话。没有活动回合或连不上控制服务时，支持排队的宿主可把消息排入原会话下一轮。发送方用 `aigit message status <消息号>` 核对收件机器是否已同步。
- `aigit-max-kit` 保存两个插件共用的数据模型和合并规则，不是可执行插件。

黑板和消息各自维护配置、状态文件、锁和 `aigit-multi` 事实引用，安装一个插件不会交换另一个插件的数据。GitHub 等外部服务插件放在 `aigit-integrations/`，不放在这个整合包里。
