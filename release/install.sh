#!/bin/sh
# aigit Linux / macOS 薄引导安装脚本。
#
# 只做三件事：找包并核对 SHA256、解压出 core/bin/aigit 交给 `aigit plugins apply`（或 rollback）、
# 以及把统一稳定入口目录 `~/.local/aigit/bin` 写入 shell PATH。
# 插件依赖解析、原子切版、tx.json 整批回退、全局技能同步与全仓库热切换全部由 `aigit plugins` 负责。

set -eu

INSTALL_ROOT="${AIGIT_INSTALL_ROOT:-$HOME/.local/aigit}"
RELEASE_DIR="${AIGIT_RELEASE_DIR:-$HOME/aigit-releases}"
BASE_URL="${AIGIT_RELEASE_URL:-}"
FROM=""
REQ_VERSION=""
TARGET=""
SET_NAME=""
SHA256_EXPECT=""
SHA256_FILE=""
ROLLBACK=0
FORCE=0
DRY_RUN=0
NO_MODIFY_PATH=0
NO_INSTALL_SKILL=0
TMP_WORK=""

cleanup() {
    if [ -n "$TMP_WORK" ] && [ -d "$TMP_WORK" ]; then rm -rf "$TMP_WORK"; fi
}
trap cleanup EXIT INT TERM

die() {
    step="$1"; reason="$2"; hint="${3:-}"
    printf '安装失败（步骤：%s）：%s\n' "$step" "$reason" >&2
    if [ -n "$hint" ]; then printf '建议：%s\n' "$hint" >&2; fi
    exit 1
}

usage() {
    cat <<'EOF'
用法：
  install.sh [选项] [<本地压缩包或 URL>]

默认从本机发行目录（$AIGIT_RELEASE_DIR 或 ~/aigit-releases）找本机平台的最新版本安装或升级。
仅在显式指定 --base-url 或环境变量 AIGIT_RELEASE_URL 时才从网络下载。

选项：
  --from <路径或URL>     指定安装包（.tar.gz），默认校对同路径的 .sha256
  --version <X.Y.Z>      安装指定版本（本机目录或 --base-url 下查找）
  --set <default|multi|all> 选择清单安装组合（默认 default）
  --rollback             委托 `aigit plugins rollback` 整批退回上一次事务
  --base-url <URL>       显式指定下载基地址（须配合 --version；也可用 AIGIT_RELEASE_URL）
  --target <triple>      显式指定目标平台（默认自动识别）
  --sha256 <hex>         直接指定 64 位期望 SHA256
  --sha256-file <路径>   指定 .sha256 校验文件（本地或 URL）
  --install-dir <目录>   安装根目录（默认 $AIGIT_INSTALL_ROOT 或 ~/.local/aigit）
  --no-modify-path       不修改 shell 启动文件
  --no-install-skill     不同步全局 AI 技能（SKILL.md）
  --force                允许同版本重装或降级
  --dry-run              仅预演安装计划，不改任何文件
  -h, --help             显示帮助
EOF
}

detect_target() {
    os="$(uname -s)"
    arch="$(uname -m)"
    case "$os" in
        Linux)
            case "$arch" in
                x86_64|amd64) printf 'x86_64-unknown-linux-gnu' ;;
                aarch64|arm64) printf 'aarch64-unknown-linux-gnu' ;;
                *) die "识别平台" "不支持的 Linux 架构：$arch" "支持 x86_64 与 aarch64" ;;
            esac ;;
        Darwin)
            case "$arch" in
                arm64|aarch64) printf 'aarch64-apple-darwin' ;;
                x86_64) printf 'x86_64-apple-darwin' ;;
                *) die "识别平台" "不支持的 macOS 架构：$arch" "支持 arm64 与 x86_64" ;;
            esac ;;
        *) die "识别平台" "当前脚本仅支持 Linux/macOS（检测到：$os）" "Windows 请运行 release/install.ps1" ;;
    esac
}

is_url() {
    case "$1" in
        http://*|https://*|file://*) return 0 ;;
        *) return 1 ;;
    esac
}

