#!/usr/bin/env bash
# 生成格式 1 中心测试样本（center.tar）。
# 用法：make.sh <旧版 aigit 程序目录> [输出 tar 路径]
# 过渡文件：/srv/aigit 换上格式 2、之后出过一个稳定包，连同升级代码一起删。
set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "用法: $0 <旧版 aigit 程序目录> [输出 tar 路径]" >&2
  exit 1
fi

OLD_BIN_DIR="$(cd "$1" && pwd)"
OLD_AIGIT="$OLD_BIN_DIR/aigit"
if [ ! -x "$OLD_AIGIT" ]; then
  echo "找不到可执行的旧版程序: $OLD_AIGIT" >&2
  exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
OUT_TAR="${2:-$SCRIPT_DIR/center.tar}"
OUT_TAR="$(python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$OUT_TAR")"

TMP_ROOT="$(mktemp -d /tmp/aigit-f1-fixture.XXXXXX)"
trap 'rm -rf "$TMP_ROOT"' EXIT

FAKE_BIN="$TMP_ROOT/fake-bin"
mkdir -p "$FAKE_BIN" "$TMP_ROOT/repo" "$TMP_ROOT/expected"

# 两个虚构的 on-event 外部程序，用来在 meta 里造出 event_seen:* 与 event_failed:*
cat >"$FAKE_BIN/aigit-echo" <<'EOF'
#!/bin/sh
cat >/dev/null
exit 0
EOF
cat >"$FAKE_BIN/aigit-failer" <<'EOF'
#!/bin/sh
cat >/dev/null
echo "simulated plugin failure" >&2
exit 1
EOF
chmod +x "$FAKE_BIN/aigit-echo" "$FAKE_BIN/aigit-failer"

export PATH="$FAKE_BIN:$OLD_BIN_DIR:$PATH"
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME="fixture-user"
export GIT_AUTHOR_EMAIL="fixture@example.invalid"
export GIT_COMMITTER_NAME="fixture-user"
export GIT_COMMITTER_EMAIL="fixture@example.invalid"
export AIGIT_NO_RUNNER=1

aigit_old() {
  "$OLD_AIGIT" "$@"
}

json_field() {
  python3 -c 'import json,sys; d=json.load(sys.stdin); cur=d
for p in sys.argv[1].split("."):
    cur = cur[int(p)] if p.isdigit() else cur[p]
print("" if cur is None else cur)' "$1"
}

REPO="$TMP_ROOT/repo"
WT1="$TMP_ROOT/wt1"
WT2="$TMP_ROOT/wt2"

# 1. 初始化仓库和格式 1 中心
git -C "$REPO" init -q -b main
cat >"$REPO/README.md" <<'EOF'
fixture repo
EOF
printf 'base a\n' >"$REPO/a.txt"
printf 'base b\n' >"$REPO/b.txt"
printf 'base conflict\n' >"$REPO/conflict.txt"
git -C "$REPO" add README.md a.txt b.txt conflict.txt
git -C "$REPO" commit -q -m "initial commit"

aigit_old -C "$REPO" init >/dev/null

# 写入旧版已废弃配置项，验证升级清理
git -C "$REPO" config --local aigit.landHere true
git -C "$REPO" config --local aigit.landingsFrom refs/aigit/unused-from

# 登记两个虚构 on-event 程序
aigit_old -C "$REPO" plugin add echo --on-event >/dev/null
aigit_old -C "$REPO" plugin add failer --on-event >/dev/null
git -C "$REPO" config --local --unset-all aigit.echo.program
git -C "$REPO" config --local --unset-all aigit.failer.program

# 2. 接入工作目录 wt1，完成第一次落地（c1，保留生效供升级后测撤回）
aigit_old -C "$REPO" connect "$WT1" --name wt1 >/dev/null
printf 'from c1\n' >"$WT1/a.txt"
LAND1_JSON="$(aigit_old -C "$WT1" land --title "change one" -m "land change one" --no-wait --json)"
C1="$(printf '%s' "$LAND1_JSON" | json_field entry.change)"
aigit_old -C "$REPO" queue run >/dev/null
aigit_old -C "$WT1" sync >/dev/null
LANDING1="$(aigit_old -C "$REPO" show "$C1" --json | json_field landed.0.main)"

# 3. 完成第二次落地（c2），再用旧版撤回它
printf 'from c2\n' >"$WT1/b.txt"
LAND2_JSON="$(aigit_old -C "$WT1" land --title "change two" -m "land change two" --no-wait --json)"
C2="$(printf '%s' "$LAND2_JSON" | json_field entry.change)"
aigit_old -C "$REPO" queue run >/dev/null
aigit_old -C "$WT1" sync >/dev/null
LANDING2="$(aigit_old -C "$REPO" show "$C2" --json | json_field landed.0.main)"

aigit_old -C "$REPO" revert "$LANDING2" -m "revert change two" --no-wait >/dev/null
aigit_old -C "$REPO" queue run >/dev/null
aigit_old -C "$WT1" sync >/dev/null

# 4. 一次被 pre-land 检查退回的落地（c_hook）
cat >"$REPO/.git/aigit/hooks/pre-land" <<'EOF'
#!/bin/sh
cat >/dev/null
printf '{"decision":"deny","reason":"fixture check rejected"}\n'
EOF
chmod +x "$REPO/.git/aigit/hooks/pre-land"

printf 'denied content\n' >"$WT1/deny.txt"
HOOK_JSON="$(aigit_old -C "$WT1" land --title "hook rejected" -m "try denied" --no-wait --json)"
C_HOOK="$(printf '%s' "$HOOK_JSON" | json_field entry.change)"
aigit_old -C "$REPO" queue run >/dev/null
rm -f "$REPO/.git/aigit/hooks/pre-land"
aigit_old -C "$WT1" abandon >/dev/null

