# aigit-max 整合包

这里收纳一组可以一起发布、也可以分别安装的多机插件：

- `aigit-board` 提供带历史记录的共享黑板，命令是 `aigit board`。
- `aigit-message` 提供跨机器消息，命令是 `aigit message`。指定支持插话的会话时，收件机通过 `aigit agent host steer` 把消息送进当前回合。其他活跃会话通过 `aigit agent tell` 接收待办。
- `aigit-max-kit` 保存两个插件共用的数据模型和合并规则，不是可执行插件。

黑板和消息各自维护配置、状态文件、锁和 `aigit-multi` 事实引用，安装一个插件不会交换另一个插件的数据。GitHub 等外部服务插件放在 `aigit-integrations/`，不放在这个整合包里。
