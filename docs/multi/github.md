# GitHub 私有仓库

已有 Git 远端、只需要共享主干时，`aigit setup --remote origin --main-only` 就能接入。需要通过 GitHub CLI 建仓、登记主干规则或读检查结果时使用 `aigit-github`。本项目的 `hrhgit/aigit` 只允许按负责人要求推 `main`。下文演示使用专门的示例仓库。

## 建仓和接入

默认的安装包带着它。先让 Git 和 `gh` 都能以有权限的账号访问 `github.com`。首次登录可用 `gh auth login --hostname github.com`。使用 HTTPS 且需要 Git 复用当前 `gh` 登录时，可运行 `gh auth setup-git --hostname github.com`。插件只调用当前登录，账号权限由 GitHub 管理。

在已有提交的 Git 仓库或克隆里执行，示例中的 `OWNER/demo-sync` 要替换成实际的私有仓库名。

```sh
aigit github setup OWNER/demo-sync --remote shared --create --protect -n
aigit github setup OWNER/demo-sync --remote shared --create --protect
aigit multi status
```

- 不给 `--remote` 时用 `origin`。已有地址按 Git 配置核对取送两方，支持 HTTPS、`git@github.com:OWNER/REPO.git` 和 `ssh://git@github.com/OWNER/REPO.git`。新远端采用 HTTPS。
- `-n` 读取当前账号、仓库和所需规则集，列出创建、接入和模式选择。`--create` 允许仓库不存在时在本人或组织名下创建私有仓库，已有仓库需为私有且能推送。
- `--protect` 需有仓库管理权限和可用的规则集功能。规则集名为 `aigit <主分支>`，禁止删除和非快进更新。带 `--check` 时一并要求列出的检查。已有同名规则有出入时停下，已有规则由管理员处理。其它客户端可省略 `--protect`。
- 插件可为已有 Git 仓库初始化中心。选择和规则写入 `aigit-github.binding`，接入通过 `multi install` 执行。重跑时按本次完整选项指定模式和检查。
- 默认仅主干。`--drafts` 允许现状单及草稿。`--check` 会推送候选分支，并启用现状单，省略 `--drafts` 时关闭草稿。远端需接受相应引用。远端拒收自定义引用时会报告 `refs_refused`。

## 在候选提交上跑 CI

先让项目的 CI 能响应 `aigit-check/*` 分支的推送。下面的 Rust 示例可以放在目标项目的 `.github/workflows/check.yml`，按项目需要选择运行环境和测试命令。工作流文件随项目提交，安装命令只配置同步和检查。

```yaml
name: Check candidates
on:
  push:
    branches:
      - 'aigit-check/*'
permissions:
  contents: read
jobs:
  test:
    name: ci
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v6
      - run: cargo test
```

```sh
aigit github setup OWNER/demo-sync --remote shared --protect --check ci
aigit github status --json
aigit multi status --json
```

- `--check` 可以重复，填写实际 Check Run 名。需要限制检查来自指定 GitHub App 时加 `--app-id <数字>`。每台推送机应登记同样的检查。只要求候选分支触发测试时，快进主干可复用同一提交的检查结果。
- 同步程序把待推的确切提交送往 `aigit-check/<机器号>`，由 GitHub 插件按 SHA 分页读取 Check Runs。按名字和可选的应用号筛选，每项取编号最大的一次。全部完成且 `success` 才允许推主干。缺结果或仍在跑时为 `pending`，已结束却未通过时为 `failed`。
- `aigit github status [完整提交号]` 直接读 GitHub，默认优先查待检或失败的候选，其次查本机主干。`aigit multi status` 读本机上次核对结果。合并时别人抢先推了主干，重做合并后需重新送检。首轮只有候选分支时，可重跑接入命令继续等待。
- 远端规则决定所有推送能否进入主干。单机的 `--check` 只管用该配置运行的同步程序。`aigit github uninstall [-n]` 撤掉本机的 GitHub 检查和绑定，`multi uninstall` 另管多机同步。远端规则、候选分支和工作流由仓库管理员管理。

## 验证范围

`aigit-github` 用 Go 写。`aigit-integrations/aigit-github/tests/cli.rs` 用模拟的 `gh` 和 `aigit` 检查命令、配置格式和 `multi-facts`。运行 `aigit test exec -- cargo test -p aigit-test-kit --test github`。

`aigit-pro/aigit-multi/tests/github.rs` 使用临时裸仓库、真实 Git 传输和模拟 `gh api`，覆盖权限、预演、建仓、重复接入、同名规则不符、首次送检、检查重跑、应用号不符、合并候选和并发推送。真实 GitHub 的私有仓库权限、引用策略、空仓首次推送后的默认分支和 Actions 执行都需在目标仓库确认。

接口资料见 [GitHub CLI 登录](https://cli.github.com/manual/gh_auth_login)、[Git 凭据配置](https://cli.github.com/manual/gh_auth_setup-git)、[仓库规则集](https://docs.github.com/en/rest/repos/rules)、[Check Runs](https://docs.github.com/en/rest/checks/runs) 和 [工作流触发条件](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows)。
