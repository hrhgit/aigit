//go:build unix

package main

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

// 跑的时候占住所在的工作目录。

const untilRemoved = `touch "$HOME/$1"; while test -f "$HOME/$1"; do sleep 0.05; done`

// occupy 从别的目录在 dir 里跑一条命令，删掉 marker 才结束。
func (l *lab) occupy(dir, marker string, env ...string) *child {
	l.t.Helper()
	cmd := l.Command(l.Dir, "aigit-run", "-C", dir, "--", "sh", "-c", untilRemoved, "sh", marker)
	cmd.Env = append(cmd.Env, env...)
	c := l.startCmd(cmd)
	l.until("命令已经启动", func() bool {
		if c.exited() {
			l.t.Fatal("提前退出", c.err.String())
		}
		return l.has(marker)
	})
	return c
}

func (l *lab) finish(c *child, marker string) {
	l.t.Helper()
	l.remove(marker)
	equal(l.t, c.code(), 0, c.err.String())
}

func (l *lab) head(dir string) string { l.t.Helper(); return l.gitIn(dir, "rev-parse", "HEAD") }

// session 接好 claude 适配器并在 dir 里开一个会话。
func (l *lab) session(dir, id string) func(name string, payload map[string]any) kittest.Out {
	l.t.Helper()
	l.Install("aigit-agent", kittest.Program(l.t, "aigit-agent", "aigit-plus/aigit-agent"))
	l.Install("aigit-agent-hook", kittest.Program(l.t, "aigit-agent-hook", "aigit-plus/aigit-agent/hook"))
	adapter := l.at("bin/aigit-agent-hook")
	l.Git("config", "--local", "aigit-agent.host.claude.path", adapter)
	hook := func(name string, payload map[string]any) kittest.Out {
		l.t.Helper()
		payload["hook_event_name"], payload["session_id"], payload["cwd"] = name, id, dir
		data, err := json.Marshal(payload)
		if err != nil {
			l.t.Fatal(err)
		}
		cmd := l.Command(dir, adapter, "claude")
		cmd.Stdin = strings.NewReader(string(data))
		c := l.startCmd(cmd)
		return kittest.Out{Code: c.code(), Stdout: c.out.String(), Stderr: c.err.String()}
	}
	equal(l.t, hook("SessionStart", map[string]any{"source": "startup"}).Code, 0)
	equal(l.t, hook("UserPromptSubmit", map[string]any{"prompt": "work"}).Code, 0)
	return hook
}

func TestABackgroundRunKeepsTheTreeStableAndLeavesTheSessionFree(t *testing.T) {
	l := newLab(t)
	target, peer := l.connect("target-work"), l.connect("peer")
	hook := l.session(l.Dir, "session-a")
	before := l.gitIn(l.Dir, "rev-parse", "refs/aigit/main")
	command := `cd "$HOME/target-work/a" && aigit run -- sh -c 'touch "$HOME/running"; while test -f "$HOME/running"; do sleep 0.05; done; cat file.txt'`
	tool := func() map[string]any {
		return map[string]any{"tool_name": "Bash", "tool_use_id": "build-in-b",
			"tool_input": map[string]any{"command": command, "run_in_background": true}}
	}
	equal(t, hook("PreToolUse", tool()).Code, 0)
	equal(t, len(l.holds(l.Dir)), 0)
	cmd := l.Command(l.Dir, "sh", "-c", command)
	cmd.Env = append(cmd.Env, "AIGIT_AGENT=claude/session-a")
	c := l.startCmd(cmd)
	l.until("命令已经启动", func() bool { return l.has("running") })
	after := tool()
	after["tool_response"] = map[string]any{"backgroundTaskId": "build-task"}
	equal(t, hook("PostToolUse", after).Code, 0)
	afterLaunch := l.holds(l.Dir)
	equal(t, hook("Stop", map[string]any{"background_tasks": []any{
		map[string]any{"id": "build-task", "type": "shell", "command": command}}}).Code, 0)

	main := l.land(peer, "a/file.txt", "from peer\n")
	l.until("会话的目录跟上主干", func() bool { return l.head(l.Dir) == main })
	during, active, session := l.head(target), l.holds(target), l.holds(l.Dir)
	l.finish(c, "running")
	equal(t, during, before, "命令还在跑，文件不能变")
	equal(t, c.out.String(), "ok\n")
	equal(t, len(active), 1)
	equal(t, len(afterLaunch), 0)
	equal(t, len(session), 0)
	equal(t, len(l.holds(target)), 0)
	// 下一次平常的落地把漏掉的也带进来。
	next := l.land(peer, "next.txt", "after run\n")
	l.until("占过的目录跟上主干", func() bool { return l.head(target) == next })
	text, err := os.ReadFile(filepath.Join(target, "a/file.txt"))
	if err != nil {
		t.Fatal(err)
	}
	equal(t, string(text), "from peer\n")
}

