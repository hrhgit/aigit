#!/usr/bin/env bash
# aigit 稳定版打包脚本：从 workspace 成员动态收集可执行程序，按目标平台编译 release 并打成压缩包与 sha256。

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

VERSION=""
TARGET=""
OUT_DIR=""
RELEASE_ROOT="${AIGIT_RELEASE_DIR:-$HOME/aigit-releases}"
WITH_READFS=0
WITH_MULTI=0
DRY_RUN=0
ALLOW_VERSION_MISMATCH=0

usage() {
    cat <<'EOF'
用法：release/package.sh [选项]

选项：
  --version <X.Y.Z>         发行版本号（默认读 Cargo.toml 的 workspace.package.version）
  --target <triple>         目标平台 triple（默认当前 rustc host，如 x86_64-unknown-linux-gnu）
                            支持 Linux（.tar.gz）、Windows（x86_64-pc-windows-gnu，.zip）、
                            macOS（aarch64-apple-darwin / x86_64-apple-darwin，需在 macOS 或配好交叉工具链）
  --out <目录>              输出目录（默认 ~/aigit-releases/<版本>/，可用 AIGIT_RELEASE_DIR 改根目录）
  --with-readfs             把已冻结的 aigit-readfs 一并打进包（默认所有目标都不带；仅限 Linux 目标）
  --with-multi              把多机同步插件 aigit-multi 一并打进包（默认所有目标都不带；支持 Linux、Windows、macOS 目标）
  --dry-run                 只打印打包计划，不编译、不写文件
  --allow-version-mismatch  允许 --version 与 Cargo.toml 版本不同（仅供测试）
  -h, --help                显示本说明
EOF
}

die() {
    local step="$1"
    local reason="$2"
    local hint="${3:-}"
    echo "打包失败（步骤：$step）：$reason" >&2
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
        --with-multi)
            WITH_MULTI=1
            shift
            ;;
        --dry-run)
            DRY_RUN=1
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

command -v cargo >/dev/null 2>&1 || die "检查环境" "未找到 cargo" "请先安装 Rust 工具链并确保 cargo 在 PATH 中"
command -v rustc >/dev/null 2>&1 || die "检查环境" "未找到 rustc" "请先安装 Rust 工具链并确保 rustc 在 PATH 中"
command -v python3 >/dev/null 2>&1 || die "检查环境" "未找到 python3（用于解析 cargo metadata 与生成 zip）" "请安装 python3"

HOST_TARGET="$(rustc -vV | awk '/^host:/ { print $2 }')"
if [ -z "$TARGET" ]; then
    TARGET="$HOST_TARGET"
fi

# 从 workspace 元数据读取版本号与全部可执行程序（不手写清单，新加插件自动带上）。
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

if [ -z "$VERSION" ]; then
    VERSION="$WS_VERSION"
elif [ "$VERSION" != "$WS_VERSION" ] && [ "$ALLOW_VERSION_MISMATCH" -eq 0 ]; then
    die "检查版本号" \
        "指定版本 $VERSION 与 Cargo.toml 的 workspace.package.version（$WS_VERSION）不一致" \
        "发版前请先更新 Cargo.toml 的版本号，或省略 --version 直接使用 $WS_VERSION"
fi

if [ -z "$OUT_DIR" ]; then
    OUT_DIR="${RELEASE_ROOT%/}/${VERSION}"
fi

IS_WINDOWS=0
IS_LINUX=0
IS_MACOS=0
EXT=""
ARCHIVE_EXT="tar.gz"
case "$TARGET" in
    *-windows-*)
        IS_WINDOWS=1
        EXT=".exe"
        ARCHIVE_EXT="zip"
        ;;
    *-linux-*)
        IS_LINUX=1
        ARCHIVE_EXT="tar.gz"
        ;;
    *-apple-darwin)
        IS_MACOS=1
        ARCHIVE_EXT="tar.gz"
        ;;
    *)
        die "检查目标平台" "不支持的目标平台：$TARGET" "常用目标：x86_64-unknown-linux-gnu、x86_64-pc-windows-gnu、aarch64-apple-darwin、x86_64-apple-darwin"
        ;;
esac

if [ "$WITH_READFS" -eq 1 ] && [ "$IS_LINUX" -eq 0 ]; then
    die "检查参数" \
        "--with-readfs 仅支持 Linux 目标，不能用于 $TARGET（aigit-readfs 依赖 Linux FUSE）" \
        "请去掉 --with-readfs，或改用 Linux 目标（例如 --target x86_64-unknown-linux-gnu）"
fi

# 解析全部 workspace 可执行目标：每行 "<package>\t<bin>"。
ALL_BINS="$(printf '%s' "$METADATA_JSON" | python3 -c '
import json, sys
m = json.load(sys.stdin)
ws = set(m["workspace_members"])
rows = []
for p in m["packages"]:
    if p["id"] not in ws:
        continue
    for t in p["targets"]:
        if "bin" in t["kind"]:
            rows.append((p["name"], t["name"]))
