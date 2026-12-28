# aigit

面向 agent 的版本管理：多个工作目录接到一个中心，改动的版本随时互相看得见，冲突早发现，做完的部分排队原子落到主干。

> aigit 目前仍是实验版本，后续升级可能包含破坏性变更。

## 安装

打包与安装流程见 [docs/release.md](docs/release.md)（直接跑 `release/package.sh` 就会自动编译，无需先跑 `cargo build --release`）：

```sh
release/package.sh
sh release/install.sh        # 以后升级用 aigit upgrade，见 docs/plus/upgrade.md
```

需要多机同步时，打包命令加上 `--with-multi`（`release/package.sh --with-multi`），再运行 `sh release/install.sh`。

## 单机上手

在已有 git 仓库目录里一条命令配好中心、插件和宿主 hook，再按需要开多个工作目录：

```sh
aigit setup
aigit connect ../w1
```

接了 agent 宿主后，改动由 hook 自动发布、落地；在终端里手动试用时，改完文件运行 `aigit publish`（让别的目录看见）或 `aigit land`（落地到主干）。

## 两台机器上手

下面用允许共享草稿的专用裸仓库。普通远端初次接入默认会交换工作目录信息和未落地的版本。只允许主分支时，两台机器都用 `--main-only`。要共用测试结论并把草稿留在本机，用 `--no-drafts`。详见 [多机上手](docs/multi/usage.md)。

```sh
# 服务器建空裸仓库
git init --bare --initial-branch=main /srv/demo.git

# 机器 1（已有仓库与初始提交；新建仓库时分支名须与远端一致，如 git init -b main；不传 --machine-name 默认用主机名）：
aigit setup --remote /srv/demo.git --machine-name laptop

# 机器 2：
git clone /srv/demo.git demo && cd demo && aigit setup --remote origin --machine-name desktop
```

自建服务器可配置 [变化通知、局域网直连与接收检查](docs/multi/server.md)。使用 GitHub 可配置 [私有仓库与候选检查](docs/multi/github.md)。各机默认独立测试，也可 [指定一台运行机](docs/multi/facts.md)。

## 文档

完整文档地图见 [docs/README.md](docs/README.md)，内核概念见 [docs/core/README.md](docs/core/README.md)。
