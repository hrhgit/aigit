#!/usr/bin/env bash
# 按目标平台编译并打包 aigit 聚合包或单个插件。

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

VERSION=""
TARGET=""
OUT_DIR=""
PLUGIN=""
RELEASE_ROOT="${AIGIT_RELEASE_DIR:-$HOME/aigit-releases}"
WITH_READFS=0
WITH_MULTI=1
NATIVE_GLIBC=0
LINUX_GLIBC_VERSION="2.28"
DRY_RUN=0
DEV=0
ALLOW_VERSION_MISMATCH=0

usage() {
    cat <<'EOF'
用法：release/package.sh [选项]

选项：
  --version <X.Y.Z>         发行版本号（默认取所打程序的 Cargo 版本）
  --dev                     自用版：版本号按提交算成 X.Y.Z-dev.<上个稳定标签之后的提交数>+<提交号>，
                            排在上个稳定版之后、下个稳定版之前，后来的提交总比先前的新。
                            为了编得快不做 LTO，要做就设 CARGO_PROFILE_RELEASE_LTO=thin
  --plugin <名字>            只打一个独立插件包（清单来自 release/plugins/<名字>.json）
  --target <triple>         目标平台 triple（默认当前 rustc host，如 x86_64-unknown-linux-gnu）
                            支持 Linux（.tar.gz）、Windows（x86_64-pc-windows-gnu，.zip）、
                            macOS（aarch64-apple-darwin / x86_64-apple-darwin，需在 macOS 或配好交叉工具链）
  --out <目录>              输出目录（默认在 ~/aigit-releases/ 下，单插件位于 plugins/<名字>/<版本>/）
  --with-readfs             把已冻结的 aigit-readfs 一并打进包（默认所有目标都不带；仅限 Linux 目标）
  --without-multi           不带多机和外部集成插件（默认都带）
  --native-glibc            Linux gnu 目标改用本机 cargo build，不走 cargo zigbuild（会在 RELEASE.txt 写明实际最低 glibc）
  --dry-run                 只打印打包计划，不编译、不写文件
  --allow-version-mismatch  允许聚合包的 --version 与 Cargo.toml 版本不同（仅供测试）
  -h, --help                显示本说明
EOF
}

die() {
    local step="$1"
    local reason="$2"
    local hint="${3:-}"
    echo "打包失败（步骤：${step}）：${reason}" >&2
    if [ -n "$hint" ]; then
        echo "建议：$hint" >&2
    fi
    exit 1
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version)
            [ $# -ge 2 ] || die "参数解析" "--version 缺少版本号参数" "用法：--version 0.1.0"
            VERSION="${2#v}"
            shift 2
            ;;
        --plugin)
            [ $# -ge 2 ] || die "参数解析" "--plugin 缺少插件名参数" "例如：--plugin disk"
            [ -z "$PLUGIN" ] || die "参数解析" "每次只能指定一个 --plugin"
            [[ "$2" =~ ^[a-z0-9][a-z0-9._-]*$ ]] || die "参数解析" "插件名不合法：$2" "例如：--plugin disk"
            PLUGIN="$2"
            shift 2
            ;;
        --target)
            [ $# -ge 2 ] || die "参数解析" "--target 缺少目标平台参数" "例如：--target x86_64-unknown-linux-gnu"
            TARGET="$2"
            shift 2
            ;;
        --out)
            [ $# -ge 2 ] || die "参数解析" "--out 缺少输出目录参数" "例如：--out ~/aigit-releases/0.1.0"
            OUT_DIR="$2"
            shift 2
            ;;
        --with-readfs)
            WITH_READFS=1
            shift
            ;;
        --without-multi)
            WITH_MULTI=0
            shift
            ;;
        --native-glibc)
            NATIVE_GLIBC=1
            shift
            ;;
        --dry-run)
            DRY_RUN=1
            shift
            ;;
        --dev)
            DEV=1
            shift
            ;;
        --allow-version-mismatch)
            ALLOW_VERSION_MISMATCH=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "参数解析" "未知参数：$1" "运行 release/package.sh --help 查看用法"
            ;;
    esac
done

if [ "$DEV" -eq 1 ] && [ -n "$VERSION" ]; then
    die "检查参数" "--dev 自己算版本号，不能与 --version 一起使用"
fi

if [ -n "$PLUGIN" ]; then
    if [ "$WITH_READFS" -eq 1 ] || [ "$WITH_MULTI" -eq 0 ] || [ "$ALLOW_VERSION_MISMATCH" -eq 1 ]; then
        die "检查参数" "--plugin 不能与 --with-readfs、--without-multi 或 --allow-version-mismatch 一起使用"
    fi
    PLUGIN_MANIFEST="$SCRIPT_DIR/plugins/$PLUGIN.json"
    [ -f "$PLUGIN_MANIFEST" ] || die "读取插件清单" "找不到插件 $PLUGIN 的清单：$PLUGIN_MANIFEST" \
        "可用插件见 release/plugins/"
fi

