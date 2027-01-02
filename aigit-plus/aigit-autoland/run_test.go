package main

import (
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

func TestNarrowedCheckInAnotherWorktree(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("队列更换命令的夹具使用 sh")
	}
	for _, prefix := range []string{"aigit -C ../b run", "cd ../b && aigit run", "cd . && aigit run"} {
		t.Run(prefix, func(t *testing.T) {
			s := setup(t)
			a, b := s.Dir, filepath.Join(s.Root, "b")
			s.Aigit("connect", b)
			s.Install("aigit-run", kittest.Program(t, "aigit-run", "aigit-plus/aigit-run"))
			s.Aigit("autoland", "install")
			listener := filepath.Join(s.Root, "narrow")
			s.Write(listener, "#!/bin/sh\ncase $(cat) in *'\"when\":\"queued\"'*) printf '%s\\n' '"+`{"ok":true,"do":"replace","command":["sh","-c","pwd > ran-in-b"],"note":"narrowed"}`+"' ;; esac\n")
			if err := os.Chmod(listener, 0o700); err != nil {
				t.Fatal(err)
			}
			s.Git("config", "aigit.narrow.program", listener)
			s.Git("config", "aigit-run.before.narrow", "v1")
			s.write("must stay blocked")
			s.check("cargo test --workspace", false)
			s.Env = []string{"AIGIT_AGENT=" + s.session}
			runDir := b
			if strings.HasPrefix(prefix, "cd . ") {
				runDir = a
			}
			d := bash("cross-worktree", prefix+" -- cargo test --workspace", true)
			s.emit("tool.start", d)
			out := s.Run(a, "sh", "-c", d["command"].(string))
			if out.Code != 0 {
				t.Fatalf("%+v", out)
			}
			if got, err := os.ReadFile(filepath.Join(runDir, "ran-in-b")); err != nil || strings.TrimSpace(string(got)) != runDir {
				t.Fatalf("替换后的命令没有在 %s 执行：%q %v", runDir, got, err)
			}
			if err := os.Remove(filepath.Join(runDir, "ran-in-b")); err != nil {
				t.Fatal(err)
			}
			s.emit("tool.end", d)
			if got := s.stop(); !strings.Contains(got, "最近一次检查没过") {
				t.Fatal(got)
			}
			s.want("seed", 0)
			s.check("cargo test --workspace", true)
			s.want("must stay blocked", 0)
		})
	}
}

func TestRunReceipt(t *testing.T) {
	s := setup(t)
	s.Install("aigit-run", kittest.Program(t, "aigit-run", "aigit-plus/aigit-run"))
	s.session = "codex/one"
	s.Aigit("autoland", "install")
	s.Git("config", "aigit-agent.check", "git rev-parse")
	s.write("v1")
	d := bash("one", "aigit run -- git rev-parse --verify refs/heads/test-pass", false)
	d["ok"] = nil
	run := func(agent string, pass bool) {
		s.Env = []string{"AIGIT_AGENT=" + agent}
		out := s.Run(s.Dir, "aigit-run", "--", "git", "rev-parse", "--verify", "refs/heads/test-pass")
		if (out.Code == 0) != pass {
			t.Fatal(out)
		}
	}
	s.emit("tool.start", d)
	run(s.session, false)
	s.emit("tool.end", d)
	if reply := s.stop(); !strings.Contains(reply, "最近一次检查没过") {
		t.Fatal(reply)
	}
	s.want("seed", 0)
	s.Git("branch", "test-pass")
	s.emit("turn.start", fields{})
	s.emit("tool.start", d)
	run("codex/other", true)
	s.emit("tool.end", d)
	s.stop()
	s.want("seed", 0)
	s.emit("turn.start", fields{})
	s.emit("tool.start", d)
	run(s.session, true)
	s.edit("v2")
	s.emit("tool.end", d)
	s.stop()
	s.want("seed", 0)
	s.emit("turn.start", fields{})
	s.emit("tool.start", d)
	s.emit("tool.end", d)
	s.stop()
	s.want("seed", 0)
	// 跳过和重复执行时，即使宿主报成功也不足以解开先前的失败。
	d["ok"] = true
	for _, count := range []int{0, 2} {
		s.emit("turn.start", fields{})
		s.emit("tool.start", d)
		for range count {
			run(s.session, true)
		}
		s.emit("tool.end", d)
		s.stop()
		s.want("seed", 0)
	}
	d["ok"] = nil
	s.emit("turn.start", fields{})
	s.emit("tool.start", d)
	run(s.session, true)
	s.emit("tool.end", d)
	s.want("v2", 0)
	s.Aigit("autoland", "uninstall")
	if out := s.Run(s.Dir, "git", "config", "--get", "aigit-run.before.autoland"); out.Code != 1 {
		t.Fatal(out)
	}
}
