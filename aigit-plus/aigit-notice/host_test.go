package main

import (
	"bytes"
	"encoding/json/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

func TestRemoveDuringSession(t *testing.T) {
	s := setup(t)
	for name, path := range map[string]string{"aigit-agent-next": "aigit-plus/aigit-agent-next", "aigit-agent-hook": "aigit-plus/aigit-agent-next/hook", "aigit-notice": "aigit-plus/aigit-notice", "aigit-card": "aigit-plus/aigit-card"} {
		s.Install(name, kittest.Program(t, name, path))
	}
	home, err := os.MkdirTemp("", "notice")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = os.RemoveAll(home) }()
	s.Env = []string{"AIGIT_AGENT_HOME=" + home}
	s.Git("config", "aigit.notice.program", filepath.Join(s.Root, "bin", "aigit-notice"))
	register := func(action string) {
		if out := s.Run(s.Dir, "aigit-notice", action); out.Code != 0 {
			t.Fatal(out)
		}
	}
	register("install")
	srv := s.Command(s.Dir, "aigit-agent-next", "serve")
	srv.Stderr = os.Stderr
	if err := srv.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = srv.Process.Kill(); _ = srv.Wait() }()
	hook := func(session, phase, id, name string, input fields, output fields) string {
		data, err := json.Marshal(fields{"session_id": session, "cwd": s.Dir, "hook_event_name": phase, "tool_use_id": id, "tool_name": name, "tool_input": input, "tool_response": output, "prompt_id": id, "prompt": "edit"})
		if err != nil {
			t.Fatal(err)
		}
		cmd := s.Command(s.Dir, "aigit-agent-hook", "claude")
		cmd.Stdin = bytes.NewReader(data)
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("%v %s", err, out)
		}
		return string(out)
	}
	edit := func(id string) {
		input := fields{"file_path": filepath.Join(s.Dir, "f")}
		hook("other", "PreToolUse", id, "Edit", input, nil)
		s.Write(filepath.Join(s.Dir, "f"), id)
		hook("other", "PostToolUse", id, "Edit", input, fields{"success": true})
	}
	status := func(id string) string {
		input := fields{"command": "git status --short"}
		hook("reader", "PreToolUse", id, "Bash", input, nil)
		return hook("reader", "PostToolUse", id, "Bash", input, fields{"stdout": " M f\n", "stderr": ""})
	}
	hook("other", "UserPromptSubmit", "a", "", nil, nil)
	hook("reader", "UserPromptSubmit", "b", "", nil, nil)
	edit("first")
	s.want(status("before"), "来源不明")
	s.Git("config", "aigit-agent.origin.card", "v1")
	s.Git("config", "aigit.card.program", filepath.Join(s.Root, "bin", "aigit-card"))
	s.Env = append(s.Env, "AIGIT_AGENT=claude/other")
	created := s.Aigit("card", "new", "--goal", "align fields", "--title", "Name fields")
	id := created["card"].(fields)["id"].(string)
	edit("owned")
	s.want(status("pending"), id, "Name fields", "还没落地")
	s.Aigit("land", "-m", "before card edit")
	s.Env = s.Env[:1]
	hook("reader", "PreToolUse", "see", "Read", fields{"file_path": filepath.Join(s.Dir, "f")}, nil)
	hook("reader", "PostToolUse", "see", "Read", fields{"file_path": filepath.Join(s.Dir, "f")}, fields{"success": true})
	s.Env = append(s.Env, "AIGIT_AGENT=claude/other")
	s.Write(filepath.Join(s.Dir, "f"), "from card\n")
	s.Aigit("land", "-m", "second change")
	s.Env = s.Env[:1]
	commit := s.Git("rev-parse", "refs/aigit/main")
	file := fields{"file_path": filepath.Join(s.Dir, "f")}
	hook("reader", "PreToolUse", "caught", "Edit", file, nil)
	s.Write(filepath.Join(s.Dir, "f"), "mine\n")
	s.want(hook("reader", "PostToolUse", "caught", "Edit", file, fields{"success": true}), id, "Name fields", commit[:8])
	register("uninstall")
	edit("second")
	if got := status("after"); strings.Contains(got, "notice") {
		t.Fatal(got)
	}
	hook("reader", "Stop", "end", "", nil, nil)
}