command -v cargo >/dev/null 2>&1 || die "检查环境" "未找到 cargo" "请先安装 Rust 工具链并确保 cargo 在 PATH 中"
command -v rustc >/dev/null 2>&1 || die "检查环境" "未找到 rustc" "请先安装 Rust 工具链并确保 rustc 在 PATH 中"
command -v python3 >/dev/null 2>&1 || die "检查环境" "未找到 python3（用于解析 cargo metadata 与生成 zip）" "请安装 python3"

HOST_TARGET="$(rustc -vV | awk '/^host:/ { print $2 }')"
if [ -z "$TARGET" ]; then
    TARGET="$HOST_TARGET"
fi

# 从 workspace 元数据读取版本号与可执行目标。
METADATA_JSON="$(cargo metadata --manifest-path "$REPO_ROOT/Cargo.toml" --no-deps --format-version 1)" \
    || die "读取 workspace" "cargo metadata 执行失败" "确认仓库根目录下 Cargo.toml 合法"

WS_VERSION="$(printf '%s' "$METADATA_JSON" | python3 -c '
import json, sys
m = json.load(sys.stdin)
ws = set(m["workspace_members"])
for p in m["packages"]:
    if p["id"] in ws and p["name"] == "aigit":
        print(p["version"])
        sys.exit(0)
for p in m["packages"]:
    if p["id"] in ws:
        print(p["version"])
        sys.exit(0)
')"
if [ "$DEV" -eq 1 ]; then
    TAG="$(git -C "$REPO_ROOT" describe --tags --abbrev=0 --always --match 'v[0-9]*' --exclude 'v*-*' HEAD)"
    RANGE=HEAD
    case "$TAG" in v*) RANGE="refs/tags/$TAG..HEAD" ;; esac
    SINCE="$(git -C "$REPO_ROOT" rev-list --count "$RANGE")"
    NEXT_STABLE="$(python3 - "$WS_VERSION" "$TAG" <<'PY'
import sys

def numbers(version):
    return tuple(map(int, version.split("+", 1)[0].split("-", 1)[0].split(".")))

base = numbers(sys.argv[1])
tag = sys.argv[2]
if tag.startswith("v"):
    major, minor, patch = numbers(tag[1:])
    base = max(base, (major, minor, patch + 1))
print(*base, sep=".")
PY
)"
    VERSION="${NEXT_STABLE}-dev.${SINCE}+$(git -C "$REPO_ROOT" rev-parse HEAD | cut -c1-8)"
elif [ -z "$PLUGIN" ]; then
    if [ -z "$VERSION" ]; then
        VERSION="$WS_VERSION"
    elif [ "$VERSION" != "$WS_VERSION" ] && [ "$ALLOW_VERSION_MISMATCH" -eq 0 ]; then
        die "检查版本号" \
            "指定版本 ${VERSION} 与 Cargo.toml 的 workspace.package.version（${WS_VERSION}）不一致" \
            "发版前请先更新 Cargo.toml 的版本号，或省略 --version 直接使用 $WS_VERSION"
    fi
fi

IS_LINUX_GNU=0
EXT=""
ARCHIVE_EXT="tar.gz"
case "$TARGET" in
    *-windows-*)
        PLATFORM=windows
        EXT=".exe"
        ARCHIVE_EXT="zip"
        ;;
    *-linux-gnu)
        PLATFORM=linux
        IS_LINUX_GNU=1
        ARCHIVE_EXT="tar.gz"
        ;;
    *-linux-*)
        PLATFORM=linux
        ARCHIVE_EXT="tar.gz"
        ;;
    *-apple-darwin)
        PLATFORM=macos
        ARCHIVE_EXT="tar.gz"
        ;;
    *)
        die "检查目标平台" "不支持的目标平台：$TARGET" "常用目标：x86_64-unknown-linux-gnu、aarch64-unknown-linux-gnu、x86_64-pc-windows-gnu、aarch64-apple-darwin、x86_64-apple-darwin"
        ;;
esac

if [ "$WITH_READFS" -eq 1 ] && [ "$PLATFORM" != linux ]; then
    die "检查参数" \
        "--with-readfs 仅支持 Linux 目标，不能用于 ${TARGET}（aigit-readfs 依赖 Linux FUSE）" \
        "请去掉 --with-readfs，或改用 Linux 目标（例如 --target x86_64-unknown-linux-gnu）"
fi

if [ "$NATIVE_GLIBC" -eq 1 ] && [ "$IS_LINUX_GNU" -eq 0 ]; then
    die "检查参数" \
        "--native-glibc 仅用于 Linux gnu 目标，不能用于 $TARGET" \
        "请去掉 --native-glibc"
fi

USE_ZIGBUILD=0
CARGO_BUILD_TARGET="$TARGET"
if [ "$IS_LINUX_GNU" -eq 1 ] && [ "$NATIVE_GLIBC" -eq 0 ]; then
    USE_ZIGBUILD=1
    CARGO_BUILD_TARGET="${TARGET}.${LINUX_GLIBC_VERSION}"
fi

# 提取当前提交号与工作区状态（无 git 时退回 unknown）。
COMMIT="unknown"
DIRTY="0"
if command -v git >/dev/null 2>&1 && git -C "$REPO_ROOT" rev-parse HEAD >/dev/null 2>&1; then
    COMMIT="$(git -C "$REPO_ROOT" rev-parse HEAD | cut -c1-8)"
    if [ -n "$(git -C "$REPO_ROOT" status --porcelain --untracked-files=no)" ]; then
        DIRTY="1"
    fi
