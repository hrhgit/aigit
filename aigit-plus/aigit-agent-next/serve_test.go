package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"
)

// 仓库里给人照着写的两个样板插件，装上就能用。
func (s *scene) example(program string) {
	s.t.Helper()
	cmd := exec.Command(program, "install")
	cmd.Dir, cmd.Env = s.dir, s.env
	if out, err := cmd.CombinedOutput(); err != nil {
		s.t.Fatalf("装不上：%v %s", err, out)
	}
}

func (s *scene) write(session, kind, path string) string {
	s.t.Helper()
	p := payload{
		"session_id": session, "hook_event_name": kind, "tool_name": "Write", "tool_use_id": fmt.Sprintf("w%d", s.count()),
		"tool_input": map[string]any{"file_path": filepath.Join(s.dir, path), "content": "x"},
	}
	if kind == "PostToolUse" {
		p["tool_response"] = map[string]any{}
	}
	return s.hook(p)
}

func (s *scene) count() int { s.n++; return s.n }

func TestLongRunningExample(t *testing.T) {
	s := newScene(t)
	program := filepath.Join(s.plug, exeName("aigit-overlap"))
	if out, err := exec.Command("go", "build", "-o", program, "../../examples/agent-plugins/overlap").CombinedOutput(); err != nil {
		t.Fatalf("编不过：%s", out)
	}
	s.example(program)
	for _, session := range []string{"s1", "s2"} {
		s.hook(payload{"session_id": session, "hook_event_name": "UserPromptSubmit", "prompt": "开始"})
	}
	if out := s.write("s1", "PreToolUse", "a.txt"); out != "" {
		t.Errorf("没人改过，不该说话：%s", out)
	}
	s.write("s1", "PostToolUse", "a.txt")
	has(t, s.write("s2", "PreToolUse", "a.txt"), "[overlap] a.txt 刚被 claude/s1 改过")
	has(t, s.write("s1", "PostToolUse", "a.txt"), "overlap", "claude/s2 也在改 a.txt")

	// 它被杀了，这次调用照常，重起后接着听、接着答。
	before := pids(t, program)
	if len(before) != 1 {
		t.Fatalf("该一直开着一个，有 %v", before)
	}
	killAll(before)
	s.write("s1", "PostToolUse", "b.txt")
	has(t, s.write("s2", "PreToolUse", "b.txt"), "b.txt 刚被 claude/s1 改过")
	if after := pids(t, program); len(after) != 1 || after[0] == before[0] {
		t.Errorf("重起后是 %v，原来是 %v", after, before)
	}
	// 底座没了，它也跟着退出。
	s.kill()
	s.eventually("插件还开着", func() bool { return len(pids(t, program)) == 0 })
}

func TestShellExample(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("这个样板是 shell 脚本")
	}
	s := newScene(t)
	program := filepath.Join(s.plug, "aigit-pushguard")
	s.copy("../../examples/agent-plugins/pushguard/aigit-pushguard", program)
	s.example(program)
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "开始"})
	has(t, s.bash("c1", "git push --force origin x"), "deny", "[pushguard] 不要强推")
	if out := s.bash("c2", "git push"); out != "" {
		t.Errorf("不是强推也说话了：%s", out)
	}
	s.ran("c3", "git commit -m x", true)
	s.eventually("话没留下", func() bool {
		var got struct{ Messages []said }
		s.ask(&got, "messages")
		return len(got.Messages) == 1
	})
	has(t, s.hook(payload{"hook_event_name": "Stop"}), "更新说明要不要补")
}