func TestThePrimaryCheckoutIsProtectedImmediatelyAfterInit(t *testing.T) {
	l := newLab(t)
	c := l.occupy(l.Dir, "running")
	during := l.holds(l.Dir)
	l.finish(c, "running")
	equal(t, len(during), 1)
	equal(t, len(l.holds(l.Dir)), 0)
}

func TestTheDirectoryCanLandWhileItsFilesStayPut(t *testing.T) {
	l := newLab(t)
	dir := l.connect("work")
	l.Install("aigit-autoland", kittest.Program(l.t, "aigit-autoland", "aigit-plus/aigit-autoland"))
	l.Aigit("autoland", "install")
	hook := l.session(dir, "own")
	before := l.gitIn(l.Dir, "rev-parse", "refs/aigit/main")
	l.Write(filepath.Join(dir, "other.txt"), "own edit\n")
	c := l.occupy(dir, "running")
	stop := func() kittest.Out { return hook("Stop", map[string]any{"background_tasks": []any{}}) }
	first := stop()
	l.settle()
	onMain := l.gitIn(dir, "show", "refs/aigit/main:other.txt")
	// 第一次落地还等着跟上时又完成一轮，不能因为命令在跑就一直催它继续。
	second := stop()
	during := l.head(dir)
	l.finish(c, "running")
	equal(t, first.Code, 0, first)
	equal(t, second.Code, 0, second)
	equal(t, trimmed(second.Stdout), "")
	equal(t, onMain, "own edit")
	equal(t, during, before)
	l.aigitIn(dir, "publish", "--catch-up")
	equal(t, l.head(dir), l.gitIn(l.Dir, "rev-parse", "refs/aigit/main"))
}

func TestConcurrentRunsRenewAndCancellationOnlyFreesItsOwnHold(t *testing.T) {
	l := newLab(t)
	dir := l.connect("work")
	field := func(name string) any { return l.holds(dir)[0].(map[string]any)[name] }
	first := l.occupy(dir, "first")
	key, until := field("key"), field("until").(float64)
	second := l.occupy(dir, "second")
	together := l.holds(dir)
	l.stop(second)
	equal(t, len(together), 2)
	equal(t, len(l.holds(dir)), 1)
	l.until("剩下的占位续上", func() bool {
		time.Sleep(250 * time.Millisecond)
		equal(t, field("key"), key)
		return field("until").(float64) > until
	})
	l.finish(first, "first")
	equal(t, len(l.holds(dir)), 0)
}

