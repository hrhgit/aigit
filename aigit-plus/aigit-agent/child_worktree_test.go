package main

import (
	"path/filepath"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

func TestCodexChildWorktreeOwnership(t *testing.T) {
	s := newStage(t, "codex")
	parent := s.dir
	s.copy(kittest.Program(t, "aigit-card", "aigit-plus/aigit-card"), filepath.Join(filepath.Dir(s.exe), "aigit-card"))
	s.aigit("", "card", "install")
	parentCard := s.aigit(s.to, "card", "new", "--goal", "parent")["card"].(map[string]any)["id"].(string)
	childDir := filepath.Join(s.base, "child")
	s.aigit("", "connect", childDir)
	const child = "codex/child"
	fire := func(phase, dir, call string) {
		t.Helper()
		old := s.raw
		defer func() { s.raw = old }()
		s.dir = parent // Codex 从父会话目录运行 hook
		s.raw = func(string, string) payload {
			p := old(onStep, "")
			p["cwd"] = dir
			p["hook_event_name"], p["agent_id"] = phase, "child"
			if call != "" {
				p["tool_use_id"] = call
				p["tool_input"] = payload{"command": "fixture writes f"}
				if phase == "PostToolUse" {
					p["tool_response"] = "done"
				}
			}
			return p
		}
		s.fire("", "")
		s.dir = dir
	}
	fire("SubagentStart", parent, "")
	s.dir = childDir
	childCard := s.aigit(child, "card", "new", "--goal", "child")["card"].(map[string]any)["id"].(string)
	for i, content := range []string{"first\n", "second\n"} {
		fire("PreToolUse", childDir, content)
		s.write(filepath.Join(childDir, "f"), content)
		fire("PostToolUse", childDir, content)
		if i == 0 {
			s.aigit(child, "sync")
		}
		if got := s.aigit(child, "hold", "--list")["holds"].([]any); len(got) != 1 {
			t.Fatalf("子会话仍在改文件，应占着自己的目录，实际 %v", got)
		}
	}
	status := s.aigit("", "status")["status"].(map[string]any)
	change := status["change"].(map[string]any)["id"].(string)
	shown := s.aigit("", "show", change)
	versions := shown["all_versions"].([]any)
	if len(versions) < 2 {
		t.Fatal(versions)
	}
	for _, v := range versions {
		if got := v.(map[string]any)["who"].(map[string]any)["agent"]; got != child {
			t.Fatalf("版本归到 %v，期望 %s", got, child)
		}
	}
	s.aigit(child, "card", "done", childCard, "--result", "改完两次")
	fire("SubagentStop", parent, "")
	s.dir = childDir
	s.eventually("子会话的改动没落地", func() bool {
		var st struct {
			Events []seen
		}
		s.ask(&st, "events", "--last", "20")
		for _, e := range st.Events {
			if e.Type == "aigit.landed" && e.Data["change"] == change {
				return true
			}
		}
		return false
	})
	s.git("-C", childDir, "diff", "--exit-code", "refs/aigit/main", "--", "f")
	state := func(id string) string {
		return s.aigit("", "card", "show", id)["card"].(map[string]any)["state"].(string)
	}
	if got := state(childCard); got != "done" && !strings.EqualFold(got, "closed") {
		t.Fatalf("子任务卡状态 %s", got)
	}
	if got := state(parentCard); got != "active" {
		t.Fatalf("主任务卡状态 %s", got)
	}
}