// 长开的插件连着没有回音、写来乱的、一起来就退出，都不耽误会话，也不一直陪着等。
func TestBadLongRunningPlugins(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("假插件是 shell 脚本")
	}
	s := newScene(t)
	serves := func(name, body string) {
		program := filepath.Join(s.plug, "aigit-"+name)
		s.file(program, "#!/bin/sh\n"+body)
		if err := os.Chmod(program, 0o700); err != nil {
			t.Fatal(err)
		}
		s.git("-C", s.dir, "config", "aigit."+name+".program", program)
		s.git("-C", s.dir, "config", "aigit-agent.run."+name, "serve")
		s.git("-C", s.dir, "config", "aigit-agent.on."+name, `{"v":1,"match":{"type":"tool.ask"},"answer":true,"timeout":0.3}`)
	}
	serves("gone", "echo 起不来 >&2\nexit 1\n")
	serves("mute", "cat >/dev/null\n")
	serves("mess", "while read line; do echo 乱的; done\n")
	serves("fine", `while read line; do
  n=$(printf '%s' "$line" | sed -n 's/^{"n":\([0-9]*\).*/\1/p')
  [ -n "$n" ] && echo "{\"n\":$n,\"reply\":{\"text\":\"在\"}}"
done
`)
	for i := range 6 {
		began := time.Now()
		has(t, s.bash(fmt.Sprintf("c%d", i), "ls"), "[fine] 在")
		if took := time.Since(began); took > 3*time.Second {
			t.Errorf("第 %d 次等了 %s", i, took)
		}
	}
	problems := map[string]string{}
	for _, w := range s.why() {
		for _, a := range w.Answers {
			problems[a.By] += a.Error + "\n"
		}
	}
	has(t, problems["gone"], "歇", "退出")
	has(t, problems["mute"], "超过 300ms 没回答")
	has(t, problems["mess"], "读不出来")
	if strings.TrimSpace(problems["fine"]) != "" {
		t.Errorf("好的那个出错了：%s", problems["fine"])
	}
	kinds := map[string]bool{}
	for _, c := range s.crashes() {
		kinds[c.Plugin] = true
	}
	if !kinds["gone"] || !kinds["mute"] || kinds["fine"] || len(kinds) > 2 {
		t.Errorf("记下的崩溃是 %v", kinds)
	}
}

// 开着的插件可以临时多听一样，它退出后就不算了。
func TestPluginListensForMore(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("假插件是 shell 脚本")
	}
	s := newScene(t)
	program := filepath.Join(s.plug, "aigit-more")
	s.file(program, `#!/bin/sh
while read line; do
  echo "$line" >>"$0.got"
  n=$(printf '%s' "$line" | sed -n 's/^{"n":\([0-9]*\).*/\1/p')
  [ -n "$n" ] || continue
  case "$line" in
  *'"command":"more"'*) echo '{"op":"on","id":"a","args":{"id":"x","v":1,"match":{"type":"tool.ask","command":"extra"},"answer":true}}' ;;
  *'"command":"less"'*) echo '{"op":"off","id":"b","args":{"id":"x"}}' ;;
  *'"command":"die"'*) exit 1 ;;
  *'"command":"no"'*) echo '{"op":"listen","id":"c","args":{}}' ;;
  esac
  echo "{\"n\":$n,\"reply\":{\"text\":\"听到\"}}"
done
`)
	if err := os.Chmod(program, 0o700); err != nil {
		t.Fatal(err)
	}
	s.git("-C", s.dir, "config", "aigit.more.program", program)
	s.git("-C", s.dir, "config", "aigit-agent.run.more", "serve")
	s.git("-C", s.dir, "config", "aigit-agent.on.more", `{"v":1,"match":{"type":"tool.ask","command":["more","less","die","no"]},"answer":true}`)
	got := func(text string) {
		s.eventually("没收到 "+text, func() bool {
			data, _ := os.ReadFile(program + ".got")
			return strings.Contains(string(data), text)
		})
	}
	hears := func(want bool) {
		t.Helper()
		if out := s.bash(fmt.Sprintf("e%d", s.count()), "extra"); (out != "") != want {
			t.Errorf("该听到是 %v，回的是 %q", want, out)
		}
	}
	hears(false)
	s.bash("c1", "more")
	got(`"id":"a","ok":true`)
	hears(true)
	s.bash("c2", "less")
	got(`"id":"b","ok":true`)
	hears(false)
	s.bash("c3", "more")
	s.eventually("没加上", func() bool { return s.bash(fmt.Sprintf("e%d", s.count()), "extra") != "" })
	s.bash("c4", "die")
	hears(false)
	s.bash("c5", "no")
	got(`"error":"unknown_op"`)
}