fi

INCLUDED_PKGS=()
INCLUDED_BINS=()
CARGO_BINS=()
GO_BINS=()
GO_DIRS=()
TS_BINS=()
TS_DIRS=()
EXCLUDED_LINES=()
ASSET_PATHS=()
ASSET_SOURCES=()

if [ -n "$PLUGIN" ]; then
    PLUGIN_PLAN="$(printf '%s' "$METADATA_JSON" | python3 "$SCRIPT_DIR/plugin_package.py" \
        "$PLUGIN_MANIFEST" "$TARGET" "$PLATFORM" "$EXT" "$VERSION" "$COMMIT" "$DIRTY" "$DEV")" \
        || die "规划插件包" "无法打包 ${PLUGIN}，请检查以上错误"
    while IFS=$'\t' read -r kind key value; do
        case "$kind" in
            version) VERSION="$key" ;;
            bin) INCLUDED_PKGS+=("$key"); CARGO_BINS+=("$value"); INCLUDED_BINS+=("$value") ;;
            go) GO_DIRS+=("$key"); GO_BINS+=("$value"); INCLUDED_BINS+=("$value") ;;
            ts) TS_DIRS+=("$key"); TS_BINS+=("$value"); INCLUDED_BINS+=("$value") ;;
            asset) ASSET_PATHS+=("$key"); ASSET_SOURCES+=("$value") ;;
            manifest) PACKAGE_MANIFEST="$key" ;;
        esac
    done <<< "$PLUGIN_PLAN"
    PKG_ROOT="aigit-${PLUGIN}-${VERSION}-${TARGET}"
    OUT_DIR="${OUT_DIR:-${RELEASE_ROOT%/}/plugins/$PLUGIN/$VERSION}"
else
    PKG_ROOT="aigit-${VERSION}-${TARGET}"
    OUT_DIR="${OUT_DIR:-${RELEASE_ROOT%/}/$VERSION}"
    # 解析全部 workspace 可执行目标：每行 "<package>\t<bin>\t<series>"。
    # Go / TS 程序写在插件清单的 go / ts 里，package 一栏是 "go:<目录>" / "ts:<目录>"。
    ALL_BINS="$(printf '%s' "$METADATA_JSON" | PYTHONPATH="$SCRIPT_DIR" PYTHONDONTWRITEBYTECODE=1 python3 -c '
import json, sys
from pathlib import Path
from plugin_package import go_programs, ts_programs
m = json.load(sys.stdin)
root = Path(m["workspace_root"])
ws = set(m["workspace_members"])
rows = []
non_cargo = set()
for manifest in sorted((root / "release/plugins").glob("*.json")):
    raw = json.loads(manifest.read_text(encoding="utf-8"))
    for b, source in go_programs(raw, root).items():
        series = "pro" if source.startswith(("aigit-pro/", "aigit-integrations/")) else "local"
        rows.append((f"go:{source}", b, series))
        non_cargo.add(b)
    for b, source in ts_programs(raw, root).items():
        series = "pro" if source.startswith(("aigit-pro/", "aigit-integrations/")) else "local"
        rows.append((f"ts:{source}", b, series))
        non_cargo.add(b)
for p in m["packages"]:
    if p["id"] not in ws:
        continue
    for t in p["targets"]:
        if "bin" in t["kind"] and t["name"] not in non_cargo:
            path = p["manifest_path"].replace("\\", "/")
            series = "pro" if "/aigit-pro/" in path or "/aigit-integrations/" in path else "local"
            rows.append((p["name"], t["name"], series))
rows.sort(key=lambda row: row[1])
for pkg, b, series in rows:
    print(f"{pkg}\t{b}\t{series}")
')" || die "收集程序清单" "读不出可打包的程序" "检查 release/plugins/*.json"

    while IFS=$'\t' read -r pkg bin series; do
        [ -n "$pkg" ] || continue
        if [ "$series" = "pro" ] && [ "$WITH_MULTI" -eq 0 ]; then
            EXCLUDED_LINES+=("$bin (传了 --without-multi，不带多机和外部集成程序)")
            continue
        fi
        if [ "$pkg" = "aigit-readfs" ] && [ "$WITH_READFS" -eq 0 ]; then
            if [ "$PLATFORM" = linux ]; then
                EXCLUDED_LINES+=("$bin (默认不包含；Linux 目标如需带上请传 --with-readfs，或从源码编译)")
            else
                EXCLUDED_LINES+=("$bin (默认不包含；仅支持 Linux FUSE，此目标不可带入)")
            fi
            continue
        fi
        INCLUDED_BINS+=("$bin")
        case "$pkg" in
            go:*) GO_DIRS+=("${pkg#go:}"); GO_BINS+=("$bin") ;;
            ts:*) TS_DIRS+=("${pkg#ts:}"); TS_BINS+=("$bin") ;;
            *) INCLUDED_PKGS+=("$pkg"); CARGO_BINS+=("$bin") ;;
        esac
    done <<< "$ALL_BINS"
fi

