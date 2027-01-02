# 接入示例宿主

在有 `aigit-agent-hook` 的临时仓库中，把本目录的 `aigit-agent-demo` 绝对路径登记成 `aigit-agent.host.demo.path`。运行 `aigit setup --project --host demo`。宿主用下面的命令报告一次请求，轮末可以看到回答。

```sh
echo '{"session":"walk-s1"}' | aigit-agent-demo hook session_start
echo '{"session":"walk-s1","prompt":"工作"}' | aigit-agent-demo hook turn_start
aigit agent say demo/walk-s1 收到没有 --when turn.end
echo '{"session":"walk-s1"}' | aigit-agent-demo hook turn_end
```

示例程序需要 Python 3。上面的命令假定它在 PATH 上。安装协议见[额外宿主](../../../../docs/plus/setup-extra-hosts.md)。

程序把通知交给 `aigit-agent-hook demo`。底座调用登记程序的 `agent-host`，从标准输入读一行 JSON，每次请求带 `v: 1` 和 `host`，回答也带 `v: 1`。

| op | 输入 | 输出 |
|---|---|---|
| read | input 为原始通知 | session、hook、events，原话和回复分别在 prompt、reply，可为 null |
| write | session、hook、text、deny、continue | out 为给宿主的原文 |

需要支持派工的宿主还可以回答 `plan`（输入 launch，返回 program、args，启动后首行输出 `{"session":"会话号"}`）、`models`（返回 complete 和 models）和 `recent`（输入 session、last，返回 recent）。记录和模型的字段见[查询接口](../../../../docs/plan-agent/interface.md#查)。
