package main

import (
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 断言照搬 aigit-test 的 tests/owned_commands.rs，只收拾自己启动的进程和自己的临时目录。
// 编译后清旧结果那条仍归 aigit-test，它要的“是不是最外层”见 before_test.go。

func (l *lab) pidIn(name string) int {
	l.t.Helper()
	pid, err := strconv.Atoi(trimmed(l.read(name)))
	if err != nil {
		l.t.Fatal(err)
	}
	return pid
}

func TestAFinishedCommandReapsItsBackgroundProcess(t *testing.T) {
	for _, exit := range []int{0, 17} {
		t.Run(strconv.Itoa(exit), func(t *testing.T) {
			l := newLab(t)
			unrelated := l.startCmd(l.Command(l.Dir, "sh", "-c", "exec sleep 60"))
			out := l.Run(l.Root, "aigit-run", "--json", "--", "sh", "-c",
				"sleep 60 </dev/null >/dev/null 2>&1 & echo $! > background.pid; exit "+strconv.Itoa(exit))
			equal(t, kit.ProcessAlive(l.pidIn("background.pid")), false, "命令退出后后台进程还在")
			equal(t, unrelated.exited(), false, "不相干的命令被停了")
			equal(t, out.Code, exit, out.Stderr)
			equal(t, out.JSON["passed"], any(exit == 0))
		})
	}
}

func TestArgumentsOutputAndStatusAreForwarded(t *testing.T) {
	l := newLab(t)
	out := l.Run(l.Dir, "aigit", "run", "--", "sh", "-c", `printf '%s\n' "$1" "$2"; echo 'from stderr' >&2; exit 23`,
		"script", "arg with spaces", "--json")
	equal(t, out.Code, 23, out)
	equal(t, out.Stdout, "arg with spaces\n--json\n")
	equal(t, trimmed(out.Stderr), "from stderr")

	out = l.Run(l.Dir, "aigit", "run", "--json", "--", "sh", "-c", "echo command-output; exit 7")
	equal(t, out.Code, 7, out)
	equal(t, out.JSON["exit_code"], any(7.0))
	equal(t, out.JSON["passed"], any(false))
	equal(t, trimmed(out.Stderr), "command-output")
}

func TestCallerMarksDoNotReachTheCommand(t *testing.T) {
	l := newLab(t)
	names := []string{"AIGIT_AGENT", "AIGIT_CARD_ID", "AIGIT_CARD_EXECUTION", "CLAUDE_CODE_SESSION_ID"}
	script := "echo kept=$KEPT"
	l.Env = append(l.Env, "KEPT=1")
	for _, name := range names {
		l.Env = append(l.Env, name+"=outer")
		script += " ${" + name + "-unset}"
	}
	out := l.Run(l.Dir, "aigit-run", "--", "sh", "-c", script)
	equal(t, out.Code, 0, out)
	equal(t, trimmed(out.Stdout), "kept=1"+strings.Repeat(" unset", len(names)))
}

func TestOwnErrorsUseTheirOwnExitCode(t *testing.T) {
	l := newLab(t)
	out := l.Run(l.Dir, "aigit-run", "--json", "--", "no-such-program")
	equal(t, out.Code, notRun, out)
	equal(t, out.Error(), "exec")
	for _, args := range [][]string{{}, {"cargo", "test"}, {"--needs", "", "--", "true"}, {"jobs", "--as", "x"}, {"--recent", "3", "--", "true"}} {
		out := l.Run(l.Dir, "aigit-run", append(args, "--json")...)
		if out.Code != 2 || len(args) != 0 && args[len(args)-1] != "true" && out.Error() != "usage" {
			t.Fatal(args, out)
		}
	}
	equal(t, len(l.jobs()), 0)
}

func TestOnlyItsOwnTemporaryFilesAreRemoved(t *testing.T) {
	l := newLab(t)
	l.Write(l.at("shared/mine"), "preserve me")
	script := `set -eu
test -d "$TMPDIR"
test "$TEMP" = "$TMP" && test "$TEMP" = "$TMPDIR"
test -z "${GIT_CEILING_DIRECTORIES:-}"
echo "$TMPDIR" >> "$HOME/temp-path"
mkdir "$TMPDIR/nested"
if git -C "$TMPDIR/nested" rev-parse --git-dir >/dev/null 2>&1; then exit 1; fi
git -C "$TMPDIR/nested" init -q
git -C "$TMPDIR/nested" rev-parse --git-dir
echo sample > "$TMPDIR/nested/file"
`
	for range 2 {
		out := l.Run(l.Dir, "aigit-run", "--", "sh", "-c", script)
		equal(t, out.Code, 0, out)
	}
	used := strings.Split(trimmed(l.read("temp-path")), "\n")
	equal(t, len(used), 2)
	if used[0] == used[1] {
		t.Fatal("两次不能共用一个临时目录", used)
	}
	for _, dir := range used {
		if rel, err := filepath.Rel(l.Dir, dir); err == nil && filepath.IsLocal(rel) {
			t.Fatal("临时目录在仓库里", dir)
		}
		if _, err := os.Stat(dir); !os.IsNotExist(err) {
			t.Fatal("临时目录没删", dir)
		}
	}
	equal(t, l.read("shared/mine"), "preserve me")
}