if [ "$WITH_READFS" -eq 1 ]; then
    found_readfs=0
    if [ "${#INCLUDED_PKGS[@]}" -gt 0 ]; then
        for pkg in "${INCLUDED_PKGS[@]}"; do
            if [ "$pkg" = "aigit-readfs" ]; then found_readfs=1; break; fi
        done
    fi
    [ "$found_readfs" -eq 1 ] || die "收集程序清单" \
        "已指定 --with-readfs，但未在 workspace 中找到 aigit-readfs 可执行目标" \
        "检查 Cargo.toml 的 workspace.members 是否包含 aigit-plus/aigit-readfs"
fi

[ "${#INCLUDED_BINS[@]}" -gt 0 ] || die "收集程序清单" "未在 workspace 成员中找到可打包的程序" "检查 Cargo.toml 的 workspace.members"

# Go 程序静态编译，不经 cargo，也不依赖目标机器的 glibc。
NEED_CARGO=1
if [ "${#CARGO_BINS[@]}" -eq 0 ]; then
    NEED_CARGO=0
    USE_ZIGBUILD=0
    IS_LINUX_GNU=0
fi

ARCHIVE_NAME="${PKG_ROOT}.${ARCHIVE_EXT}"
ARCHIVE_PATH="${OUT_DIR%/}/${ARCHIVE_NAME}"
SHA_PATH="${ARCHIVE_PATH}.sha256"

# 预演和 RELEASE.txt 共用宿主目录与技能目录清单，避免依赖 macOS find 不支持的 -printf。
HOSTS_SRC="$REPO_ROOT/aigit-plus/aigit-agent/hosts"
SKILLS_SRC="$REPO_ROOT/skills"
HOSTS_LIST=()
SKILLS_LIST=()
if [ -z "$PLUGIN" ]; then
    for host_dir in "$HOSTS_SRC"/*; do
        [ -d "$host_dir" ] || continue
        HOSTS_LIST+=("hosts/${host_dir##*/}")
    done
    for skill_dir in "$SKILLS_SRC"/*; do
        [ -d "$skill_dir" ] && [ -f "$skill_dir/SKILL.md" ] || continue
        SKILLS_LIST+=("skills/${skill_dir##*/}")
    done
fi

# 自用版编得勤，每个程序各做一遍 LTO 太慢。正式版用 Cargo.toml 里的设置。
if [ "$DEV" -eq 1 ]; then
    export CARGO_PROFILE_RELEASE_LTO="${CARGO_PROFILE_RELEASE_LTO:-off}"
fi

if [ "$DRY_RUN" -eq 1 ]; then
    echo "[dry-run] 打包计划："
    if [ -n "$PLUGIN" ]; then
        echo "  插件：    $PLUGIN"
        echo "  清单：    $PLUGIN_MANIFEST"
    fi
    echo "  版本：    ${VERSION}（commit: ${COMMIT}, dirty: ${DIRTY}）"
    echo "  目标平台：${TARGET}"
    echo "  LTO：     ${CARGO_PROFILE_RELEASE_LTO:-按 Cargo.toml}"
    if [ "$IS_LINUX_GNU" -eq 1 ]; then
        if [ "$USE_ZIGBUILD" -eq 1 ]; then
            echo "  构建方式：cargo zigbuild --target ${CARGO_BUILD_TARGET}（Linux 需要 glibc ${LINUX_GLIBC_VERSION} 以上）"
        else
            echo "  构建方式：cargo build --target ${TARGET}（--native-glibc，按本机 glibc 构建）"
        fi
    fi
    echo "  包含程序（${#INCLUDED_BINS[@]} 个）：${INCLUDED_BINS[*]}"
    if [ "${#GO_BINS[@]}" -gt 0 ]; then
        echo "  其中 Go： ${GO_BINS[*]}（go build，静态编译）"
    fi
    if [ "${#TS_BINS[@]}" -gt 0 ]; then
        echo "  其中 TS： ${TS_BINS[*]}（deno compile，单文件程序）"
    fi
    if [ "${#EXCLUDED_LINES[@]}" -gt 0 ]; then
        echo "  排除程序："
        for line in "${EXCLUDED_LINES[@]}"; do
            echo "    - $line"
        done
    fi
    if [ -n "$PLUGIN" ]; then
        echo "  资源目录：${ASSET_PATHS[*]:-无}"
    else
        echo "  宿主包：  ${HOSTS_LIST[*]:-无}"
        echo "  技能包：  ${SKILLS_LIST[*]:-无}"
    fi
    echo "  输出包：  $ARCHIVE_PATH"
    echo "  校验文件：$SHA_PATH"
    exit 0
fi

# 检查目标工具链与交叉编译器。
if [ "${#GO_BINS[@]}" -gt 0 ]; then
    command -v go >/dev/null 2>&1 \
        || die "检查环境" "未找到 go，${GO_BINS[*]} 是用 Go 写的" "请安装 go.mod 里写的 Go 版本或更新的，见 docs/plugins/go.md"
    case "$TARGET" in
        x86_64-*) GO_ARCH=amd64 ;;
        aarch64-*) GO_ARCH=arm64 ;;
        *) die "检查目标平台" "不知道 $TARGET 对应 Go 的哪种处理器" "在 release/package.sh 里补上" ;;
    esac
    GO_OS="$PLATFORM"
    if [ "$PLATFORM" = macos ]; then GO_OS=darwin; fi
