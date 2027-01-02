package main

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

func TestRecordedHistory(t *testing.T) {
	s := newStage(t, "claude")
	bin := filepath.Dir(s.exe)

	s.copy(kittest.Program(t, "aigit-who", "aigit-plus/aigit-who"), filepath.Join(bin, "aigit-who"))
	file := filepath.Join(s.dir, "f")
	for range 2 {
		s.calls++
		s.write(file, "edit\n")
		s.after("PostToolUse", "write", file)
	}
	if empty := s.aigit("", "who", filepath.Join(s.dir, "missing")); len(empty["entries"].([]any)) != 0 {
		t.Fatal(empty)
	}
	got := s.aigit("", "who", file)
	entries := got["entries"].([]any)
	if len(entries) != 2 {
		t.Fatalf("%v %s", got, s.check([]string{"events", "--last", "6"}))
	}
	a, b := entries[0].(map[string]any), entries[1].(map[string]any)
	if a["after_object"] == nil || a["after_object"] != b["before_object"] || b["before_version"] != b["after_version"] {
		t.Fatal(got)
	}
}

func TestDirectCheck(t *testing.T) {
	for _, host := range noticeHosts {
		t.Run(host, func(t *testing.T) {
			s := newStage(t, host)
			s.copy(kittest.Program(t, "aigit-run", "aigit-plus/aigit-run"), filepath.Join(filepath.Dir(s.exe), "aigit-run"))
			s.run("", "aigit-run", "install")
			for _, key := range []string{"aigit.onEvent", "aigit.status"} {
				s.git("-C", s.dir, "config", "--add", key, "test")
			}
			reply := s.after("PreToolUse", "check", "")
			if !strings.Contains(reply, "aigit run -- go test") {
				t.Fatalf("%s: %s", host, reply)
			}
		})
	}
}

// 只允许在隔离目录和系统工具之间查找程序。四家的原生通知走同一份发布入口。
func (s *stage) install(t *testing.T) {
	bin := filepath.Dir(s.exe)

	s.copy(kittest.Program(t, "aigit-setup", ""), filepath.Join(bin, "aigit-setup"))
	for _, name := range []string{"aigit-who", "aigit-run"} {
		s.copy(kittest.Program(t, name, "aigit-plus/"+name), filepath.Join(bin, name))
	}
	s.scene.env = append(slices.DeleteFunc(s.scene.env, func(pair string) bool { return strings.HasPrefix(pair, "PATH=") || strings.HasPrefix(pair, "HOME=") }), "PATH="+bin+":/usr/bin:/bin", "HOME="+s.base, "AIGIT_INSTALL_ROOT="+s.base, "DSH_HOME="+s.base+"/dsh", "CODEX_HOME="+s.base+"/codex")
	args := []string{"setup", "--only", "agent,autoland,run,notice,who"}
	// 发布验收提供整套编好的程序，仍然只在临时 HOME 内启用。
	if full := os.Getenv("AIGIT_TEST_SETUP_BIN"); full != "" {
		for _, name := range strings.Fields("bigfile card crosscheck daemon disk dispatch files fix issue keep line mergedriver park sample test web settings") {
			exe := "aigit-" + name
			s.copy(filepath.Join(full, exe), filepath.Join(bin, exe))
		}
		args = []string{"setup"}
	}
	for range 2 {
		s.aigit("", args...)
	}
	for _, name := range []string{"agent", "autoland", "run", "notice", "who"} {
		if answer := s.aigit("", name, "status"); answer["installed"] != true {
			s.t.Fatal(name, answer)
		}
	}
	s.git("-C", s.main, "config", "--unset-all", "aigit.agent.events", "^reverted$")
	if got := s.aigit("", "agent", "status"); got["installed"] == true {
		s.t.Fatalf("漏登记撤回仍报齐全 %v", got)
	}
	s.aigit("", "agent", "install")
	cmd := exec.Command("git", "config", "--get-all", "aigit-run.before.autoland")
	cmd.Dir, cmd.Env = s.main, s.scene.env
	if out, err := cmd.Output(); err != nil || string(out) != "v1\n" {
		s.t.Fatalf("回执登记 %q %v", out, err)
	}
}
func TestFreshSetup(t *testing.T) {
	for _, host := range noticeHosts {
		t.Run(host, func(t *testing.T) {
			s := buildStage(t, host, true)
			s.fake()
			s.fire(onStart, "startup")
			s.fire(onPrompt, "改一下")
			s.write(s.file(), "setup-"+host+"\n")
			s.tool("write", s.file())
			s.eventually("没有记下版本", func() bool { return len(s.aigit("", "who", "f")["entries"].([]any)) > 0 })
			s.check([]string{"say", s.to, "交付验收", "--when", "turn.end"})
			s.has(s.fire(onStop, ""), "交付验收")
			s.delivered(1)
			s.fire(onStop, "")
			s.eventually("主干没有文件", func() bool { return s.main1() == "setup-"+host })
		})
	}
}

