# aigit

面向 agent 的版本管理：多个工作目录接到一个中心，改动的版本随时互相看得见，冲突早发现，做完的部分排队原子落到主干。

## 安装

打包与安装流程见 [docs/release.md](docs/release.md)（直接跑 `release/package.sh` 就会自动编译，无需先跑 `cargo build --release`）：

```sh
release/package.sh
sh release/install.sh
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

通过一个普通 git 远端同步（GitHub 私有仓库或空裸仓库，远端不装 aigit；详看 [docs/multi/usage.md](docs/multi/usage.md)）：

```sh
# 服务器建空裸仓库（须带 --initial-branch=main，或直接用 GitHub 私有仓库）：
git init --bare --initial-branch=main /srv/demo.git

# 机器 1（已有仓库与初始提交；新建仓库时分支名须与远端一致，如 git init -b main；不传 --machine-name 默认用主机名）：
aigit setup --remote /srv/demo.git --machine-name laptop

# 机器 2：
git clone /srv/demo.git demo && cd demo && aigit setup --remote origin --machine-name desktop
```

## 文档

完整文档地图见 [docs/README.md](docs/README.md)，内核概念见 [docs/core/README.md](docs/core/README.md)。
