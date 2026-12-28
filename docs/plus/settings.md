# 统一设置：`aigit settings`

归仓库的设置放在主干上的 `.aigit/config`，改一次，各机自动采用，盖过本机的同名设置。归机器的仍在各机自己的 git 配置里。为什么这样分、后面还要做什么，见[设计稿](../ideas/settings.md)。

程序是 `aigit-settings`，和 `aigit-setup` 在同一个包里。

## 看和改

```sh
aigit settings                                   # 全部设置：现在的值、归谁、本机写的有没有生效
aigit settings set aigit-bigfile.maxLines 800
aigit settings set aigit-bigfile.exclude a.lock b.lock   # 能写多条的，一次给全
aigit settings off crosscheck                    # 开关的简写，相反是 on
aigit settings unset aigit-bigfile.maxLines      # 回到默认值
```

- **归机器的**：直接写本机 git 配置，马上生效。
- **归仓库的**：在当前主干上做一个只改 `.aigit/config` 的版本，照常排队落地。不碰任何工作目录，没写完的文件不会被带进去，文件里的注释也保留。
- **先校验再落地**：各机采用不了的值不会落地。
- **两边同时改**：改的是不同的项，都会成功。改的是同一项，后到的停下并给出现在的值。
- **插件只有一个开关时**，`on`、`off` 写插件名就行。有几个就要写全名字。

也可以像普通文件一样编辑 `.aigit/config` 再落地。

**第一次改归仓库的设置时会建好这个文件。** 从那时起，仓库没写的项一律用默认值。为免一建就关掉正在用的检查和测试，这台机器上已经写着的归仓库的设置会一起放进去，并在输出里列出来。

## 文件怎么写

git 配置格式，键名和本机配置一样。

```ini
[aigit]
	preLand = buildcheck
[aigit-test]
	cmd = cargo test
[aigit-bigfile]
	maxLines = 1000
	exclude = Cargo.lock
```

- 只认主干提交里的内容，不看工作目录里还没落地的修改。
- `aigit.preLand` 列的检查，先找同一个提交里的 `.aigit/checks/<名字>.sh`，没有再找这台机器上的 `aigit-<名字>`。两处都没有就不采用。
- 有归机器的设置、由程序写的登记，或与 aigit 无关的键，整份不采用。
- 这台机器不认识的 `aigit-*` 设置保留在文件里，不算错，`aigit settings` 会列出来。

## 哪些归仓库

判断只有一句：两台机器的值不一样时，同一个改动会不会得到不同的结果。会，就归仓库。

| 来自 | 归仓库 | 归机器 |
|---|---|---|
| 内核 | `aigit.preLand`、`aigit.follow` | 机器名、作者、超时、插件目录等其余各项 |
| `aigit-bigfile` | 全部 | |
| `aigit-crosscheck` | 全部 | |
| `aigit-test` | 命令、测试块、范围、模式、超时、报警次数 | `jobs`、`dir`、`env`、读集相关 |

`aigit-test.runner` 和 `aigit-test.environment` 还由 `aigit test install --runner` 管。它们要和各机收发测试结论的登记一起换，归仓库是第二步的事。插件清单、合并规则和共享范围也在第二步。

## 各机怎么采用

`aigit setup` 登记 `aigit-setup` 收事件，并让[后台底座](../plugins/daemon.md)每分钟叫它核对一次。主干一变就读主干上的设置文件，从别的机器同步来的变化也算。

1. 设置文件、检查脚本、本机相关的键和程序版本都没变，就结束。
2. 变了就整份校验，生成 `.git/aigit/settings/<内容号>.gitconfig`，检查脚本放进 `.git/aigit/settings/checks/`。
3. 把 `.git/config` 里的 `include.path` 换成新文件，放在最后。先占 `config.lock` 写好整份再换名，和 git 自己写配置一样，中间没有缺设置的时候。

**盖过本机靠 git 自己的规则**，后读到的生效。生成的文件把归仓库的设置写全，仓库没写的填默认值。能写多条的和没有固定默认值的先写一条空值，表示前面的都不算。本机写的留在原处，不生效。之后有人又在后面写了同名的键，下次核对时把引用移回最后。

`git config --worktree` 和 `git -c` 排在更后面，盖不过。`aigit settings` 会在那一项标明。

**写坏了不换。** 解析不了或校验不过就继续用上一份，原因进 `aigit status` 的警报，主干上改好后自动恢复。删掉 `.aigit/config`，各机回到自己的配置。

## 插件怎么报出自己的设置

实现 `aigit-<名字> settings --json`，不依赖仓库，在哪里运行都给同样的回答：

```json
{"ok": true, "protocol": 1, "settings": [
  {"key": "aigit-crosscheck.tell", "scope": "repo", "type": "switch",
   "default": "true", "min": 0, "group": "交叉检查", "title": "会撞时提醒 agent"}
]}
```

| 字段 | 含义 |
|---|---|
| `key` | 配置键。中间自起的名字写 `*`，如 `aigit-test.block.*.cmd` |
| `scope` | `repo` 归仓库，`machine` 归机器 |
| `type` | `switch`、`number`、`choice`、`text`、`list`（能写多条） |
| `default` | 没设时用什么，没有就是 `null`。归仓库的开关必须写 |
| `choices` | `choice` 可选的值 |
| `min` | `number` 最小是多少 |
| `group`、`title` | 给人看的分组和说明 |

报出来就会出现在 `aigit settings` 里，设置程序不用改。没有这个命令或协议版本不认得的插件，设置照旧各机自己写。

**读配置时要认空值。** 同一个键里，空值前面写的都不算，空值自己也不算。共用库的 `config_all`、`config_regexp` 和 `config_regexp_in` 已经这样读。用 `config_regexp_opt` 的再过一遍 `drop_cleared`。