func TestFailedRenewalsLeaveTheCommandRunningAndAreRetried(t *testing.T) {
	l := newLab(t)
	dir := l.connect("work")
	l.script("flaky-aigit", `if test -f "$HOME/refuse"; then
  case "$*" in *--for*) echo x >> "$HOME/refused"
    echo '{"ok":false,"error":"busy","message":"test"}'; exit 1;; esac
fi
exec "$HOME/bin/aigit" "$@"
`)
	c := l.occupy(dir, "running", "AIGIT_EXE="+l.at("bin/flaky-aigit"))
	until := func() float64 {
		if holds := l.holds(dir); len(holds) > 0 {
			return holds[0].(map[string]any)["until"].(float64)
		}
		return 0
	}
	first := until()
	l.Write(l.at("refuse"), "")
	l.until("两次没续上", func() bool {
		equal(t, c.exited(), false, "命令被停了")
		return l.has("refused") && strings.Count(l.read("refused"), "x") >= 2
	})
	l.remove("refuse")
	l.until("又续上了", func() bool {
		time.Sleep(250 * time.Millisecond)
		return until() > first
	})
	l.finish(c, "running")
	equal(t, len(l.holds(dir)), 0)
	equal(t, strings.Count(c.err.String(), "目录占位没续上"), 1, c.err.String())
}

func TestItStillRunsWithoutAigitOrAConnectedDirectory(t *testing.T) {
	l := newLab(t)
	plain := l.at("plain")
	l.Git("init", "-q", plain)
	// 插件可能在建中心之前就写了自己的数据。
	l.Write(filepath.Join(plain, ".git/aigit/test/x"), "")
	for dir, exe := range map[string]string{plain: l.at("bin/aigit"), l.connect("connected"): l.at("no-aigit")} {
		cmd := l.Command(dir, "aigit-run", "--", "sh", "-c", "exit 23")
		cmd.Env = append(cmd.Env, "AIGIT_EXE="+exe)
		c := l.startCmd(cmd)
		equal(t, c.code(), 23, c.err.String())
	}
	if _, err := os.Stat(filepath.Join(plain, ".git/aigit-hold")); err == nil {
		t.Fatal("没接入的目录不该有占位")
	}
}

func TestACancelledCommandReapsItsGroupAndScratch(t *testing.T) {
	l := newLab(t)
	c := l.start(l.Root, "--", "sh", "-c", `sleep 60 & echo $! > child; echo "$TMPDIR" > scratch; touch active; wait`)
	l.until("命令起了后台进程", func() bool { return l.has("active") })
	pid, scratch := l.pidIn("child"), trimmed(l.read("scratch"))
	equal(t, kit.ProcessAlive(pid), true)
	l.stop(c)
	equal(t, kit.ProcessAlive(pid), false)
	if _, err := os.Stat(scratch); err == nil {
		t.Fatal("临时目录没删", scratch)
	}
}

// 只强行杀掉 aigit-run 自己。下一个来看队列的替它收拾，占位没人续就到期。
func TestAKilledRunnerIsCleanedUpByTheNextOne(t *testing.T) {
	l := newLab(t)
	dir := l.connect("work")
	c := l.start(dir, "--needs", "one", "--", "sh", "-c",
		`trap '' TERM; sleep 60 & echo $! > "$HOME/child"; echo "$TMPDIR" > "$HOME/scratch"; touch "$HOME/active"; wait`)
	l.until("命令起了后台进程", func() bool { return l.has("active") })
	c.running()
	pid, scratch := l.pidIn("child"), trimmed(l.read("scratch"))
	held := l.holds(dir)[0].(map[string]any)["until"].(float64)
	if err := c.Process.Signal(syscall.SIGKILL); err != nil {
		t.Fatal(err)
	}
	<-c.done
	equal(t, kit.ProcessAlive(pid), true, "用例要求命令这时还活着")
	next := l.start(dir, "--needs", "one", "--json", "--", "sh", "-c", `! kill -0 $(cat "$HOME/child") 2>/dev/null`)
	next.passes()
	if _, err := os.Stat(scratch); err == nil {
		t.Fatal("临时目录没删", scratch)
	}
	equal(t, len(l.jobs()), 0)
	if left := held - float64(time.Now().Unix()); left > leaseSecs {
		t.Fatal("没人续的占位不该更久", left)
	}
	l.until("占位到期", func() bool { return len(l.holds(dir)) == 0 })
}