# 5. 一次并不上被退回的落地（c_conflict）
aigit_old -C "$REPO" connect "$WT2" --name wt2 >/dev/null
printf 'conflict from wt1\n' >"$WT1/conflict.txt"
PUB_CF="$(aigit_old -C "$WT1" publish --title "conflict change" --json)"
C_CONFLICT="$(printf '%s' "$PUB_CF" | json_field status.change.id)"
V_CONFLICT="$(printf '%s' "$PUB_CF" | json_field status.version.commit)"

printf 'conflict from wt2\n' >"$WT2/conflict.txt"
LAND3_JSON="$(aigit_old -C "$WT2" land --title "winner change" -m "land winner" --no-wait --json)"
C_WINNER="$(printf '%s' "$LAND3_JSON" | json_field entry.change)"
aigit_old -C "$REPO" queue run >/dev/null

printf '{"op":"enqueue","change":"%s","version":"%s","message":"try conflict"}\n' \
  "$C_CONFLICT" "$V_CONFLICT" | aigit_old -C "$REPO" request >/dev/null
aigit_old -C "$REPO" queue run >/dev/null

git -C "$REPO" worktree remove --force "$WT2"
aigit_old -C "$WT1" abandon >/dev/null

# 6. 留一个接着的工作目录（wt1）和进行中的改动（c_open）
printf 'work in progress\n' >"$WT1/wip.txt"
PUB_OPEN="$(aigit_old -C "$WT1" publish --title "open wip" --json)"
C_OPEN="$(printf '%s' "$PUB_OPEN" | json_field status.change.id)"

# 7. 触发一次 main 分支 dirty 对齐让 branch_note 写入 meta，再清干净，并跑事件投递
printf 'dirty\n' >"$REPO/README.md"
aigit_old -C "$REPO" status --no-plugins >/dev/null || true
git -C "$REPO" checkout -- README.md
aigit_old -C "$REPO" status --no-plugins >/dev/null
aigit_old -C "$REPO" plugin run >/dev/null || true

# 核对旧版队列为空且命令行记号齐全
sqlite3 "$REPO/.git/aigit/state.db" \
  "INSERT OR IGNORE INTO meta(key, value) VALUES('spread_gen', '3');
   INSERT OR IGNORE INTO meta(key, value) VALUES('spread_owed', '');
   INSERT OR IGNORE INTO meta(key, value) VALUES('queue_durable', '1');
   INSERT OR IGNORE INTO meta(key, value) VALUES('branch_note', '');"

# 8. 保存旧版程序输出供升级后比对
aigit_old -C "$REPO" status --no-plugins --json >"$TMP_ROOT/expected/status_repo.json"
aigit_old -C "$WT1" status --no-plugins --json >"$TMP_ROOT/expected/status_wt1.json"
aigit_old -C "$REPO" ls --json >"$TMP_ROOT/expected/ls_open.json"
aigit_old -C "$REPO" ls --all --json >"$TMP_ROOT/expected/ls_all.json"
aigit_old -C "$REPO" show "$C1" --json >"$TMP_ROOT/expected/show_landed.json"
aigit_old -C "$REPO" show "$C2" --json >"$TMP_ROOT/expected/show_reverted.json"
aigit_old -C "$REPO" show "$C_HOOK" --json >"$TMP_ROOT/expected/show_hook_rejected.json"
aigit_old -C "$REPO" show "$C_CONFLICT" --json >"$TMP_ROOT/expected/show_conflict_rejected.json"
aigit_old -C "$REPO" show "$C_OPEN" --json >"$TMP_ROOT/expected/show_open.json"
aigit_old -C "$REPO" queue ls --all --json >"$TMP_ROOT/expected/queue_ls_all.json"
aigit_old -C "$REPO" events --since 0 --json >"$TMP_ROOT/expected/events.json"
git -C "$REPO" log --first-parent --format='%H %s' refs/aigit/main >"$TMP_ROOT/expected/git_log_main.txt"

LAST_SEQ="$(sqlite3 "$REPO/.git/aigit/state.db" "SELECT COALESCE(MAX(seq), 0) FROM events;")"
EVENT_SEEN_ECHO="$(sqlite3 "$REPO/.git/aigit/state.db" "SELECT value FROM meta WHERE key='event_seen:echo';")"
python3 - <<PY >"$TMP_ROOT/expected/meta.json"
import json
print(json.dumps({
    "tmp_root": "$TMP_ROOT",
    "c1": "$C1",
    "landing1": "$LANDING1",
    "c2": "$C2",
    "landing2": "$LANDING2",
    "c_hook": "$C_HOOK",
    "c_conflict": "$C_CONFLICT",
    "c_winner": "$C_WINNER",
    "c_open": "$C_OPEN",
    "last_event_seq": int("$LAST_SEQ"),
    "event_seen_echo": "$EVENT_SEEN_ECHO",
}, indent=2))
PY

# 9. 精简体积并干净收拢 WAL
rm -f "$REPO/.git/hooks/"*.sample
rm -f "$REPO/.git/aigit/queue.log" "$REPO/.git/aigit/plugin.log"
rm -rf "$REPO/.git/aigit/tmp"
sqlite3 "$REPO/.git/aigit/state.db" "PRAGMA wal_checkpoint(TRUNCATE);" >/dev/null
rm -f "$REPO/.git/aigit/state.db-wal" "$REPO/.git/aigit/state.db-shm"

# 打包为相对路径（repo、wt1、expected）
mkdir -p "$(dirname "$OUT_TAR")"
tar -C "$TMP_ROOT" -cf "$OUT_TAR" repo wt1 expected
ls -lh "$OUT_TAR"