fi
if [ "${#TS_BINS[@]}" -gt 0 ]; then
    command -v deno >/dev/null 2>&1 \
        || die "检查环境" "未找到 deno，${TS_BINS[*]} 是用 TypeScript 写的" "请安装 .deno-version 里写的 Deno 版本或更新的，见 docs/plugins/ts.md"
    case "$TARGET" in
        x86_64-unknown-linux-gnu) DENO_TARGET="x86_64-unknown-linux-gnu" ;;
        aarch64-unknown-linux-gnu) DENO_TARGET="aarch64-unknown-linux-gnu" ;;
        x86_64-pc-windows-gnu|x86_64-pc-windows-msvc) DENO_TARGET="x86_64-pc-windows-msvc" ;;
        aarch64-apple-darwin) DENO_TARGET="aarch64-apple-darwin" ;;
        x86_64-apple-darwin) DENO_TARGET="x86_64-apple-darwin" ;;
        *) die "检查目标平台" "不知道 $TARGET 对应 Deno 的哪种目标平台" "在 release/package.sh 里补上" ;;
    esac
fi
if [ "$NEED_CARGO" -eq 1 ] && command -v rustup >/dev/null 2>&1; then
    if ! rustup target list --installed | grep -Fxq "$TARGET"; then
        die "检查目标工具链" \
            "未安装 Rust 目标 $TARGET" \
            "运行：rustup target add $TARGET"
    fi
fi

if [ "$NEED_CARGO" -eq 1 ] && [ "$PLATFORM" = macos ] && [ "$(uname -s)" != "Darwin" ]; then
    # Linux 上交叉编译 macOS 需要专门的 osxcross/SDK，无配置时直接停下说明。
    linker_var="CARGO_TARGET_$(echo "$TARGET" | tr '[:lower:]-' '[:upper:]_')_LINKER"
    if [ -z "${!linker_var:-}" ]; then
        die "检查交叉工具链" \
            "当前机器是 $(uname -s)，未配置 macOS 交叉链接器（${linker_var}），无法编译 ${TARGET}" \
            "请在 macOS 机器上运行本脚本，或先配好 osxcross 并设置 $linker_var"
    fi
fi

if [ "$NEED_CARGO" -eq 1 ] && [ "$TARGET" = "x86_64-pc-windows-gnu" ] && [ "$(uname -s)" != "MINGW"* ] && [ "$(uname -s)" != "MSYS"* ]; then
    command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1 \
        || die "检查交叉工具链" "未找到 x86_64-w64-mingw32-gcc" "请先安装 mingw-w64（Ubuntu：sudo apt install gcc-mingw-w64-x86-64）"
    export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-x86_64-w64-mingw32-gcc}"
    export CC_x86_64_pc_windows_gnu="${CC_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-gcc}"
    export AR_x86_64_pc_windows_gnu="${AR_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-ar}"
fi

if [ "$USE_ZIGBUILD" -eq 1 ]; then
    MISSING_ZIG_TOOLS=()
    if ! command -v cargo-zigbuild >/dev/null 2>&1; then
        MISSING_ZIG_TOOLS+=("cargo-zigbuild")
    fi
    if ! command -v zig >/dev/null 2>&1; then
        MISSING_ZIG_TOOLS+=("zig")
    fi
    if [ "${#MISSING_ZIG_TOOLS[@]}" -gt 0 ]; then
        missing_str="$(IFS=,; echo "${MISSING_ZIG_TOOLS[*]}")"
        die "检查构建工具" \
            "缺 cargo-zigbuild/zig（未找到：${missing_str}），装法见 docs/release.md" \
            "安装 cargo-zigbuild 和 zig 后重试（见 docs/release.md）；若确需按本机构建环境 glibc 打包，可显式传 --native-glibc（不悄悄退回）"
    fi
fi

ELF_TOOL=""
if [ "$IS_LINUX_GNU" -eq 1 ]; then
    if command -v objdump >/dev/null 2>&1; then
        ELF_TOOL="objdump"
    elif command -v readelf >/dev/null 2>&1; then
        ELF_TOOL="readelf"
    else
        die "检查核对工具" \
            "未找到 objdump 或 readelf，无法核对 Linux 程序所需 glibc 版本" \
            "请安装 binutils（Ubuntu：sudo apt install binutils）"
    fi
fi

# 去重 package 列表并编译 release。
CARGO_SUBCMD="build"
if [ "$USE_ZIGBUILD" -eq 1 ]; then
    CARGO_SUBCMD="zigbuild"
