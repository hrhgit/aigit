# `release/tests`：离线新手安装与退回冒烟走查

`offline_walkthrough.py` 按 `docs/release.md` 与 `docs/plan-local/plan.md` 从新用户角度离线重放完整上手与退回流程，不改生产代码、不访问网络、不触碰真实 `HOME` / 全局配置 / 真实宿主或既有中心。

## 准备离线程序

脚本直接使用本地的 debug 或 release 程序。走查用到的程序可离线编译。

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR=/path/to/target
export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4

cargo build --offline --locked \
  -p aigit -p aigit-bigfile -p aigit-crosscheck -p aigit-disk -p aigit-graph -p aigit-mergedriver \
  -p aigit-parallel -p aigit-park -p aigit-review -p aigit-setup -p aigit-test
version=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "aigit"))')
export CGO_ENABLED=0
flags="-X github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/buildinfo.Version=$version"
go build -ldflags "$flags" -o "$CARGO_TARGET_DIR/debug/" \
  ./aigit-plus/aigit-{agent,autoland,notice,delivery,run,who,platform,card,web,issue,sample,dispatch,fix,line,files,keep,daemon}
for program in hook scripts; do
  go build -ldflags "$flags" -o "$CARGO_TARGET_DIR/debug/aigit-agent-$program" "./aigit-plus/aigit-agent/$program"
done
```

## 运行方式

```sh
# 显式指定编译输出目录（省略时默认读取 $CARGO_TARGET_DIR/debug 或 target/debug）
python3 release/tests/offline_walkthrough.py --bin-dir "$CARGO_TARGET_DIR/debug" --json

# 失败排查或人工复查时保留临时沙箱目录
python3 release/tests/offline_walkthrough.py --bin-dir "$CARGO_TARGET_DIR/debug" --keep-temp
```

## 走查覆盖的六个阶段

1. **落地前的检查**。用能独立编译的版本和合并后编译失败的内容，核实检查实际使用合并结果。
2. **离线打包与安装器校验**。用同一批程序模拟 `0.4.0-dev.1+11111111` 和 `0.4.0-dev.2+22222222` 两个包，均含 `aigit-agent`、`aigit-agent-hook` 和 `aigit-agent-scripts`，前者缺少 `aigit-web` 和 `aigit-review`。在升级后验证 `aigit review --version --json` 可以直接调用。缺发行目录、缺 `.sha256`、摘要不符、未安装先 `--rollback` 时均拒绝且零写入。走通 `--dry-run`、`--version 0.4.0-dev.1+11111111 --no-modify-path` 与默认按 SemVer 切到 `0.4.0-dev.2+22222222`，核对 `current.json` 与稳定入口、`hosts/` 及隔离 `.bashrc`、`.profile`。另备一个未知格式的临时中心，用已装程序核对 `init`、`setup`、预演、检查、单宿主安装与普通 `--remove` 均报 `format` 并逐文件保全仓库内容，只允许新增 setup 的报错日志及其辅助文件，再核对显式 `setup --remove --purge` 就地清除 `.git/aigit/` 并保留工作树里的未提交文件。
3. **两目录协作与无宿主技能可见**：核对底座收到的五种内核事件登记和后台重启入口，以及自动落地、排队、通知和修改历史四个插件的实际安装状态。在不含任何宿主 CLI 的隔离 `PATH` 中，经已装程序跑通 `aigit setup`（预演/安装/幂等/检查）、`aigit connect` 接入 `wt1`/`wt2` 两工作目录；验证 `.agents/skills/demo/SKILL.md` 不被 Git 忽略且进入 `aigit publish` 快照；再完整走过两目录并行编辑、冲突早发现、`aigit land` 落地与 `aigit revert` 撤回。
4. **挂载独立 `demo` 适配器与单家装卸**：将 `aigit-agent-demo` 复制到隔离外部路径，验证未登记时 `--host demo` 拒绝、登记后经已装 `aigit setup` 预演/安装/幂等/检查及实际登记为 `demo/walk-s1`；手改 `.demo-host/aigit-agent.json` 与放置用户文件，核对覆盖拒绝、`--remove --host demo` 保留手编配置/用户文件/本地登记及仓库级 `agent` 插件。
5. **安装包 `hosts/`、手编配置保护与 `disk prune`**。用隔离的假 `claude`、`agy` 验证 `<prefix>/plugins/agent/<版本>/hosts/` 和新目录自动补装。核对项目操作、预演及检查调用假 `codex` 的次数均为零。显式全局装卸时，核对市场和缓存的两份隐藏清单及十一条 hook 命令，要求每条命令都使用登记的 `aigit-agent-hook` 绝对路径并指定 `codex`。另核对 Claude 十二条事件及程序路径。手改 `.claude/settings.json` 并放置额外用户文件，验证技能可见、`disk prune`（Linux）回收纯生成目录并保留手编目录、`setup --remove` 保留用户键并清理纯生成空壳。
6. **重装、程序退回与切回**：验证仍在用 web 时退回被拒绝，用 `setup --skip web` 撤销登记后再验证退回。验证同版本幂等重装、`--from <包> --force` 覆盖重装、`--rollback --dry-run` 与实跑退回 `0.4.0-dev.1+11111111`（核对 `current.json`、`tx.json`、`aigit-web` 随旧版换下且未留在 `bin`、不删 `0.4.0-dev.2+22222222` 目录、退回后既有中心 `setup --check` 与 `status` 正常）、无更早版本再次 `--rollback` 报错、`--version 0.4.0-dev.2+22222222` 直接切回、PATH 启动文件无重复行及整套 `aigit setup --remove`。

## 独立插件包测试

`cargo test -p aigit --test release plugins::` 检查 `--plugin` 预演、目标系统和参数约束。加 `AIGIT_TEST_LONG=1` 会实际构建 Linux 的 `disk` 单插件包，核对摘要、归档内容和 `plugin.json`。

## 隔离与证明边界

- **隔离措施**：全部文件位于 `mktemp` 临时目录；显式覆盖 `HOME`、`XDG_CONFIG_HOME`、`GIT_CONFIG_GLOBAL`、`GIT_CONFIG_NOSYSTEM=1`、`AIGIT_NO_SERVICE=1`、`AIGIT_AGENT_HOME`、`CLAUDE_CONFIG_DIR`、`CODEX_HOME`、`DSH_HOME`、`AIGIT_INSTALL_ROOT`、`AIGIT_RELEASE_DIR`；`PATH` 仅暴露白名单系统工具软链接目录（不含 `curl`/`wget`、`aigit*` 及真实 `claude`/`codex`/`agy`/`dsh`）。
- **程序退回证明边界**：`0.4.0-dev.1+11111111` 与 `0.4.0-dev.2+22222222` 压缩包由同一批离线编译二进制打包（`0.4.0-dev.1+11111111` 少打包 `aigit-web` 和 `aigit-review`）。因此本次严格证明 `release/install.sh` 的版本目录隔离、校验、原子切换、`tx.json` 退回、换下程序清理报告以及退回后已装程序对既有中心的正常操作；**不**宣称覆盖不同编译期旧版本二进制行为差异、网络下载或 Windows `install.ps1` / `zigbuild` glibc 限制。
