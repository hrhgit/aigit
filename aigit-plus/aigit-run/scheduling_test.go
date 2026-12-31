//go:build unix

package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"testing"
)

// 断言照搬 aigit-test 的 tests/scheduling.rs。那边经快检锁测的几条，这里换成 --needs，
// 快检的复用和编号仍由那边测。

const waitForGo = "while [ ! -e \"$HOME/go\" ]; do sleep 0.05; done\n"

func (l *lab) stop(c *child) {
	l.t.Helper()
	if err := c.Process.Signal(syscall.SIGTERM); err != nil {
		l.t.Fatal(err)
	}
	equal(l.t, c.code(), 143, c.err.String())
}

func TestRunLearnsAcrossAgentsButDistinguishesWorkloads(t *testing.T) {
	l := newLab(t)
	run := func(env ...string) {
		cmd := l.Command(l.Root, "aigit-run", "--json", "--", "sh", "-c", "exit 0", "private-argument")
		cmd.Env = append(cmd.Env, env...)
		l.startCmd(cmd).passes()
	}
	run("AIGIT_AGENT=mock/a")
	run("AIGIT_AGENT=mock/b")
	run("AIGIT_AGENT=mock/b", "AIGIT_TEST_LONG=1")
	rows := l.recent()
	equal(t, len(rows), 3)
	if strings.Contains(fmt.Sprint(rows), "private-argument") {
		t.Fatal("历史里不该有命令参数", rows)
	}
	equal(t, rows[2]["agent"], any("mock/a"))
	equal(t, rows[1]["agent"], any("mock/b"))
	equal(t, rows[1]["command_key"], rows[2]["command_key"])
	equal(t, rows[2]["estimated_ms"], nil)
	if rows[2]["run_ms"].(float64) <= 0 {
		t.Fatal(rows[2])
	}
	equal(t, rows[1]["estimated_ms"], rows[2]["run_ms"])
	if rows[0]["command_key"] == rows[1]["command_key"] {
		t.Fatal("要做的事多少不同，不能共用估计")
	}
	equal(t, rows[0]["estimated_ms"], nil)
	for _, row := range rows {
		submitted, started := row["submitted_at_ms"].(float64), row["started_at_ms"].(float64)
		if submitted <= 0 || submitted > started || started > row["finished_at_ms"].(float64) {
			t.Fatal(row)
		}
	}
}

func TestNoWorktreeHoldWhileWaitingForAnOutput(t *testing.T) {
	l := newLab(t)
	target := l.connect("waiting")
	l.script("cargo", "if [ \"$1\" = build ]; then "+waitForGo+"fi\n")
	args := func(verb string) []string {
		return []string{"--json", "--", "cargo", verb, "--target-dir", l.at("shared-target")}
	}
	first := l.start(l.Root, args("build")...)
	first.running()
	queued := l.start(target, args("check")...)
	queued.queued()
	held := l.holds(target)
	l.Write(l.at("go"), "")
	first.passes()
	queued.passes()
	equal(t, len(held), 0)
}

func TestBuildWaitersKeepOrderWithoutHoldingUpOtherOutputs(t *testing.T) {
	l := newLab(t)
	first, peer := l.connect("first"), l.connect("peer")
	l.script("cargo", "echo \"$1\" >> \"$HOME/order\"\nif [ \"$1\" = build ]; then "+waitForGo+"fi\n")
	build := l.start(filepath.Join(first, "a"), "--json", "--", "cargo", "build")
	build.running()
	l.until("编译开始", func() bool { return l.has("order") })
	// 别的插件经 shell 跑的单条命令也认得出编译目录。
	local := l.start(first, "--as", "local", "--json", "--", "sh", "-c", "cargo check")
	local.queued()
	later := l.start(first, "--json", "--", "cargo", "test")
	later.queued()
	independent := l.start(peer, "--json", "--", "cargo", "clippy")
	l.until("别的目录先跑完", func() bool { return strings.Contains(l.read("order"), "clippy") })
	independent.passes()
	equal(t, l.read("order"), "build\nclippy\n")
	equal(t, l.job(local.pid())["source"], any("local"))
	l.Write(l.at("go"), "")
	build.passes()
	local.passes()
	later.passes()
	equal(t, l.read("order"), "build\nclippy\ncheck\ntest\n")
}

func TestExplicitTargetBeatsEnvironmentAndIsSharedAcrossWorktrees(t *testing.T) {
	l := newLab(t)
	peer := l.connect("peer")
	l.script("cargo", "touch \"$HOME/$1\"\nif [ \"$1\" = build ]; then "+waitForGo+"fi\n")
	run := func(dir string, args ...string) *child {
		cmd := l.Command(dir, "aigit-run", append([]string{"--json", "--", l.at("bin/cargo")}, args...)...)
		cmd.Env = append(cmd.Env, "CARGO_TARGET_DIR="+l.at("shared output"))
		return l.startCmd(cmd)
	}
	first := run(l.Dir, "build")
	first.running()
	second := run(peer, "test", "--target-dir", "../shared output")
	second.queued()
	third := run(l.Dir, "check", "--target-dir=own")
	l.until("自己的目录不用等", func() bool { return l.has("check") })
	third.passes()
	equal(t, l.has("test"), false)
	l.Write(l.at("go"), "")
	first.passes()
	second.passes()
	equal(t, l.has("test"), true)
}