fi
BUILD_ARGS=("$CARGO_SUBCMD" --manifest-path "$REPO_ROOT/Cargo.toml" --release --target "$CARGO_BUILD_TARGET")
SEEN_PKGS=" "
if [ "$NEED_CARGO" -eq 1 ]; then
    for pkg in "${INCLUDED_PKGS[@]}"; do
        case "$SEEN_PKGS" in
            *" $pkg "*) ;;
            *)
                BUILD_ARGS+=(-p "$pkg")
                SEEN_PKGS="${SEEN_PKGS}${pkg} "
                ;;
        esac
    done
    if [ -n "$PLUGIN" ]; then
        for bin in "${CARGO_BINS[@]}"; do
            BUILD_ARGS+=(--bin "$bin")
        done
    fi

    echo "==> 编译 release（cmd=cargo ${CARGO_SUBCMD}，target=${CARGO_BUILD_TARGET}，程序 ${#CARGO_BINS[@]} 个）..."
    AIGIT_BUILD_COMMIT="$COMMIT" AIGIT_BUILD_DIRTY="$DIRTY" cargo "${BUILD_ARGS[@]}" \
        || die "编译 release" "cargo ${CARGO_SUBCMD} 失败（target=${CARGO_BUILD_TARGET}）" "检查上方编译错误与交叉工具链配置"
fi

TARGET_DIR="$(printf '%s' "$METADATA_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
BIN_OUT_DIR="$TARGET_DIR/$TARGET/release"
if [ "${#GO_BINS[@]}" -gt 0 ]; then
    echo "==> 编译 Go 程序（${GO_OS}/${GO_ARCH}，${#GO_BINS[@]} 个）..."
    mkdir -p "$BIN_OUT_DIR"
    GO_KIT="github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
    # 链接选项和 crates/aigit/src/pkg/dev.rs 的 go_build_bins 一致。
    for i in "${!GO_BINS[@]}"; do
        (cd "$REPO_ROOT" && CGO_ENABLED=0 GOOS="$GO_OS" GOARCH="$GO_ARCH" go build -trimpath \
            -ldflags "-s -w -X $GO_KIT.Version=$WS_VERSION -X $GO_KIT.Commit=$COMMIT -X $GO_KIT.Dirty=$DIRTY" \
            -o "$BIN_OUT_DIR/${GO_BINS[i]}${EXT}" "./${GO_DIRS[i]}") \
            || die "编译 Go 程序" "go build ${GO_DIRS[i]} 失败（${GO_OS}/${GO_ARCH}）" "检查上方编译错误"
    done
fi
STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/aigit-pkg.XXXXXX")"
trap 'rm -rf "$STAGE_DIR"' EXIT

if [ "${#TS_BINS[@]}" -gt 0 ]; then
    echo "==> 编译 TypeScript 程序（${DENO_TARGET}，${#TS_BINS[@]} 个）..."
    mkdir -p "$BIN_OUT_DIR" "$STAGE_DIR/ts-entry"
    # 编译选项和 crates/aigit/src/pkg/dev.rs 的 ts_build_bins 一致。
    for i in "${!TS_BINS[@]}"; do
        ENTRY_TS="$STAGE_DIR/ts-entry/${TS_BINS[i]}.entry.ts"
        python3 - "$REPO_ROOT" "${TS_DIRS[i]}" "${TS_BINS[i]}" "$WS_VERSION" "$COMMIT" "$DIRTY" "$ENTRY_TS" <<'PY'
import json, sys
from pathlib import Path
root, ts_dir, name, version, commit, dirty, out_path = sys.argv[1:]
main_url = (Path(root) / ts_dir / "src" / "main.ts").resolve().as_uri()
meta = json.dumps({"name": name, "version": version, "commit": commit, "dirty": dirty == "1"}, ensure_ascii=False)
Path(out_path).write_text(
    'import { setBuildInfo } from "@aigit/web-kit/kit/version.ts";\n'
    f'import {{ runMain }} from {json.dumps(main_url)};\n'
    f'setBuildInfo({meta});\n'
    'await runMain();\n',
    encoding="utf-8",
)
PY
        (cd "$REPO_ROOT" && deno compile --config "$REPO_ROOT/deno.json" --allow-all --no-prompt \
            --target "$DENO_TARGET" --output "$BIN_OUT_DIR/${TS_BINS[i]}${EXT}" "$ENTRY_TS") \
            || die "编译 TypeScript 程序" "deno compile ${TS_DIRS[i]} 失败（${DENO_TARGET}）" "检查上方编译错误"
    done
fi

PKG_DIR="$STAGE_DIR/$PKG_ROOT"
if [ -n "$PLUGIN" ]; then
    RAW_BIN_DIR="$PKG_DIR/bin"
else
    RAW_BIN_DIR="$STAGE_DIR/raw-bin"
fi
mkdir -p "$PKG_DIR" "$RAW_BIN_DIR"

echo "==> 组装目录 $PKG_ROOT..."
for bin in "${INCLUDED_BINS[@]}"; do
    src="$BIN_OUT_DIR/${bin}${EXT}"
    [ -f "$src" ] || die "收集产物" "未找到编译产物：$src" "确认编译已成功输出该可执行文件"
    cp "$src" "$RAW_BIN_DIR/${bin}${EXT}"
    if [ "$PLATFORM" != windows ]; then
        chmod 0755 "$RAW_BIN_DIR/${bin}${EXT}"
    fi
done

if [ -n "$PLUGIN" ]; then
    if [ "${#ASSET_PATHS[@]}" -gt 0 ]; then
        for i in "${!ASSET_PATHS[@]}"; do
            cp -a "$REPO_ROOT/${ASSET_SOURCES[i]}" "$PKG_DIR/${ASSET_PATHS[i]}"
        done
    fi
    printf '%s\n' "$PACKAGE_MANIFEST" | python3 -m json.tool > "$PKG_DIR/plugin.json"
