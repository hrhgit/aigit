package main

import (
	"bytes"
	"encoding/json/v2"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

const patience = 30 * time.Second

// lab 是接入了 aigit 的临时仓库，bin 里只有 aigit 和 aigit-run。
type lab struct {
	*kittest.Repo
	t *testing.T
}

func newLab(t *testing.T) *lab {
	t.Helper()
	t.Parallel()
	l := &lab{kittest.New(t), t}
	l.Install("aigit-run", kittest.Program(t, "aigit-run", "aigit-plus/aigit-run"))
	for _, file := range []string{"a/file.txt", "b/file.txt", "other.txt"} {
		l.Write(filepath.Join(l.Dir, file), "ok\n")
	}
	l.Git("add", "-A")
	l.Git("commit", "-qm", "init")
	l.Aigit("init")
	return l
}

func (l *lab) at(name string) string { return filepath.Join(l.Root, name) }

func (l *lab) has(name string) bool {
	_, err := os.Stat(l.at(name))
	return err == nil
}

func (l *lab) read(name string) string {
	l.t.Helper()
	data, err := os.ReadFile(l.at(name))
	if err != nil {
		l.t.Fatal(err)
	}
	return string(data)
}

func (l *lab) remove(name string) {
	l.t.Helper()
	if err := os.Remove(l.at(name)); err != nil {
		l.t.Fatal(err)
	}
}

// script 在 bin 里放一个假程序。
func (l *lab) script(name, text string) {
	l.t.Helper()
	path := filepath.Join(l.Root, "bin", name)
	l.Write(path, "#!/bin/sh\n"+text)
	if err := os.Chmod(path, 0o755); err != nil {
		l.t.Fatal(err)
	}
}

func (l *lab) connect(name string) string {
	l.t.Helper()
	l.Aigit("connect", l.at(name))
	return l.at(name)
}

func (l *lab) aigitIn(dir string, args ...string) map[string]any {
	l.t.Helper()
	out := l.Run(dir, "aigit", append(args, "--json")...)
	if out.Code != 0 {
		l.t.Fatalf("aigit %v：%s%s", args, out.Stdout, out.Stderr)
	}
	return out.JSON
}

func (l *lab) gitIn(dir string, args ...string) string {
	l.t.Helper()
	return l.Git(append([]string{"-C", dir}, args...)...)
}

// land 改一个文件并落地，等后台收尾。
func (l *lab) land(dir, file, text string) string {
	l.t.Helper()
	l.Write(filepath.Join(dir, file), text)
	l.aigitIn(dir, "land")
	l.settle()
	return l.gitIn(l.Dir, "rev-parse", "refs/aigit/main")
}

func (l *lab) settle() {
	l.t.Helper()
	l.until("后台队列停下", func() bool { return l.aigitIn(l.Dir, "queue", "run")["running"] == false })
}

func (l *lab) holds(dir string) []any {
	l.t.Helper()
	holds, _ := l.aigitIn(dir, "hold")["holds"].([]any)
	return holds
}

func (l *lab) until(what string, done func() bool) {
	l.t.Helper()
	for deadline := time.Now().Add(patience); !done(); time.Sleep(25 * time.Millisecond) {
		if time.Now().After(deadline) {
			l.t.Fatalf("一直没等到：%s\n%v", what, l.jobs())
		}
	}
}

func (l *lab) report(args ...string) map[string]any {
	l.t.Helper()
	out := l.Run(l.Root, "aigit-run", append([]string{"jobs", "--json"}, args...)...)
	if out.Code != 0 || out.JSON["ok"] != true {
		l.t.Fatalf("jobs：%s%s", out.Stdout, out.Stderr)
	}
	return out.JSON
}

func rows(list any) []map[string]any {
	var all []map[string]any
	for _, row := range list.([]any) {
		all = append(all, row.(map[string]any))
	}
	return all
}

func (l *lab) jobs() []map[string]any { l.t.Helper(); return rows(l.report()["jobs"]) }
func (l *lab) recent() []map[string]any {
	l.t.Helper()
	return rows(l.report("--recent", "10")["recent"])
}

func (l *lab) job(pid int) map[string]any {
	l.t.Helper()
	for _, job := range l.jobs() {
		if job["pid"] == float64(pid) {
			return job
		}
	}
	return nil
}

// child 是一个还在跑的 aigit run。
type child struct {
	*exec.Cmd
	l        *lab
	out, err bytes.Buffer
	done     chan struct{}
}

func (l *lab) startCmd(cmd *exec.Cmd) *child {
	l.t.Helper()
	c := &child{Cmd: cmd, l: l, done: make(chan struct{})}
	cmd.Stdout, cmd.Stderr = &c.out, &c.err
	cmd.WaitDelay = 200 * time.Millisecond // 留下的后台进程拿着管道时不陪着等
	if err := cmd.Start(); err != nil {
		l.t.Fatal(err)
	}
	go func() { _ = cmd.Wait(); close(c.done) }()
	l.t.Cleanup(func() {
		select {
		case <-c.done:
		default:
			_ = cmd.Process.Kill()
			<-c.done
		}
	})
	return c
}

func (l *lab) start(dir string, args ...string) *child {
	l.t.Helper()
	return l.startCmd(l.Command(dir, "aigit-run", args...))
}

func (c *child) pid() int { return c.Process.Pid }

func (c *child) exited() bool {
	select {
	case <-c.done:
		return true
	default:
		return false
	}
}

func (c *child) code() int {
	c.l.t.Helper()
	select {
	case <-c.done:
	case <-time.After(patience):
		c.l.t.Fatalf("%v 一直没退出：%s", c.Args, c.err.String())
	}
	return c.ProcessState.ExitCode()
}

// passes 等它跑完，用于带 --json 的命令。
func (c *child) passes() {
	c.l.t.Helper()
	code := c.code()
	var said map[string]any
	if err := json.Unmarshal(c.out.Bytes(), &said); err != nil || code != 0 || said["passed"] != true {
		c.l.t.Fatalf("%v 退出码 %d：%s%s", c.Args, code, c.out.String(), c.err.String())
	}
}

func (c *child) running() {
	c.l.t.Helper()
	c.l.until("命令已经启动", func() bool {
		job := c.l.job(c.pid())
		return job != nil && job["command"] != nil
	})
}

func (c *child) queued() {
	c.l.t.Helper()
	c.l.until("排上队", func() bool {
		job := c.l.job(c.pid())
		return job != nil && job["state"] == "waiting" && job["command"] == nil
	})
}

func equal[T comparable](t *testing.T, got, want T, about ...any) {
	t.Helper()
	if got != want {
		t.Fatalf("得到 %v，应当是 %v %v", got, want, about)
	}
}

func trimmed(text string) string { return strings.TrimSpace(text) }