func TestDaemonRestart(t *testing.T) {
	s := buildStage(t, "codex", true)
	s.kill()
	cmd := exec.Command(s.exe, "_tick")
	cmd.Dir, cmd.Env = filepath.Join(s.main, ".git"), s.scene.env
	if out, err := cmd.CombinedOutput(); err != nil || s.pid() == 0 {
		t.Fatalf("启动失败 %v %s", err, out)
	}
	s.aigit("", "agent", "uninstall")
	status := s.scene.status()
	if status.Installed || status.Registration.Any {
		t.Fatal(status)
	}
}

func TestSilentHooks(t *testing.T) {
	s := newStage(t, "codex")
	dir := filepath.Join(s.base, "isolated")
	s.scene.env = append(s.scene.env, "CODEX_HOME="+dir)
	s.git("-C", s.main, "config", "aigit-agent.host.codex.path", s.hookExe)
	for _, id := range []string{"s1", "silent"} {
		s.write(filepath.Join(dir, "sessions", "2027", "01", "02", "rollout-"+id+".jsonl"), fmt.Sprintf(`{"type":"session_meta","payload":{"id":%q,"cwd":%q}}
{"type":"event_msg","timestamp":%q,"payload":{"type":"task_complete"}}
`, id, s.dir, time.Now().UTC().Format(time.RFC3339)))
	}
	alarms := s.scene.status().Alarms
	if len(alarms) != 1 || alarms[0]["session"] != "codex/silent" {
		t.Fatal(alarms)
	}
	s.write(filepath.Join(dir, "sessions", "2027", "01", "02", "rollout-silent.jsonl"), fmt.Sprintf(`{"type":"session_meta","payload":{"id":"silent","cwd":%q}}
{"type":"event_msg","timestamp":%q,"payload":{"type":"task_complete"}}
`, s.dir, time.Now().Add(-time.Hour).UTC().Format(time.RFC3339)))
	if got := s.scene.status().Alarms; len(got) > 0 {
		t.Fatal(got)
	}
}

func TestExternalHost(t *testing.T) {
	s := buildStage(t, "demo", true)
	program, err := filepath.Abs("examples/demo-host/aigit-agent-demo")
	if err != nil {
		t.Fatal(err)
	}
	s.eventually("等待新目录接入", func() bool { return s.aigit("", "plugin", "run")["running"] != true })
	s.git("-C", s.main, "config", "aigit-agent.host.demo.path", program)
	s.aigit("", "setup", "--host", "demo", "--project")
	fire := func(kind string) string {
		cmd := exec.Command(program, "hook", kind)
		cmd.Dir, cmd.Env = s.dir, s.scene.env
		cmd.Stdin = strings.NewReader(`{"session":"walk-s1","prompt":"work"}`)
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("%s %v %s", kind, err, out)
		}
		return string(out)
	}
	s.check([]string{"hosts"}, "demo")
	fire("session_start")
	fire("turn_start")
	s.to = "demo/walk-s1"
	s.check([]string{"sessions"}, s.to)
	s.check([]string{"say", s.to, "收到没有", "--when", "turn.end"})
	var reply map[string]string
	if err := json.Unmarshal([]byte(fire("turn_end")), &reply); err != nil {
		t.Fatal(err)
	}
	s.has(reply["continue"], "收到没有")
	s.delivered(1)
}