download_file() {
    url="$1"; dest="$2"; step="$3"
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --retry 2 --connect-timeout 15 -o "$dest" "$url" \
            || die "$step" "下载失败：$url" "检查网络与 URL，或使用 --from 指定本地压缩包"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$dest" "$url" \
            || die "$step" "下载失败：$url" "检查网络与 URL，或使用 --from 指定本地压缩包"
    else
        die "$step" "系统缺少 curl 或 wget" "安装 curl 或 wget，或用 --from 指定本地压缩包"
    fi
}

compute_sha256() {
    file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print tolower($1)}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file" | awk '{print tolower($1)}'
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 "$file" | awk '{print tolower($NF)}'
    else
        die "计算 sha256" "找不到 sha256sum / shasum / openssl" "请先安装其中之一"
    fi
}

validate_version() {
    ver="$1"
    case "$ver" in
        ""|*/*|*..*|*" "*) die "校验版本号" "非法版本号：$ver" "版本号应形如 0.4.0" ;;
    esac
    if ! printf '%s\n' "$ver" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$'; then
        die "校验版本号" "版本号不符合 SemVer 格式：$ver" "版本号应形如 0.4.0 或 0.4.1-dev.10+abcd1234"
    fi
}

infer_version_from_name() {
    base="$(basename "$1")"
    case "$base" in
        aigit-*.tar.gz)
            rest="${base#aigit-}"; rest="${rest%.tar.gz}"
            for suffix in -x86_64-unknown-linux-gnu -aarch64-unknown-linux-gnu -x86_64-apple-darwin -aarch64-apple-darwin -x86_64-pc-windows-gnu; do
                case "$rest" in *"$suffix") printf '%s' "${rest%"$suffix"}"; return 0 ;; esac
            done ;;
    esac
}

current_core_version() {
    cur_json="$INSTALL_ROOT/core/current.json"
    [ -f "$cur_json" ] || return 1
    awk '
    { buf = buf $0 }
    END {
        if (match(buf, /"history"[[:space:]]*:[[:space:]]*\[[^]]*\]/)) {
            s = substr(buf, RSTART, RLENGTH)
            last = ""
            while (match(s, /"[^"]+"/)) {
                tok = substr(s, RSTART + 1, RLENGTH - 2)
                if (tok != "history") last = tok
                s = substr(s, RSTART + RLENGTH)
            }
            if (last != "") { print last; exit 0 }
        }
        exit 1
    }' "$cur_json"
}

# 按 SemVer 比较两个版本：$1 > $2 返回 0，相等返回 1，小于返回 2（忽略 +build）。
semver_cmp() {
    awk -v a="$1" -v b="$2" '
    function split_ver(v, out,    p, plus, dash, core, pre, n, i) {
        plus = index(v, "+"); if (plus > 0) v = substr(v, 1, plus - 1)
        dash = index(v, "-")
        if (dash > 0) { core = substr(v, 1, dash - 1); pre = substr(v, dash + 1) }
        else { core = v; pre = "" }
        n = split(core, p, ".")
        out["maj"] = p[1] + 0; out["min"] = p[2] + 0; out["pat"] = p[3] + 0; out["pre"] = pre
    }
    BEGIN {
        split_ver(a, A); split_ver(b, B)
        if (A["maj"] != B["maj"]) exit (A["maj"] > B["maj"] ? 0 : 2)
        if (A["min"] != B["min"]) exit (A["min"] > B["min"] ? 0 : 2)
        if (A["pat"] != B["pat"]) exit (A["pat"] > B["pat"] ? 0 : 2)
        if (A["pre"] == "" && B["pre"] == "") exit 1
        if (A["pre"] == "") exit 0
        if (B["pre"] == "") exit 2
        na = split(A["pre"], pa, "."); nb = split(B["pre"], pb, ".")
        m = (na < nb ? na : nb)
        for (i = 1; i <= m; i++) {
            if (pa[i] == pb[i]) continue
            da = (pa[i] ~ /^[0-9]+$/); db = (pb[i] ~ /^[0-9]+$/)
            if (da && db) exit (pa[i] + 0 > pb[i] + 0 ? 0 : 2)
            if (da != db) exit (da ? 2 : 0)
            exit (pa[i] > pb[i] ? 0 : 2)
        }
        if (na == nb) exit 1
        exit (na > nb ? 0 : 2)
    }'
}

find_local_version_archive() {
    cand="$1/$2/aigit-$2-$3.tar.gz"
    if [ -f "$cand" ]; then printf '%s' "$cand"; return 0; fi
    return 1
}

find_latest_local_archive() {
    rel_dir="$1"; tgt="$2"
    best_ver=""; best_path=""
    for vdir in "$rel_dir"/*; do
        [ -d "$vdir" ] || continue
        ver="$(basename "$vdir")"
        printf '%s\n' "$ver" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$' || continue
        cand="$vdir/aigit-${ver}-${tgt}.tar.gz"
        [ -f "$cand" ] || continue
        if [ -z "$best_ver" ]; then
            best_ver="$ver"; best_path="$cand"
        else
            rc=0; semver_cmp "$ver" "$best_ver" || rc=$?
            if [ "$rc" -eq 0 ]; then best_ver="$ver"; best_path="$cand"; fi
        fi
    done
    [ -n "$best_ver" ] || return 1
    cur="$(current_core_version || true)"
    if [ -n "$cur" ]; then
        rc=0; semver_cmp "$cur" "$best_ver" || rc=$?
        if [ "$rc" -eq 0 ]; then
            printf '%s\t\n' "$cur"
            return 0
        fi
    fi
    printf '%s\t%s\n' "$best_ver" "$best_path"
}

detect_shell_rc() {
    case "$(basename "${SHELL:-sh}")" in
        zsh)  printf '%s' "$HOME/.zshrc" ;;
        bash) printf '%s' "$HOME/.bashrc" ;;
        fish) printf '%s' "$HOME/.config/fish/conf.d/aigit.fish" ;;
        *)    printf '%s' "$HOME/.profile" ;;
    esac
}

append_path_if_missing() {
    rc_file="$1"; line="$2"; bin_dir="$3"
    if [ -f "$rc_file" ] && grep -Fq "$bin_dir" "$rc_file" 2>/dev/null; then
        if [ "$DRY_RUN" -eq 1 ]; then printf '[dry-run] PATH 已存在于 %s，无需修改\n' "$rc_file"; fi
        return 0
    fi
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] 将向 %s 添加一行：%s\n' "$rc_file" "$line"
        return 0
    fi
    mkdir -p "$(dirname "$rc_file")"
    if [ -f "$rc_file" ]; then printf '\n# aigit\n%s\n' "$line" >> "$rc_file"
    else printf '# aigit\n%s\n' "$line" > "$rc_file"; fi
    printf '已更新 %s，添加：%s\n' "$rc_file" "$line"
}

ensure_path() {
    bin_dir="$INSTALL_ROOT/bin"
    if [ "$NO_MODIFY_PATH" -eq 1 ]; then
        printf '已指定 --no-modify-path，跳过修改 shell 配置。请手动把 %s 加入 PATH。\n' "$bin_dir"
        return 0
    fi
    rc_file="$(detect_shell_rc)"
    profile_file="$HOME/.profile"
    posix_line="export PATH=\"$bin_dir:\$PATH\""
    if [ "$(basename "${SHELL:-sh}")" = "fish" ]; then
        append_path_if_missing "$rc_file" "fish_add_path \"$bin_dir\"" "$bin_dir"
    else
        append_path_if_missing "$rc_file" "$posix_line" "$bin_dir"
    fi
    if [ "$rc_file" != "$profile_file" ]; then
        append_path_if_missing "$profile_file" "$posix_line" "$bin_dir"
    fi
}

print_next_steps() {
    bin_dir="$INSTALL_ROOT/bin"
    if [ "$bin_dir" = "$HOME/.local/aigit/bin" ]; then display_bin='$HOME/.local/aigit/bin'; else display_bin="$bin_dir"; fi
    rc_file="$(detect_shell_rc)"
    profile_file="$HOME/.profile"
    if [ "$(basename "${SHELL:-sh}")" = "fish" ]; then cur_cmd="fish_add_path \"$display_bin\""; else cur_cmd="export PATH=\"$display_bin:\$PATH\""; fi
    in_path=0
    case ":${PATH:-}:" in *":$bin_dir:"*) in_path=1 ;; esac
    if [ "$in_path" -eq 1 ]; then
        printf '下一步：在目标仓库目录里运行 aigit setup（初始化中心、启用插件并接入宿主 hook）。\n'
    elif [ "$NO_MODIFY_PATH" -eq 1 ]; then
        if [ "$rc_file" = "$profile_file" ]; then files="$profile_file"; else files="$rc_file 和 $profile_file"; fi
        printf '下一步：\n'
        printf '  1. 加入 PATH：当前终端先执行 %s（持久生效请添加到 %s）\n' "$cur_cmd" "$files"
        printf '  2. 在目标仓库目录里运行 aigit setup。\n'
    else
        printf '下一步：\n'
        printf '  1. 生效 PATH：新开终端（图形界面或 IDE 宿主需重启），或当前终端执行：%s\n' "$cur_cmd"
        printf '  2. 在目标仓库目录里运行 aigit setup。\n'
    fi
}

require_arg() {
    [ "$2" -ge 2 ] || die "参数解析" "$1 缺少参数" "运行 install.sh --help 查看用法"
}

EXPLICIT_VERSION=0
while [ $# -gt 0 ]; do
    case "$1" in
        --from|--archive) require_arg "$1" $#; FROM="$2"; shift 2 ;;
        --version) require_arg "$1" $#; REQ_VERSION="${2#v}"; EXPLICIT_VERSION=1; shift 2 ;;
        --set) require_arg "$1" $#; SET_NAME="$2"; shift 2 ;;
        --rollback) ROLLBACK=1; shift ;;
        --base-url) require_arg "$1" $#; BASE_URL="${2%/}"; shift 2 ;;
        --target) require_arg "$1" $#; TARGET="$2"; shift 2 ;;
        --sha256) require_arg "$1" $#; SHA256_EXPECT="$(printf '%s' "$2" | tr '[:upper:]' '[:lower:]')"; shift 2 ;;
        --sha256-file) require_arg "$1" $#; SHA256_FILE="$2"; shift 2 ;;
        --install-dir) require_arg "$1" $#; INSTALL_ROOT="$2"; shift 2 ;;
        --no-modify-path) NO_MODIFY_PATH=1; shift ;;
        --no-install-skill) NO_INSTALL_SKILL=1; shift ;;
        --force) FORCE=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        -h|--help) usage; exit 0 ;;
        -*) die "参数解析" "未知选项：$1" "运行 install.sh --help 查看用法" ;;
        *)
            [ -z "$FROM" ] || die "参数解析" "多余的位置参数：$1" "只接受一个本地压缩包路径或 URL"
            FROM="$1"; shift ;;
    esac
done

if [ -n "$REQ_VERSION" ]; then validate_version "$REQ_VERSION"; fi

# 路径一：--rollback 直接委托给底座 `aigit plugins rollback`
if [ "$ROLLBACK" -eq 1 ]; then
    if [ -n "$FROM" ] || [ -n "$REQ_VERSION" ]; then
        die "参数解析" "--rollback 不能与 --from 或 --version 同时使用" "退回直接运行：sh release/install.sh --rollback"
    fi
    aigit_bin="$INSTALL_ROOT/bin/aigit"
    [ -x "$aigit_bin" ] || die "退回版本" "当前没有已安装的 aigit（$aigit_bin 不存在）" "请先安装一个版本"
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] '
        exec "$aigit_bin" plugins rollback --install-dir "$INSTALL_ROOT" --dry-run
    fi
    exec "$aigit_bin" plugins rollback --install-dir "$INSTALL_ROOT"
fi

# 路径二：查找发行包（本机目录 / --from / 显式 --base-url）
if [ -z "$TARGET" ]; then TARGET="$(detect_target)"; fi
if [ "$RELEASE_DIR" != "/" ]; then RELEASE_DIR="${RELEASE_DIR%/}"; fi
BASE_URL="${BASE_URL%/}"

if [ -z "$FROM" ]; then
    if [ -n "$BASE_URL" ]; then
        [ -n "$REQ_VERSION" ] || die "确定安装来源" \
            "已指定下载基地址（${BASE_URL}），但未指定版本号（--version）" \
            "从网络安装请加上 --version <X.Y.Z>，或去掉 --base-url / AIGIT_RELEASE_URL 从本机目录（${RELEASE_DIR}）安装"
        FROM="${BASE_URL}/v${REQ_VERSION}/aigit-${REQ_VERSION}-${TARGET}.tar.gz"
    elif [ -n "$REQ_VERSION" ]; then
        FROM="$(find_local_version_archive "$RELEASE_DIR" "$REQ_VERSION" "$TARGET" || true)"
        [ -n "$FROM" ] || die "查找本机发行包" \
            "在 $RELEASE_DIR 下未找到版本 ${REQ_VERSION}（目标平台 ${TARGET}）的发行包（已查找 $RELEASE_DIR/$REQ_VERSION/aigit-${REQ_VERSION}-${TARGET}.tar.gz）" \
            "请先在仓库根目录运行 release/package.sh --target $TARGET 打包，或用 --from 指定压缩包路径，或通过 AIGIT_RELEASE_DIR / --base-url 指定来源"
    else
        [ -d "$RELEASE_DIR" ] || die "查找本机发行包" \
            "本机发行目录不存在：${RELEASE_DIR}（目标平台：${TARGET}）" \
            "请先在仓库根目录运行 release/package.sh --target $TARGET 打包到 ~/aigit-releases/<版本>/，或用 --from 指定压缩包路径，或通过 AIGIT_RELEASE_DIR / --base-url 指定来源"
        best_entry="$(find_latest_local_archive "$RELEASE_DIR" "$TARGET" || true)"
        [ -n "$best_entry" ] || die "查找本机发行包" \
            "在 $RELEASE_DIR 下未找到目标平台 $TARGET 的发行包（期望 <版本>/aigit-<版本>-${TARGET}.tar.gz）" \
            "请先在仓库根目录运行 release/package.sh --target $TARGET 打包，或用 --from 指定压缩包路径，或通过 AIGIT_RELEASE_DIR / --base-url 指定来源"
        REQ_VERSION="$(printf '%s' "$best_entry" | cut -f1)"
        FROM="$(printf '%s' "$best_entry" | cut -f2-)"
        if [ -z "$FROM" ]; then
            printf '已装的版本 %s 比 %s 里的发行包都新，无需改动。要换成其中某一版，请用 --version 指定。\n' "$REQ_VERSION" "$RELEASE_DIR"
            ensure_path
            exit 0
        fi
        if [ "$DRY_RUN" -eq 0 ]; then
            printf '在本机发行目录 %s 中找到最新版本 %s：%s\n' "$RELEASE_DIR" "$REQ_VERSION" "$FROM"
        fi
    fi
fi

if [ -n "$SHA256_EXPECT" ]; then
    SHA_SOURCE="--sha256 参数"
else
    if [ -z "$SHA256_FILE" ]; then SHA256_FILE="${FROM}.sha256"; fi
    SHA_SOURCE="$SHA256_FILE"
fi

INFERRED_VER="$REQ_VERSION"
if [ -z "$INFERRED_VER" ]; then INFERRED_VER="$(infer_version_from_name "$FROM")"; fi

if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] 安装计划：\n  来源：    %s\n  SHA256：  %s\n  版本：    %s\n  底座目录：%s（入口：%s/bin）\n' \
        "$FROM" "$SHA_SOURCE" "${INFERRED_VER:-<解压后从 release.json 读取>}" "$INSTALL_ROOT" "$INSTALL_ROOT"
    ensure_path
    exit 0
fi

TMP_WORK="$(mktemp -d "${TMPDIR:-/tmp}/aigit-install.XXXXXX")"

# 1. 获取压缩包
if is_url "$FROM"; then
    ARCHIVE_LOCAL="$TMP_WORK/archive.tar.gz"
    printf '正在下载：%s\n' "$FROM"
    download_file "$FROM" "$ARCHIVE_LOCAL" "下载压缩包"
else
    [ -f "$FROM" ] || die "读取压缩包" "找不到本地压缩包：$FROM" "请检查路径是否正确"
    ARCHIVE_LOCAL="$FROM"
fi

# 2. 获取并核对 SHA256
if [ -z "$SHA256_EXPECT" ]; then
    SHA_LOCAL="$TMP_WORK/archive.sha256"
    if is_url "$SHA256_FILE"; then
        download_file "$SHA256_FILE" "$SHA_LOCAL" "获取 sha256"
    else
        [ -f "$SHA256_FILE" ] || die "获取 sha256" "找不到校验文件：$SHA256_FILE" "请把 .sha256 放在压缩包旁，或通过 --sha256 / --sha256-file 指定"
        cp "$SHA256_FILE" "$SHA_LOCAL"
    fi
    SHA256_EXPECT="$(awk 'NF > 0 { print tolower($1); exit }' "$SHA_LOCAL")"
fi

case "$SHA256_EXPECT" in
    ????????????????????????????????????????????????????????????????)
        case "$SHA256_EXPECT" in *[!0-9a-f]*) die "解析 sha256" "期望的 SHA256 不是合法的 64 位十六进制：$SHA256_EXPECT" "检查校验文件内容" ;; esac ;;
    *) die "解析 sha256" "期望的 SHA256 长度不是 64 位：$SHA256_EXPECT" "检查校验文件内容" ;;
esac

SHA256_ACTUAL="$(compute_sha256 "$ARCHIVE_LOCAL")"
[ "$SHA256_ACTUAL" = "$SHA256_EXPECT" ] || die "核对 sha256" \
    "校验不通过！期望：${SHA256_EXPECT}，实际：$SHA256_ACTUAL" \
    "安装包可能已损坏或被篡改，已拒绝安装；请重新下载后重试"
printf 'SHA256 校验通过：%s\n' "$SHA256_ACTUAL"

# 3. 解压并引导运行随包 `core/bin/aigit plugins apply`
EXTRACT_DIR="$TMP_WORK/extract"
mkdir -p "$EXTRACT_DIR"
tar -xzf "$ARCHIVE_LOCAL" -C "$EXTRACT_DIR" || die "解压压缩包" "tar 解压失败：$ARCHIVE_LOCAL" "确认文件是合法的 .tar.gz 压缩包"

EXTRACTED_ROOT=""
if [ -f "$EXTRACT_DIR/release.json" ]; then
    EXTRACTED_ROOT="$EXTRACT_DIR"
else
    for candidate in "$EXTRACT_DIR"/*; do
        if [ -f "$candidate/release.json" ]; then EXTRACTED_ROOT="$candidate"; break; fi
    done
fi
[ -n "$EXTRACTED_ROOT" ] || die "校验压缩包内容" \
    "压缩包缺少 release.json（旧格式安装包不受支持，已保留现有安装）" \
    "请使用新版 release/package.sh 生成的统一发行包"
BOOTSTRAP_AIGIT="$EXTRACTED_ROOT/core/bin/aigit"
[ -f "$BOOTSTRAP_AIGIT" ] || die "校验压缩包内容" "压缩包缺少 core/bin/aigit" "确认这是完整的 aigit 发行包"
chmod 0755 "$BOOTSTRAP_AIGIT"

# 显式传入 --version 时允许切换到指定历史版本（传 --force）。
APPLY_FORCE="$FORCE"
if [ "$EXPLICIT_VERSION" -eq 1 ]; then APPLY_FORCE=1; fi

set -- plugins apply --from "$EXTRACTED_ROOT" --install-dir "$INSTALL_ROOT"
if [ -n "$SET_NAME" ]; then set -- "$@" --set "$SET_NAME"; fi
if [ "$APPLY_FORCE" -eq 1 ]; then set -- "$@" --force; fi
if [ "$NO_INSTALL_SKILL" -eq 1 ]; then set -- "$@" --no-skills; fi

apply_code=0
"$BOOTSTRAP_AIGIT" "$@" || apply_code=$?
case "$apply_code" in
    0|3) ;;
    *) die "应用发行包" "aigit plugins apply 执行失败（退出码 $apply_code）" "查看上方错误并核对安装包完整性" ;;
esac

ensure_path
if [ "$apply_code" -eq 3 ]; then exit 3; fi
print_next_steps
