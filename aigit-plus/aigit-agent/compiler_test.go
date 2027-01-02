package main

import (
	"encoding/json/v2"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

func TestCodexCompilerHintForAllFailingPackages(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("夹具中的 Cargo 工具链需要同一 HOME")
	}
	cargo, err := exec.LookPath("cargo")
	if err != nil {
		t.Fatal(err)
	}
	s := newStage(t, "codex")
	s.copy(kittest.Program(t, "aigit-test", ""), filepath.Join(filepath.Dir(s.exe), "aigit-test"))
	reader := s.dir
	s.dir = filepath.Join(s.base, "peer")
	s.aigit("", "connect", s.dir)
	s.write(filepath.Join(s.dir, ".gitignore"), "target/\n")
	s.write(filepath.Join(s.dir, "Cargo.toml"), "[workspace]\nmembers = ['app', 'peer', 'bridge', 'leaf']\nresolver = '2'\n")
	for _, name := range []string{"app", "peer", "bridge", "leaf"} {
		manifest := "[package]\nname = '" + name + "'\nversion = '0.1.0'\nedition = '2021'\n"
		code := "pub fn value() -> u32 { 1 }\n"
		switch name {
		case "app", "peer":
			code = "pub fn value() -> u32 { false }\n"
		}
		switch name {
		case "app":
			manifest += "[dependencies]\nbridge = { path = '../bridge' }\n"
		case "bridge":
			manifest += "[dependencies]\nleaf = { path = '../leaf' }\n"
		}
		s.write(filepath.Join(s.dir, name, "Cargo.toml"), manifest)
		s.write(filepath.Join(s.dir, name, "src/lib.rs"), code)
	}
	lock := exec.Command(cargo, "generate-lockfile", "--offline")
	lock.Dir = s.dir
	if out, err := lock.CombinedOutput(); err != nil {
		t.Fatalf("%v %s", err, out)
	}
	s.aigit("codex/peer", "land", "-m", "seed Rust workspace")
	s.dir = reader
	s.aigit(s.to, "merge")
	args := []string{"check", "--offline", "--locked", "--message-format=json", "--workspace", "--keep-going", "-j2"}
	cmd := "cargo " + strings.Join(args, " ")
	hint := func(id string) string {
		t.Helper()
		raw := s.raw
		p := raw(onStep, "")
		p["tool_use_id"], p["tool_input"] = id, payload{"command": cmd}
		s.raw = func(string, string) payload { return p }
		defer func() { s.raw = raw }()
		s.fire("", "")
		check := exec.Command(cargo, args...)
		check.Dir = s.dir
		out, err := check.Output()
		if exit, ok := err.(*exec.ExitError); !ok || exit.ExitCode() != 101 {
			t.Fatalf("%v %s", err, out)
		}
		packages := map[string]bool{}
		for line := range strings.Lines(string(out)) {
			var e struct {
				Reason  string                 `json:"reason"`
				Target  struct{ Name string }  `json:"target"`
				Message struct{ Level string } `json:"message"`
			}
			if json.Unmarshal([]byte(line), &e, json.MatchCaseInsensitiveNames(true)) == nil && e.Reason == "compiler-message" && e.Message.Level == "error" {
				packages[e.Target.Name] = true
			}
		}
		if len(packages) != 2 || !packages["app"] || !packages["peer"] {
			t.Fatal(packages)
		}
		p["hook_event_name"], p["tool_response"] = "PostToolUse", string(out)
		return s.fire("", "")
	}
	const notice = "这个目录的改动都在失败的包和它们的依赖之外"
	if got := hint("check-all"); strings.Count(got, notice) != 1 {
		t.Fatalf("两个包都失败，应提示一次，实际 %q", got)
	}
	s.write(filepath.Join(s.dir, "peer", "README"), "changed here\n")
	s.aigit(s.to, "publish")
	if got := hint("check-after-edit"); strings.Contains(got, notice) {
		t.Fatal(got)
	}
}
