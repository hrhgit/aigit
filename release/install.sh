#!/bin/sh
# aigit 安装、升级与退回脚本（Linux / macOS，POSIX sh）。
# 装到 ~/.local/aigit/<版本>/，~/.local/aigit/current 原子指向当前版本。
# 默认下载地址为占位值，发布仓库与公开策略确定后可通过 AIGIT_RELEASE_URL 或修改此处更新。

set -eu

# 占位默认下载地址（待负责人确定最终托管位置）
DEFAULT_BASE_URL="https://github.com/hrhgit/aigit/releases/download"

INSTALL_ROOT="${AIGIT_INSTALL_ROOT:-$HOME/.local/aigit}"
BASE_URL="${AIGIT_RELEASE_URL:-$DEFAULT_BASE_URL}"
FROM=""
REQ_VERSION=""
TARGET=""
SHA256_EXPECT=""
SHA256_FILE=""
KEEP=3
ROLLBACK=0
NO_MODIFY_PATH=0
FORCE=0
DRY_RUN=0

TMP_WORK=""
STAGE_CLEAN=""
cleanup() {
    if [ -n "$TMP_WORK" ] && [ -d "$TMP_WORK" ]; then rm -rf "$TMP_WORK"; fi
    if [ -n "$STAGE_CLEAN" ] && [ -d "$STAGE_CLEAN" ]; then rm -rf "$STAGE_CLEAN"; fi
}
trap cleanup EXIT INT TERM

usage() {
    cat <<'EOF'
用法：sh release/install.sh [选项] [本地压缩包路径或 URL]

选项：
  --from, --archive <路径|URL>  指定本地 .tar.gz 路径或完整下载地址
  --version <X.Y.Z>             安装或切换到指定版本（已装过则直接切换）
  --rollback                    退回上一版（不删除当前版本）
  --base-url <URL>              下载基地址（默认读 AIGIT_RELEASE_URL 或内置占位地址）
  --target <triple>             覆盖自动识别的目标平台 triple
  --sha256 <hex>                显式指定期望的 SHA256（64 位十六进制）
  --sha256-file <路径|URL>      显式指定 .sha256 文件路径或 URL（默认同路径加 .sha256）
  --keep <N>                    最多保留最近 N 个版本（默认 3）
  --install-dir <目录>          安装根目录（默认 $AIGIT_INSTALL_ROOT 或 ~/.local/aigit）
  --no-modify-path              不修改 shell 启动文件
  --force                       即使同一版本已装好也重新安装
  --dry-run                     只打印将要执行的步骤，不改动磁盘
  -h, --help                    显示本说明
EOF
}

die() {
    printf '安装失败（步骤：%s）：%s\n' "$1" "$2" >&2
    if [ -n "${3:-}" ]; then printf '建议：%s\n' "$3" >&2; fi
    exit 1
}

is_url() {
    case "$1" in http://*|https://*|file://*) return 0 ;; *) return 1 ;; esac
}