rows.sort()
for pkg, b in rows:
    print(f"{pkg}\t{b}")
')"

INCLUDED_PKGS=()
INCLUDED_BINS=()
EXCLUDED_LINES=()

while IFS=$'\t' read -r pkg bin; do
    [ -n "$pkg" ] || continue
    if [ "$pkg" = "aigit-multi" ] && [ "$WITH_MULTI" -eq 0 ]; then
        EXCLUDED_LINES+=("$bin (默认不包含；属于 aigit-pro 系列，如需带上请传 --with-multi)")
        continue
    fi
    if [ "$pkg" = "aigit-readfs" ] && [ "$WITH_READFS" -eq 0 ]; then
        if [ "$IS_LINUX" -eq 1 ]; then
            EXCLUDED_LINES+=("$bin (默认不包含；Linux 目标如需带上请传 --with-readfs，或从源码编译)")
        else
            EXCLUDED_LINES+=("$bin (默认不包含；仅支持 Linux FUSE，此目标不可带入)")
        fi
        continue
    fi
    INCLUDED_PKGS+=("$pkg")
    INCLUDED_BINS+=("$bin")
done <<< "$ALL_BINS"

if [ "$WITH_READFS" -eq 1 ]; then
    found_readfs=0
    for pkg in "${INCLUDED_PKGS[@]}"; do
        if [ "$pkg" = "aigit-readfs" ]; then found_readfs=1; break; fi
    done
    [ "$found_readfs" -eq 1 ] || die "收集程序清单" \
        "已指定 --with-readfs，但未在 workspace 中找到 aigit-readfs 可执行目标" \
        "检查 Cargo.toml 的 workspace.members 是否包含 aigit-plus/aigit-readfs"
fi

if [ "$WITH_MULTI" -eq 1 ]; then
    found_multi=0
    for pkg in "${INCLUDED_PKGS[@]}"; do
        if [ "$pkg" = "aigit-multi" ]; then found_multi=1; break; fi
    done
    [ "$found_multi" -eq 1 ] || die "收集程序清单" \
        "已指定 --with-multi，但未在 workspace 中找到 aigit-multi 可执行目标" \
        "检查 Cargo.toml 的 workspace.members 是否包含 aigit-pro/aigit-multi"
fi

[ "${#INCLUDED_BINS[@]}" -gt 0 ] || die "收集程序清单" "未在 workspace 成员中找到可打包的程序" "检查 Cargo.toml 的 workspace.members"

# 提取当前提交号与工作区状态（无 git 时退回 unknown）。
COMMIT="unknown"
DIRTY="0"
if command -v git >/dev/null 2>&1 && git -C "$REPO_ROOT" rev-parse HEAD >/dev/null 2>&1; then
    COMMIT="$(git -C "$REPO_ROOT" rev-parse HEAD | cut -c1-8)"
    if [ -n "$(git -C "$REPO_ROOT" status --porcelain --untracked-files=no)" ]; then
        DIRTY="1"
    fi
fi

PKG_ROOT="aigit-${VERSION}-${TARGET}"
ARCHIVE_NAME="${PKG_ROOT}.${ARCHIVE_EXT}"
ARCHIVE_PATH="${OUT_DIR%/}/${ARCHIVE_NAME}"
SHA_PATH="${ARCHIVE_PATH}.sha256"

# 检查各插件的 hosts 目录。
HOSTS_SRC="$REPO_ROOT/aigit-plus/aigit-agent/hosts"
HOSTS_LIST=()
if [ -d "$HOSTS_SRC" ]; then
    while IFS= read -r h; do
        if [ -n "$h" ]; then HOSTS_LIST+=("hosts/$h"); fi
    done < <(cd "$HOSTS_SRC" && find . -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort)
fi

if [ "$DRY_RUN" -eq 1 ]; then
    echo "[dry-run] 打包计划："
    echo "  版本：    $VERSION（commit: $COMMIT, dirty: $DIRTY）"
    echo "  目标平台：$TARGET"
    echo "  包含程序（${#INCLUDED_BINS[@]} 个）：${INCLUDED_BINS[*]}"
    if [ "${#EXCLUDED_LINES[@]}" -gt 0 ]; then
        echo "  排除程序："
        for line in "${EXCLUDED_LINES[@]}"; do
            echo "    - $line"
        done
    fi
    echo "  宿主包：  ${HOSTS_LIST[*]:-无}"
    echo "  输出包：  $ARCHIVE_PATH"
    echo "  校验文件：$SHA_PATH"
    exit 0
fi