func TestANestedRunUsesItsParentsTargetAheadOfAWaitingPeer(t *testing.T) {
	l := newLab(t)
	l.script("aigit-agent", `[ "$1" = whoami ] && printf '{"ok":true,"agent":"mock/session"}\n'`)
	l.script("cargo", "case \"$1\" in\n test) "+waitForGo+` aigit run -- cargo check ;;
 check) touch "$HOME/nested" ;;
 build) test -e "$HOME/nested" ;;
esac
`)
	outer := l.start(l.Dir, "--json", "--", "cargo", "test")
	outer.running()
	peer := l.start(l.Dir, "--json", "--", "cargo", "build")
	peer.queued()
	l.Write(l.at("go"), "")
	l.until("里面的先跑", func() bool { return l.has("nested") })
	outer.passes()
	peer.passes()
	rows := l.recent()
	equal(t, len(rows), 3)
	for _, row := range rows {
		equal(t, row["agent"], any("mock/session"), rows)
	}
}

func TestWaitingForANameIsInterruptible(t *testing.T) {
	l := newLab(t)
	first := l.start(l.Dir, "--needs", "fast", "--json", "--", "sh", "-c", waitForGo)
	first.running()
	second := l.start(l.Dir, "--needs", "fast", "--json", "--", "sh", "-c", "touch \"$HOME/started\"")
	second.queued()
	l.stop(second)
	jobs := l.jobs()
	l.Write(l.at("go"), "")
	first.passes()
	equal(t, len(jobs), 1)
	equal(t, l.has("started"), false)
}

func TestABusyNameLeavesRoomForOtherWorkInAnyRepository(t *testing.T) {
	l := newLab(t)
	other := l.at("separate")
	l.Git("clone", "-q", l.Dir, other)
	named := func(dir, word string) *child {
		return l.start(dir, "--as", "fast", "--needs", "check", "--needs", word, "--json", "--",
			"sh", "-c", "echo "+word+" >> \"$HOME/order\"\n"+waitForGo)
	}
	first := named(l.Dir, "first")
	first.running()
	second := named(other, "second")
	second.queued()
	third := named(l.Dir, "third")
	third.queued()
	l.start(l.Root, "--needs", "elsewhere", "--json", "--", "sh", "-c", "touch free").passes()
	equal(t, l.has("free"), true)
	equal(t, l.read("order"), "first\n")
	l.Write(l.at("go"), "")
	first.passes()
	second.passes()
	third.passes()
	equal(t, l.read("order"), "first\nsecond\nthird\n")
}

func TestManyCommandsRunSideBySide(t *testing.T) {
	l := newLab(t)
	var running []*child
	for i := range 8 {
		running = append(running, l.start(l.Root, "--json", "--", "sh", "-c", "touch \"in-$1\"\n"+waitForGo, "sh", strconv.Itoa(i)))
	}
	l.until("八条都在跑", func() bool {
		return !slices.ContainsFunc([]int{0, 1, 2, 3, 4, 5, 6, 7}, func(i int) bool { return !l.has(fmt.Sprintf("in-%d", i)) })
	})
	l.Write(l.at("go"), "")
	for _, c := range running {
		c.passes()
	}
}

// 真跑到降级太慢，改成把外层整组先降下来，和嵌套在一条跑了很久的命令里一样。
func TestACommandAndAllItsChildrenFollowTheLoweredOuterRun(t *testing.T) {
	if runtime.GOOS != "linux" {
		t.Skip("读 /proc")
	}
	l := newLab(t)
	cmd := l.Command(l.Root, "aigit-run", "--json", "--", "bash", "-m", "-c",
		"sleep 30 & echo $! > child; while [ ! -e go ]; do sleep 0.05; done; kill %1")
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	outer := l.startCmd(cmd)
	l.until("命令起了后台进程", func() bool { return l.has("child") && strings.HasSuffix(l.read("child"), "\n") })
	outer.running()
	pid := int(l.jobs()[0]["command"].(map[string]any)["pid"].(float64))
	nice := func() string {
		stat, err := os.ReadFile(fmt.Sprintf("/proc/%d/stat", pid))
		if err != nil {
			t.Fatal(err)
		}
		return strings.Fields(string(stat[strings.LastIndexByte(string(stat), ')')+1:]))[16]
	}
	if before, _ := strconv.Atoi(nice()); before >= 7 {
		t.Skip("这台机器上本来就低于要测的优先级")
	}
	if out, err := exec.Command("renice", "-n", "7", "-g", strconv.Itoa(outer.pid())).CombinedOutput(); err != nil {
		t.Fatal(string(out), err)
	}
	l.until("跟着外层降", func() bool { return nice() == "7" })
	l.Write(l.at("go"), "")
	outer.passes()
}

func TestInterruptingAQueuedJobRemovesItWithoutStarting(t *testing.T) {
	l := newLab(t)
	l.script("make", "exec sh -c \"$1\"\n")
	make := l.at("bin/make")
	first := l.start(l.Root, "--json", "--", make, waitForGo)
	first.running()
	second := l.start(l.Root, "--json", "--", make, "touch did-start")
	second.queued()
	l.stop(second)
	still := l.jobs()
	l.Write(l.at("go"), "")
	first.passes()
	equal(t, l.has("did-start"), false)
	equal(t, len(still), 1)
	var cancelled []map[string]any
	for _, row := range l.recent() {
		if row["started_at_ms"] == nil {
			cancelled = append(cancelled, row)
		}
	}
	equal(t, len(cancelled), 1)
	if cancelled[0]["submitted_at_ms"].(float64) <= 0 || cancelled[0]["run_ms"] != nil {
		t.Fatal(cancelled)
	}
}
