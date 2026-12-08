# 一个完整的例子：`aigit-tell`

`docs/plugins/examples/aigit-tell` 是一个能用的小插件（Python，只用标准库，一百多行）。它做一件事：一个工作目录里的改动和别的改动撞上时，在这个目录里留一张便条 `AIGIT-CONFLICT.txt`，写明和谁、在哪些文件上撞了；撞上的地方没有了，便条拿走。在这个目录里干活的 agent 不用问 aigit，看到便条就知道。

```
$ cp docs/plugins/examples/aigit-tell ~/bin/          # 放到 PATH 上
$ aigit tell install
aigit-tell：已登记。目录里的改动撞上别的改动时，会在那个目录里留下 AIGIT-CONFLICT.txt

$ cat /work/demo/b/AIGIT-CONFLICT.txt         # 两个目录都改了 f.txt 的同一行之后
这个目录里的改动和别的改动撞上了。这个文件是 aigit-tell 写的，撞上的地方没有了它会被删掉。

- 和改动 11236e76「a 的改动」（目录 /work/demo/a）：f.txt
```

它用到了上面讲的每一样：

- **第一个参数分开处理**：`on-event` 是 aigit 叫的，`install`、`uninstall` 是人运行 `aigit tell …` 时给的，不带参数是“现在就把便条写一遍”。
- **事件只当成“该去看看了”**：收到的事件里有撞上、不撞了、落地、结束这几种，就对每个工作目录运行 `aigit -C <目录> status --json`，按现在的情况写便条或者删便条。所以同一批事件给两遍、晚到，结果都一样。
- **从改动号找到目录**：`aigit dirs --json`。
- **用 `AIGIT_EXE` 运行 aigit**。
- **安装时写配置**：`install` 把自己登记到 `aigit.onEvent`，并把便条的文件名写进 git 的 `info/exclude`，这样便条不会被算进任何人的改动。`uninstall` 把这些都拿回去。

这个例子有测试看着（验收项 78）：它坏了，aigit 的测试会不过。