else
    # 随包附带薄引导安装脚本。
    if [ "$PLATFORM" = windows ]; then
        cp "$SCRIPT_DIR/install.ps1" "$PKG_DIR/install.ps1"
    else
        cp "$SCRIPT_DIR/install.sh" "$PKG_DIR/install.sh"
    fi
    python3 "$SCRIPT_DIR/bundle_manifest.py" \
        "$REPO_ROOT" "$RAW_BIN_DIR" "$PKG_DIR" "$VERSION" "$TARGET" "$PLATFORM" "$EXT" "$COMMIT" "$DIRTY" "$WS_VERSION" \
        || die "生成发行清单" "无法生成 release.json 与统一插件目录" "检查 release/plugins/*.json 清单格式"
fi

GLIBC_NOTE=""
if [ "$IS_LINUX_GNU" -eq 1 ]; then
    if [ "$USE_ZIGBUILD" -eq 1 ]; then
        echo "==> 核对 Linux 程序所需 glibc 版本（工具：${ELF_TOOL}，上限：GLIBC_${LINUX_GLIBC_VERSION}）..."
    else
        echo "==> 核对 Linux 程序所需 glibc 版本（工具：${ELF_TOOL}，模式：--native-glibc）..."
    fi
    GLIBC_MAX_FILE="$STAGE_DIR/max-glibc.txt"
    GLIBC_LIMIT=""
    if [ "$USE_ZIGBUILD" -eq 1 ]; then
        GLIBC_LIMIT="$LINUX_GLIBC_VERSION"
    fi
    ELF_BINS=("${CARGO_BINS[@]}")
    if [ "${#TS_BINS[@]}" -gt 0 ]; then
        ELF_BINS+=("${TS_BINS[@]}")
    fi
    python3 - "$ELF_TOOL" "$GLIBC_LIMIT" "$GLIBC_MAX_FILE" "$RAW_BIN_DIR" "${ELF_BINS[@]}" <<'PY' \
        || die "核对 glibc" "Linux 程序所需 glibc 核对未通过（见上方明细）" "确认通过 cargo zigbuild --target ${TARGET}.${LINUX_GLIBC_VERSION} 构建且未链接宿主新版系统库"
import os, re, subprocess, sys

tool, limit_str, out_file, bin_dir = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
bins = sys.argv[5:]

def parse_ver(v):
    return tuple(int(p) for p in v.split("."))

def inspect_elf(path):
    if tool == "objdump":
        res = subprocess.run(["objdump", "-T", path], capture_output=True, text=True)
        if res.returncode != 0:
            raise RuntimeError(f"objdump -T 失败（{os.path.basename(path)}）：{res.stderr.strip()}")
        text = res.stdout
    else:
        res = subprocess.run(["readelf", "-W", "--dyn-syms", "--version-info", path], capture_output=True, text=True)
        if res.returncode != 0:
            raise RuntimeError(f"readelf 失败（{os.path.basename(path)}）：{res.stderr.strip()}")
        text = res.stdout
    has_private = bool(re.search(r'\bGLIBC_PRIVATE\b', text))
    vers = sorted(set(re.findall(r'GLIBC_(\d+(?:\.\d+)*)', text)), key=parse_ver)
    return (vers[-1] if vers else None, has_private)

limit = parse_ver(limit_str) if limit_str else None
overall = None
violations = []

for name in bins:
    path = os.path.join(bin_dir, name)
    try:
        top, has_private = inspect_elf(path)
    except RuntimeError as exc:
        print(f"  {exc}", file=sys.stderr)
        sys.exit(1)
    label = f"GLIBC_{top}" if top else "none"
    if has_private:
        label = f"{label} + GLIBC_PRIVATE"
    print(f"  {name}: {label}")
    if top and (overall is None or parse_ver(top) > parse_ver(overall)):
        overall = top
    if limit is not None:
        if has_private:
            violations.append(f"{name} (GLIBC_PRIVATE)")
        elif top is not None and parse_ver(top) > limit:
            violations.append(f"{name} (GLIBC_{top} > GLIBC_{limit_str})")

with open(out_file, "w", encoding="utf-8") as fh:
    fh.write(overall or "none")

if violations:
    print(f"以下程序所需 glibc 超过 GLIBC_{limit_str}：{', '.join(violations)}", file=sys.stderr)
    sys.exit(1)
PY
    MAX_GLIBC_FOUND="$(cat "$GLIBC_MAX_FILE")"
    if [ "$USE_ZIGBUILD" -eq 1 ]; then
        if [ "$MAX_GLIBC_FOUND" = "none" ]; then
            GLIBC_NOTE="Linux 需要 glibc ${LINUX_GLIBC_VERSION} 以上"
        else
            GLIBC_NOTE="Linux 需要 glibc ${LINUX_GLIBC_VERSION} 以上（实测最高：GLIBC_${MAX_GLIBC_FOUND}）"
        fi
    else
        if [ "$MAX_GLIBC_FOUND" = "none" ]; then
            GLIBC_NOTE="Linux（--native-glibc，未检出动态 GLIBC 符号）"
        else
            GLIBC_NOTE="Linux 需要 glibc ${MAX_GLIBC_FOUND} 以上（--native-glibc，按本机环境构建）"
        fi
    fi
