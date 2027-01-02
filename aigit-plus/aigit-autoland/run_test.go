package main

import (
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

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