# 检查目标工具链与交叉编译器。
if command -v rustup >/dev/null 2>&1; then
    if ! rustup target list --installed | grep -Fxq "$TARGET"; then
        die "检查目标工具链" \
            "未安装 Rust 目标 $TARGET" \
            "运行：rustup target add $TARGET"
    fi
fi

if [ "$IS_MACOS" -eq 1 ] && [ "$(uname -s)" != "Darwin" ]; then
    # Linux 上交叉编译 macOS 需要专门的 osxcross/SDK，无配置时直接停下说明。
    linker_var="CARGO_TARGET_$(echo "$TARGET" | tr '[:lower:]-' '[:upper:]_')_LINKER"
    if [ -z "${!linker_var:-}" ]; then
        die "检查交叉工具链" \
            "当前机器是 $(uname -s)，未配置 macOS 交叉链接器（$linker_var），无法编译 $TARGET" \
            "请在 macOS 机器上运行本脚本，或先配好 osxcross 并设置 $linker_var"
    fi
fi

if [ "$TARGET" = "x86_64-pc-windows-gnu" ] && [ "$(uname -s)" != "MINGW"* ] && [ "$(uname -s)" != "MSYS"* ]; then
    command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1 \
        || die "检查交叉工具链" "未找到 x86_64-w64-mingw32-gcc" "请先安装 mingw-w64（Ubuntu：sudo apt install gcc-mingw-w64-x86-64）"
    export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-x86_64-w64-mingw32-gcc}"
    export CC_x86_64_pc_windows_gnu="${CC_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-gcc}"
    export AR_x86_64_pc_windows_gnu="${AR_x86_64_pc_windows_gnu:-x86_64-w64-mingw32-ar}"
fi

# 去重 package 列表并编译 release。
BUILD_ARGS=(build --manifest-path "$REPO_ROOT/Cargo.toml" --release --target "$TARGET")
SEEN_PKGS=" "
for pkg in "${INCLUDED_PKGS[@]}"; do
    case "$SEEN_PKGS" in
        *" $pkg "*) ;;
        *)
            BUILD_ARGS+=(-p "$pkg")
            SEEN_PKGS="${SEEN_PKGS}${pkg} "
            ;;
    esac
done

echo "==> 编译 release（target=$TARGET，程序 ${#INCLUDED_BINS[@]} 个）..."
AIGIT_BUILD_COMMIT="$COMMIT" AIGIT_BUILD_DIRTY="$DIRTY" cargo "${BUILD_ARGS[@]}" \
    || die "编译 release" "cargo build 失败（target=$TARGET）" "检查上方编译错误与交叉工具链配置"

TARGET_DIR="$(printf '%s' "$METADATA_JSON" | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')"
BIN_OUT_DIR="$TARGET_DIR/$TARGET/release"

STAGE_DIR="$(mktemp -d "${TMPDIR:-/tmp}/aigit-pkg.XXXXXX")"
trap 'rm -rf "$STAGE_DIR"' EXIT

PKG_DIR="$STAGE_DIR/$PKG_ROOT"
mkdir -p "$PKG_DIR/bin" "$PKG_DIR/hosts"

echo "==> 组装目录 $PKG_ROOT..."
for bin in "${INCLUDED_BINS[@]}"; do
    src="$BIN_OUT_DIR/${bin}${EXT}"
    [ -f "$src" ] || die "收集产物" "未找到编译产物：$src" "确认 cargo build 已成功输出该可执行文件"
    cp "$src" "$PKG_DIR/bin/${bin}${EXT}"
    if [ "$IS_WINDOWS" -eq 0 ]; then
        chmod 0755 "$PKG_DIR/bin/${bin}${EXT}"
    fi
done

if [ -d "$HOSTS_SRC" ]; then
    cp -a "$HOSTS_SRC/." "$PKG_DIR/hosts/"
fi

BUILT_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
DIRTY_LABEL="clean"
if [ "$DIRTY" = "1" ]; then
    DIRTY_LABEL="dirty"
fi

{
    echo "aigit $VERSION"
    echo "target: $TARGET"
    echo "commit: $COMMIT ($DIRTY_LABEL)"
    echo "built_at: $BUILT_AT"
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
    echo ""
    echo "install:"
    if [ "$IS_WINDOWS" -eq 1 ]; then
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
} > "$PKG_DIR/RELEASE.txt"

mkdir -p "$OUT_DIR"
TMP_ARCHIVE="$STAGE_DIR/$ARCHIVE_NAME"

echo "==> 打包 $ARCHIVE_NAME..."
if [ "$ARCHIVE_EXT" = "tar.gz" ]; then
    tar -C "$STAGE_DIR" -czf "$TMP_ARCHIVE" "$PKG_ROOT" \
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
echo "  压缩包：$ARCHIVE_PATH（$SIZE）"
echo "  SHA256：$SHA_PATH（$HASH）"