validate_version() {
    [ -n "$1" ] || die "检查版本号" "版本号为空" "请通过 --version <X.Y.Z> 指定版本号"
    case "$1" in
        .*|*/*|*\\*|*" "*|*".."*|current)
            die "检查版本号" "版本号不合法：$1" "版本号应类似 0.1.0，不能包含路径分隔符或空格" ;;
    esac
}

detect_target() {
    os="$(uname -s)"
    arch="$(uname -m)"
    case "$arch" in
        x86_64|amd64) arch="x86_64" ;;
        aarch64|arm64) arch="aarch64" ;;
        *) die "识别平台" "不支持的 CPU 架构：$arch" "可用 --target 手动指定目标平台" ;;
    esac
    case "$os" in
        Linux) printf '%s-unknown-linux-gnu\n' "$arch" ;;
        Darwin) printf '%s-apple-darwin\n' "$arch" ;;
        *) die "识别平台" "不支持的操作系统：$os" "Windows 请改用 release/install.ps1" ;;
    esac
}

download_file() {
    url="$1"; dest="$2"; step="$3"
    case "$url" in
        file://*)
            local_src="${url#file://}"
            [ -f "$local_src" ] || die "$step" "找不到文件：$local_src" "检查文件路径是否正确"
            cp "$local_src" "$dest" || die "$step" "复制 $local_src 失败" "检查文件权限与磁盘空间"
            return 0 ;;
    esac
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL "$url" -o "$dest" || die "$step" "下载失败：$url" "检查网络与 URL，或用 --from 指定本地压缩包"
    elif command -v wget >/dev/null 2>&1; then
        wget -qO "$dest" "$url" || die "$step" "下载失败：$url" "检查网络与 URL，或用 --from 指定本地压缩包"
    else
        die "$step" "未找到 curl 或 wget，无法从 URL 下载" "安装 curl/wget，或先手动下载后用 --from 指定本地路径"
    fi
}

compute_sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{ print tolower($1) }'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{ print tolower($1) }'
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 "$1" | awk '{ print tolower($NF) }'
    elif command -v python3 >/dev/null 2>&1; then
        python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$1"
    else
        die "核对 sha256" "未找到 sha256sum、shasum、openssl 或 python3" "请安装 sha256sum 或 python3"
    fi
}

infer_version_from_name() {
    base="$(basename "$1")"
    base="${base%.tar.gz}"; base="${base%.tgz}"
    case "$base" in aigit-*) base="${base#aigit-}" ;; *) return 0 ;; esac
    for suffix in \
        -x86_64-unknown-linux-gnu -aarch64-unknown-linux-gnu \
        -x86_64-unknown-linux-musl -aarch64-unknown-linux-musl \
        -aarch64-apple-darwin -x86_64-apple-darwin \
        -x86_64-pc-windows-gnu -x86_64-pc-windows-msvc -aarch64-pc-windows-msvc
    do
        case "$base" in *"$suffix") base="${base%"$suffix"}"; break ;; esac
    done
    printf '%s' "${base#v}"
}

current_version() {
    if [ -L "$INSTALL_ROOT/current" ]; then
        basename "$(readlink "$INSTALL_ROOT/current")"
    fi
}

is_installed_ver() {
    [ -n "$1" ] && [ -d "$INSTALL_ROOT/$1/bin" ] && [ -e "$INSTALL_ROOT/$1/bin/aigit" ]
}

atomic_switch_current() {
    ver="$1"; link="$INSTALL_ROOT/current"
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] 将原子切换符号链接：%s -> %s\n' "$link" "$ver"
        return 0
    fi
    tmp_link="$INSTALL_ROOT/.current.tmp.$$"
    rm -f "$tmp_link"
    ln -s "$ver" "$tmp_link" || die "切换当前版本" "无法创建临时符号链接 $tmp_link" "检查 $INSTALL_ROOT 目录权限"
    if mv -Tf "$tmp_link" "$link" 2>/dev/null; then
        return 0
    fi
    # macOS BSD mv 不支持 -T，改用 python3 os.replace 保持原子替换；最后退回 ln -sfn。
    if command -v python3 >/dev/null 2>&1; then
        python3 -c 'import os,sys; os.replace(sys.argv[1], sys.argv[2])' "$tmp_link" "$link" \
            || die "切换当前版本" "原子替换 $link 失败" "检查 $INSTALL_ROOT 目录权限"
    else
        rm -f "$tmp_link"
        ln -sfn "$ver" "$link" || die "切换当前版本" "更新符号链接 $link 失败" "检查 $INSTALL_ROOT 目录权限"
    fi
}

write_filtered_history() {
    drop_ver="$1"; push_ver="$2"
    hist="$INSTALL_ROOT/.history"
    tmp_hist="$INSTALL_ROOT/.history.tmp.$$"
    {
        if [ -f "$hist" ]; then
            while IFS= read -r line; do
                [ -n "$line" ] || continue
                if [ "$line" != "$drop_ver" ] && [ "$line" != "$push_ver" ] && is_installed_ver "$line"; then
                    printf '%s\n' "$line"
                fi
            done < "$hist"
        fi
        if [ -n "$push_ver" ]; then printf '%s\n' "$push_ver"; fi
    } > "$tmp_hist"
    mv -f "$tmp_hist" "$hist"
}

prune_old_versions() {
    cur="$1"; hist="$INSTALL_ROOT/.history"; ordered=""
    add_unique() {
        [ -n "$1" ] || return 0
        case " $ordered " in *" $1 "*) return 0 ;; esac
        ordered="${ordered:+$ordered }$1"
    }
    add_unique "$cur"
    if [ -f "$hist" ]; then
        for v in $(awk '{ a[NR]=$0 } END { for (i=NR; i>=1; i--) print a[i] }' "$hist"); do
            if is_installed_ver "$v"; then add_unique "$v"; fi
        done
    fi
    if [ -d "$INSTALL_ROOT" ]; then
        for d in "$INSTALL_ROOT"/*; do
            if [ ! -d "$d" ] || [ -L "$d" ]; then continue; fi
            name="$(basename "$d")"
            if is_installed_ver "$name"; then add_unique "$name"; fi
        done
    fi
    count=0
    for v in $ordered; do
        count=$((count + 1))
        if [ "$count" -gt "$KEEP" ]; then
            if [ "$DRY_RUN" -eq 1 ]; then
                printf '[dry-run] 将清理旧版本：%s（保留最近 %s 个版本）\n' "$INSTALL_ROOT/$v" "$KEEP"
            else
                printf '清理旧版本：%s（保留最近 %s 个版本）\n' "$INSTALL_ROOT/$v" "$KEEP"
                rm -rf "${INSTALL_ROOT:?}/$v"
            fi
        fi
    done
    if [ "$DRY_RUN" -eq 0 ] && [ -f "$hist" ]; then
        write_filtered_history "" ""
    fi
}

detect_shell_rc() {
    case "$(basename "${SHELL:-sh}")" in
        zsh) printf '%s\n' "${ZDOTDIR:-$HOME}/.zshrc" ;;
        bash)
            if [ "$(uname -s)" = "Darwin" ] && [ -f "$HOME/.bash_profile" ] && [ ! -f "$HOME/.bashrc" ]; then
                printf '%s\n' "$HOME/.bash_profile"
            else
                printf '%s\n' "$HOME/.bashrc"
            fi ;;
        fish) printf '%s\n' "${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/aigit.fish" ;;
        *) printf '%s\n' "$HOME/.profile" ;;
    esac
}

ensure_path() {
    bin_dir="$INSTALL_ROOT/current/bin"
    if [ "$bin_dir" = "$HOME/.local/aigit/current/bin" ]; then
        display_bin='$HOME/.local/aigit/current/bin'
    else
        display_bin="$bin_dir"
    fi
    rc_file="$(detect_shell_rc)"
    if [ "$(basename "${SHELL:-sh}")" = "fish" ]; then
        path_line="fish_add_path \"$display_bin\" # aigit"
    else
        path_line="export PATH=\"$display_bin:\$PATH\" # aigit"
    fi
    if [ "$NO_MODIFY_PATH" -eq 1 ]; then
        printf '已指定 --no-modify-path，未修改 shell 启动文件。\n'
        printf '如需加入 PATH，请手动添加：%s\n' "$path_line"
        return 0
    fi
    if [ -f "$rc_file" ] && { grep -Fq "$bin_dir" "$rc_file" || grep -Fq "$display_bin" "$rc_file"; }; then
        printf 'PATH 已配置在 %s，跳过重复添加。\n' "$rc_file"
        return 0
    fi
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] 将更新 shell 启动文件：%s\n[dry-run]   添加行：%s\n' "$rc_file" "$path_line"
        return 0
    fi
    printf '正在更新 shell 启动文件：%s\n  添加行：%s\n' "$rc_file" "$path_line"
    mkdir -p "$(dirname "$rc_file")" || die "配置 PATH" "无法创建目录 $(dirname "$rc_file")" "检查目录权限，或改用 --no-modify-path"
    if [ -f "$rc_file" ] && [ -s "$rc_file" ] && [ -n "$(tail -c 1 "$rc_file" 2>/dev/null || true)" ]; then
        printf '\n' >> "$rc_file" || die "配置 PATH" "无法写入 $rc_file" "检查文件权限，或改用 --no-modify-path"
    fi
    printf '%s\n' "$path_line" >> "$rc_file" || die "配置 PATH" "无法写入 $rc_file" "检查文件权限，或改用 --no-modify-path"
    case ":${PATH:-}:" in
        *":$bin_dir:"*) ;;
        *) printf '新开终端后生效；当前终端可立即执行：%s\n' "$path_line" ;;
    esac
}

require_arg() {
    [ "$2" -ge 2 ] || die "参数解析" "$1 缺少参数" "运行 install.sh --help 查看用法"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --from|--archive) require_arg "$1" $#; FROM="$2"; shift 2 ;;
        --version) require_arg "$1" $#; REQ_VERSION="${2#v}"; shift 2 ;;
        --rollback) ROLLBACK=1; shift ;;
        --base-url) require_arg "$1" $#; BASE_URL="${2%/}"; shift 2 ;;
        --target) require_arg "$1" $#; TARGET="$2"; shift 2 ;;
        --sha256) require_arg "$1" $#; SHA256_EXPECT="$(printf '%s' "$2" | tr '[:upper:]' '[:lower:]')"; shift 2 ;;
        --sha256-file) require_arg "$1" $#; SHA256_FILE="$2"; shift 2 ;;
        --keep) require_arg "$1" $#; KEEP="$2"; shift 2 ;;
        --install-dir) require_arg "$1" $#; INSTALL_ROOT="$2"; shift 2 ;;
        --no-modify-path) NO_MODIFY_PATH=1; shift ;;
        --force) FORCE=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        -h|--help) usage; exit 0 ;;
        -*) die "参数解析" "未知选项：$1" "运行 install.sh --help 查看用法" ;;
        *)
            [ -z "$FROM" ] || die "参数解析" "多余的位置参数：$1" "只接受一个本地压缩包路径或 URL"
            FROM="$1"; shift ;;
    esac
done

case "$KEEP" in ''|*[!0-9]*) die "参数解析" "--keep 必须是正整数：$KEEP" "例如：--keep 3" ;; esac
[ "$KEEP" -ge 1 ] || die "参数解析" "--keep 至少为 1" "例如：--keep 3"
if [ -n "$REQ_VERSION" ]; then validate_version "$REQ_VERSION"; fi

# 路径一：--rollback 退回上一版
if [ "$ROLLBACK" -eq 1 ]; then
    if [ -n "$FROM" ] || [ -n "$REQ_VERSION" ]; then
        die "参数解析" "--rollback 不能与 --from 或 --version 同时使用" "退回直接运行：sh release/install.sh --rollback"
    fi
    cur="$(current_version || true)"
    [ -n "$cur" ] || die "退回版本" "当前没有已安装的 aigit（$INSTALL_ROOT/current 不存在）" "请先安装一个版本"
    hist="$INSTALL_ROOT/.history"; prev=""
    if [ -f "$hist" ]; then
        for v in $(awk '{ a[NR]=$0 } END { for (i=NR; i>=1; i--) print a[i] }' "$hist"); do
            if [ "$v" != "$cur" ] && is_installed_ver "$v"; then prev="$v"; break; fi
        done
    fi
    [ -n "$prev" ] || die "退回版本" "没有可退回的上一版本（当前版本：$cur）" "如需切换其他已装版本，请运行 --version <版本号>"
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] 将从版本 %s 退回到上一版 %s\n' "$cur" "$prev"
        atomic_switch_current "$prev"
        exit 0
    fi
    atomic_switch_current "$prev"
    if [ -f "$hist" ]; then write_filtered_history "$cur" ""; fi
    printf '已从 %s 退回到 %s（%s/current -> %s）。\n' "$cur" "$prev" "$INSTALL_ROOT" "$prev"
    exit 0
fi

# 路径二：仅指定 --version 且该版本已安装（无 --from、无 --force）
if [ -z "$FROM" ] && [ -n "$REQ_VERSION" ] && [ "$FORCE" -eq 0 ] && is_installed_ver "$REQ_VERSION"; then
    cur="$(current_version || true)"
    if [ "$cur" = "$REQ_VERSION" ]; then
        printf '版本 %s 已是当前版本，无需改动。\n' "$REQ_VERSION"
        ensure_path; exit 0
    fi
    if [ "$DRY_RUN" -eq 1 ]; then
        printf '[dry-run] 版本 %s 已安装在 %s/%s，将直接切换（不重新下载）\n' "$REQ_VERSION" "$INSTALL_ROOT" "$REQ_VERSION"
        atomic_switch_current "$REQ_VERSION"; ensure_path; exit 0
    fi
    atomic_switch_current "$REQ_VERSION"
    write_filtered_history "" "$REQ_VERSION"
    ensure_path
    printf '已切换到已安装版本 %s。\n' "$REQ_VERSION"
    exit 0
fi

# 路径三：从本地压缩包或 URL 安装
if [ -z "$TARGET" ]; then TARGET="$(detect_target)"; fi
if [ -z "$FROM" ]; then
    [ -n "$REQ_VERSION" ] || die "确定安装来源" \
        "未指定压缩包路径（--from）也未指定版本号（--version）" \
        "请运行：sh release/install.sh --from <压缩包路径> 或 --version <版本号>（默认地址为占位值 $DEFAULT_BASE_URL，可用 --base-url / AIGIT_RELEASE_URL 指定）"
    FROM="${BASE_URL%/}/v${REQ_VERSION}/aigit-${REQ_VERSION}-${TARGET}.tar.gz"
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
    printf '[dry-run] 安装计划：\n  来源：    %s\n  SHA256：  %s\n  版本：    %s\n  安装目录：%s/%s\n' \
        "$FROM" "$SHA_SOURCE" "${INFERRED_VER:-<解压后从 RELEASE.txt 读取>}" "$INSTALL_ROOT" "${INFERRED_VER:-<版本>}"
    if [ -n "$INFERRED_VER" ]; then
        cur="$(current_version || true)"
        if [ "$cur" = "$INFERRED_VER" ] && [ "$FORCE" -eq 0 ] && is_installed_ver "$INFERRED_VER"; then
            printf '[dry-run] 版本 %s 已是当前版本，校完 SHA256 后无需覆盖。\n' "$INFERRED_VER"
        else
            atomic_switch_current "$INFERRED_VER"
            prune_old_versions "$INFERRED_VER"
        fi
    else
        printf '[dry-run] 将原子切换符号链接：%s/current -> <版本>\n' "$INSTALL_ROOT"
    fi
    ensure_path; exit 0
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
    "校验不通过！期望：$SHA256_EXPECT，实际：$SHA256_ACTUAL" \
    "安装包可能已损坏或被篡改，已拒绝安装；请重新下载后重试"
printf 'SHA256 校验通过：%s\n' "$SHA256_ACTUAL"

# 3. 已知版本且已是当前版本时跳过解压
if [ -n "$INFERRED_VER" ]; then
    validate_version "$INFERRED_VER"
    cur="$(current_version || true)"
    if [ "$FORCE" -eq 0 ] && [ "$cur" = "$INFERRED_VER" ] && is_installed_ver "$INFERRED_VER"; then
        printf '版本 %s 已是当前版本，无需改动。\n' "$INFERRED_VER"
        ensure_path; exit 0
    fi
fi

# 4. 解压到同文件系统的临时目录并校验
mkdir -p "$INSTALL_ROOT" || die "准备安装目录" "无法创建 $INSTALL_ROOT" "检查主目录权限或用 --install-dir 换目录"
STAGE_PARENT="$(mktemp -d "$INSTALL_ROOT/.staging.XXXXXX")"
STAGE_CLEAN="$STAGE_PARENT"

tar -xzf "$ARCHIVE_LOCAL" -C "$STAGE_PARENT" || die "解压压缩包" "tar 解压失败：$ARCHIVE_LOCAL" "确认文件是合法的 .tar.gz 压缩包"

EXTRACTED_ROOT=""
if [ -d "$STAGE_PARENT/bin" ]; then
    EXTRACTED_ROOT="$STAGE_PARENT"
else
    for candidate in "$STAGE_PARENT"/*; do
        if [ -d "$candidate/bin" ]; then EXTRACTED_ROOT="$candidate"; break; fi
    done
fi
[ -n "$EXTRACTED_ROOT" ] || die "校验压缩包内容" "压缩包内未找到 bin/ 目录" "确认这是 aigit 发行包"
[ -f "$EXTRACTED_ROOT/bin/aigit" ] || die "校验压缩包内容" "压缩包 bin/ 下缺少 aigit 可执行文件" "确认这是 aigit 发行包"

VERSION="$INFERRED_VER"
if [ -z "$VERSION" ] && [ -f "$EXTRACTED_ROOT/RELEASE.txt" ]; then
    VERSION="$(awk 'NR == 1 && $1 == "aigit" && NF >= 2 { sub(/^v/, "", $2); print $2; exit }' "$EXTRACTED_ROOT/RELEASE.txt")"
fi
validate_version "$VERSION"

cur="$(current_version || true)"
if [ "$FORCE" -eq 0 ] && [ "$cur" = "$VERSION" ] && is_installed_ver "$VERSION"; then
    printf '版本 %s 已是当前版本，无需改动。\n' "$VERSION"
    ensure_path; exit 0
fi

for f in "$EXTRACTED_ROOT/bin"/*; do
    if [ -f "$f" ]; then chmod 0755 "$f"; fi
done

DEST_DIR="$INSTALL_ROOT/$VERSION"
if [ -d "$DEST_DIR" ]; then
    if [ "$FORCE" -eq 1 ]; then
        BACKUP_DIR="$INSTALL_ROOT/.old-${VERSION}.$$"
        mv "$DEST_DIR" "$BACKUP_DIR" || die "替换版本目录" "无法移走旧的 $DEST_DIR" "检查权限"
        if mv "$EXTRACTED_ROOT" "$DEST_DIR"; then
            rm -rf "$BACKUP_DIR"
        else
            mv "$BACKUP_DIR" "$DEST_DIR" 2>/dev/null || true
            die "写入版本目录" "无法将解压结果移到 $DEST_DIR" "检查权限与磁盘空间"
        fi
    else
        printf '版本 %s 目录已存在，直接切换过去。\n' "$VERSION"
    fi
else
    mv "$EXTRACTED_ROOT" "$DEST_DIR" || die "写入版本目录" "无法将解压结果移到 $DEST_DIR" "检查目录权限"
fi

# 5. 原子切换 current、记历史、清理多余旧版本、更新 PATH
atomic_switch_current "$VERSION"
write_filtered_history "" "$VERSION"
prune_old_versions "$VERSION"
ensure_path

printf '已安装 aigit %s 到 %s（current -> %s）。\n' "$VERSION" "$DEST_DIR" "$VERSION"
if [ -d "$DEST_DIR/hosts" ]; then
    printf '各家宿主插件包位于：%s/current/hosts/\n' "$INSTALL_ROOT"
fi