fi

BUILT_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
DIRTY_LABEL="clean"
if [ "$DIRTY" = "1" ]; then
    DIRTY_LABEL="dirty"
fi

{
    if [ -n "$PLUGIN" ]; then
        echo "aigit-$PLUGIN $VERSION"
        echo "manifest: plugin.json"
    else
        echo "aigit $VERSION"
    fi
    echo "target: $TARGET"
    echo "commit: $COMMIT ($DIRTY_LABEL)"
    echo "built_at: $BUILT_AT"
    if [ -n "$GLIBC_NOTE" ]; then
        echo "glibc: $GLIBC_NOTE"
    fi
    echo ""
    echo "binaries (${#INCLUDED_BINS[@]}):"
    for bin in "${INCLUDED_BINS[@]}"; do
        echo "  - ${bin}${EXT}"
    done
    if [ "${#EXCLUDED_LINES[@]}" -gt 0 ]; then
        echo ""
        echo "excluded:"
        for line in "${EXCLUDED_LINES[@]}"; do
            echo "  - $line"
        done
    fi
    if [ "${#HOSTS_LIST[@]}" -gt 0 ]; then
        echo ""
        echo "hosts:"
        for h in "${HOSTS_LIST[@]}"; do
            echo "  - $h"
        done
    fi
    if [ "${#SKILLS_LIST[@]}" -gt 0 ]; then
        echo ""
        echo "skills:"
        for s in "${SKILLS_LIST[@]}"; do
            echo "  - $s"
        done
    fi
    if [ "${#ASSET_PATHS[@]}" -gt 0 ]; then
        echo ""
        echo "assets:"
        for path in "${ASSET_PATHS[@]}"; do
            echo "  - $path"
        done
    fi
    echo ""
    echo "install:"
    if [ -n "$PLUGIN" ]; then
        echo "  aigit plugins install $PLUGIN --from <本压缩包路径>"
    else
        if [ "$PLATFORM" = windows ]; then
            echo "  powershell -ExecutionPolicy Bypass -File release\\install.ps1"
            echo "  powershell -ExecutionPolicy Bypass -File release\\install.ps1 -From <本压缩包路径>"
            echo "  powershell -ExecutionPolicy Bypass -File release\\install.ps1 -From <本压缩包路径> -InstallDir <安装目录>"
        else
            echo "  sh release/install.sh"
            echo "  sh release/install.sh --from <本压缩包路径>"
            echo "  sh release/install.sh --from <本压缩包路径> --install-dir <安装目录>"
        fi
        echo ""
        echo "next:"
        echo "  aigit setup                       # 单机仓库：初始化中心、装插件并接入宿主 hook"
        if [ "$WITH_MULTI" -eq 1 ]; then
            echo "  aigit setup --remote <远端>       # 多机仓库：同上并接上多机同步（可传远端名或地址，可加 --machine-name <名>）"
        fi
    fi
} > "$PKG_DIR/RELEASE.txt"

mkdir -p "$OUT_DIR"
TMP_ARCHIVE="$STAGE_DIR/$ARCHIVE_NAME"

echo "==> 打包 $ARCHIVE_NAME..."
if [ "$ARCHIVE_EXT" = "tar.gz" ]; then
    # macOS tar can add a second top-level entry for the package directory's metadata.
    COPYFILE_DISABLE=1 tar -C "$STAGE_DIR" -czf "$TMP_ARCHIVE" "$PKG_ROOT" \
        || die "生成压缩包" "tar 打包失败" "检查磁盘空间与目录权限"
else
    python3 - "$STAGE_DIR" "$PKG_ROOT" "$TMP_ARCHIVE" <<'PY' \
        || die "生成压缩包" "zip 打包失败" "检查 python3 zipfile 与磁盘空间"
import os, sys, zipfile
stage, root, out_zip = sys.argv[1], sys.argv[2], sys.argv[3]
base = os.path.join(stage, root)
with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames.sort()
        filenames.sort()
        for fn in filenames:
            full = os.path.join(dirpath, fn)
            rel = os.path.relpath(full, stage)
            zf.write(full, rel)
PY
fi

mv -f "$TMP_ARCHIVE" "$ARCHIVE_PATH"

echo "==> 生成校验文件 $(basename "$SHA_PATH")..."
if command -v sha256sum >/dev/null 2>&1; then
    HASH="$(sha256sum "$ARCHIVE_PATH" | awk '{ print $1 }')"
elif command -v shasum >/dev/null 2>&1; then
    HASH="$(shasum -a 256 "$ARCHIVE_PATH" | awk '{ print $1 }')"
else
    HASH="$(python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$ARCHIVE_PATH")"
fi
printf '%s  %s\n' "$HASH" "$ARCHIVE_NAME" > "$SHA_PATH"

SIZE="$(du -h "$ARCHIVE_PATH" | awk '{ print $1 }')"
echo "完成："
echo "  压缩包：${ARCHIVE_PATH}（${SIZE}）"
echo "  SHA256：${SHA_PATH}（${HASH}）"
