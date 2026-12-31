package main

import (
	"encoding/json/v2"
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

// 别的插件靠它分清命令自己失败、超时、没启动成和被打断。
func TestTheResultFileTellsHowItEndedAndLeavesTheOutputAlone(t *testing.T) {
	l := newLab(t)
	run := func(code int, options ...string) map[string]any {
		t.Helper()
		out := l.Run(l.Dir, "aigit-run", append([]string{"--result", l.at("result")}, options...)...)
		equal(t, out.Code, code, out)
		var said map[string]any
		if err := kit.Decode([]byte(l.read("result")), &said); err != nil {
			t.Fatal(err)
		}
		l.remove("result")
		return said
	}
	said := run(7, "--", "sh", "-c", "sleep 0.1; exit 7")
	equal(t, said["exit_code"], any(7.0))
	equal(t, said["passed"], any(false))
	equal(t, said["signal"], nil)
	if said["run_ms"].(float64) < 100 {
		t.Fatal(said)
	}
	said = run(137, "--", "sh", "-c", "kill -9 $$")
	equal(t, said["signal"], any(9.0))
	said = run(notRun, "--", "no-such-program")
	equal(t, said["error"], any("exec"))
	said = run(timedOut, "--timeout", "1", "--", "sh", "-c", "sleep 60 & echo $! > \"$HOME/late.pid\"; wait")
	equal(t, said["timed_out"], any(true))
	equal(t, said["exit_code"], nil)
	equal(t, kit.ProcessAlive(l.pidIn("late.pid")), false)
}

func TestThePluginCanGiveTheWholeEnvironmentAndTheSubmissionTime(t *testing.T) {
	l := newLab(t)
	l.script("cargo", "[ \"$1\" = check ] && echo \"$CARGO_TARGET_DIR ${HOME-none} $AIGIT_AGENT\"\n")
	l.Env = append(l.Env, "AIGIT_AGENT=mock/caller", "KEPT=1")
	cmd := l.Command(l.Dir, "aigit-run", "--as", "plugin", "--submitted", "1700000000123", "--env-stdin", "--",
		"sh", "-c", "cargo check; aigit-run jobs --json > \"$LOG\"")
	cmd.Stdin = strings.NewReader("CARGO_TARGET_DIR=out\x00AIGIT_AGENT=mock/plugin\x00AIGIT_RUN_PARENT=stale\x00" +
		"XDG_STATE_HOME=" + l.at(".local/state") + "\x00LOG=" + l.at("jobs") + "\x00PATH=" + l.at("bin") + ":/usr/bin:/bin\x00")
	c := l.startCmd(cmd)
	equal(t, c.code(), 0, c.err.String())
	equal(t, c.out.String(), "out none mock/plugin\n")
	var seen report
	if err := json.Unmarshal([]byte(l.read("jobs")), &seen); err != nil || len(seen.Jobs) != 1 {
		t.Fatal(l.read("jobs"), err)
	}
	job := seen.Jobs[0]
	equal(t, *job.Agent, "mock/caller")
	equal(t, job.SubmittedAtMS, 1700000000123)
	equal(t, job.Resources[0], buildDir(filepath.Join(l.Dir, "out")))
}

func TestOwnErrorsUseTheirOwnExitCode(t *testing.T) {
	l := newLab(t)
	out := l.Run(l.Dir, "aigit-run", "--json", "--", "no-such-program")
	equal(t, out.Code, notRun, out)
	equal(t, out.Error(), "exec")
	for _, args := range [][]string{{}, {"cargo", "test"}, {"--needs", "", "--", "true"}, {"jobs", "--as", "x"}, {"--recent", "3", "--", "true"},
		{"--full", " ", "--", "true"}, {"--timeout", "0", "--", "true"}, {"jobs", "--result", "x"}} {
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
