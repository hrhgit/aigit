package main

import (
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/crash"
)

const askBash = `{"v":1,"match":{"type":"tool.ask"},"answer":true}`

func has(t *testing.T, text string, parts ...string) {
	t.Helper()
	for _, part := range parts {
		if !strings.Contains(text, part) {
			t.Errorf("里面没有 %q：%s", part, text)
		}
	}
}

func TestSilentWhenNobodyListens(t *testing.T) {
	s := newScene(t)
	if out := s.bash("c1", "ls"); out != "" {
		t.Fatalf("应当什么都不说：%s", out)
	}
	if got := s.events(); len(got) != 3 || got[0].Type != "session.start" || !got[0].Inferred || got[2].Type != "tool.start" {
		t.Fatalf("事件不对：%+v", got)
	}
}

func TestSeveralAnswersAreMerged(t *testing.T) {
	s := newScene(t)
	s.plugin("bb", askBash, `say {"text":"乙的话","rewrite":{"timeout":9}}`)
	s.plugin("aa", askBash, "sleep 200", `say {"text":"甲的话","rewrite":{"command":"echo new"}}`)
	out := s.bash("c1", "ls")
	has(t, out, `[aa] 甲的话\n\n[bb] 乙的话`, `"command":"echo new"`, `"timeout":9`)
	events := s.events()
	var last *seen
	for i := range events {
		if events[i].Type == "tool.start" {
			last = &events[i]
		}
	}
	if last == nil || last.Data["command"] != "echo new" || last.Data["asked"] != "ls" {
		t.Errorf("tool.start 应当是改写后的：%v", last)
	}

	s.plugin("cc", askBash, `say {"rewrite":{"command":"echo other"}}`)
	out = s.bash("c2", "ls")
	has(t, out, `"timeout":9`, `"command":"ls"`)
	if why := s.why(); len(why[len(why)-1].Result.Notes) != 1 {
		t.Errorf("改得不一样应当留下说明：%+v", why[len(why)-1].Result)
	}

	s.plugin("dd", askBash, `say {"deny":"不许"}`)
	if out = s.bash("c3", "ls"); strings.Contains(out, "updatedInput") {
		t.Errorf("拦下时不该再改写：%s", out)
	}
	has(t, out, `"permissionDecision":"deny"`, "[dd] 不许")
	events = s.events()
	if last := events[len(events)-1]; last.Type != "tool.ask" {
		t.Errorf("拦下后不该有 %s", last.Type)
	}
}

// 一家出任何问题都当它没意见，别家照常。
func TestBadPluginsHaveNoSay(t *testing.T) {
	s := newScene(t)
	s.plugin("good", askBash, `say {"text":"好的"}`)
	s.plugin("slow", `{"v":1,"match":{"type":"tool.ask"},"answer":true,"timeout":0.3}`, "sleep 5000")
	s.plugin("broken", askBash, "crash 出了岔子")
	s.plugin("flaky", askBash, "crash-once", `say {"text":"又好了"}`)
	s.plugin("wrong", askBash, `say {"txt":"写错了"}`)
	s.plugin("more", askBash, `say {"continue":"此刻接不住"}`)
	began := time.Now()
	out := s.bash("c1", "ls")
	if took := time.Since(began); took > 3*time.Second {
		t.Errorf("等了 %s", took)
	}
	has(t, out, `[flaky] 又好了\n\n[good] 好的`)
	why := s.why()[0]
	for _, a := range why.Answers {
		if bad := a.By == "slow" || a.By == "broken" || a.By == "wrong"; bad != (a.Error != "") {
			t.Errorf("%s 的错误是 %q", a.By, a.Error)
		}
	}
	times := map[string]int{}
	for _, c := range s.crashes() {
		if c.Kind == crash.Plugin {
			times[c.Plugin]++
		}
	}
	if times["broken"] != 2 || times["flaky"] != 1 || len(times) != 2 {
		t.Errorf("插件崩溃记成了 %v", times)
	}
}

func TestContinueKeepsTheTurnOpen(t *testing.T) {
	s := newScene(t)
	s.plugin("more", `{"v":1,"match":{"type":"turn.end","data":{"again":false}},"answer":true}`, `say {"continue":"还没做完"}`)
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "做"})
	has(t, s.hook(payload{"hook_event_name": "Stop", "stop_hook_active": false}), `"decision":"block"`, "还没做完")
	if out := s.hook(payload{"hook_event_name": "Stop", "stop_hook_active": true}); out != "" {
		t.Errorf("第二次应当停下：%s", out)
	}
	types := ""
	for _, e := range s.events() {
		types += " " + e.Type
	}
	if types != " session.start turn.start turn.end hook.replied turn.end session.idle" {
		t.Errorf("顺序不对：%s", types)
	}
}

// 大块内容要了才给。
func TestWantedContent(t *testing.T) {
	s := newScene(t)
	s.plugin("plain", `{"v":1,"match":{"type":"tool.end"}}`)
	s.plugin("full", `{"v":1,"match":{"type":"tool.end"},"answer":true,"want":["output","input"]}`)
	s.hook(payload{"hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_use_id": "c1",
		"tool_input": map[string]any{"command": "ls"}, "tool_response": map[string]any{"stdout": "很长的输出", "stderr": "", "interrupted": false}})
	s.eventually("plain 没收到", func() bool { return len(s.got("plain")) == 1 })
	with, _ := s.got("full")[0]["with"].(map[string]any)
	if with["output"] != "很长的输出" || with["input"] != `{"command":"ls"}` {
		t.Errorf("要的没给：%v", with)
	}
	if _, ok := s.got("plain")[0]["with"]; ok {
		t.Error("没要却给了")
	}
}

func TestWrongRegistrationIsReported(t *testing.T) {
	s := newScene(t)
	s.plugin("good", askBash, `say {"text":"好的"}`)
	s.plugin("typo", `{"v":1,"match":{"typ":"tool.ask"}}`)
	s.plugin("future", `{"v":2,"match":{}}`)
	has(t, s.bash("c1", "ls"), "好的")
	if st := s.status(); len(st.Problems) != 2 || len(st.Plugins) != 1 {
		t.Errorf("状态里应当报出两处：%+v", st)
	}
}

// 不在接入 aigit 的仓库里时，连底座都不启动。
func TestOutsideARepository(t *testing.T) {
	s := newScene(t)
	inside := s.dir
	s.dir = s.base
	if out := s.bash("c1", "ls"); out != "" || s.pid() != 0 {
		t.Errorf("不该理会：%q，底座 %d", out, s.pid())
	}
	s.dir = inside
}
