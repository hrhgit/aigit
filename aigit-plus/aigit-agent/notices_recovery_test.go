package main

import (
	"encoding/json/v2"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
)

// 收下和送出前后杀掉底座，不丢也不多说。
func TestNoticesSurvive(t *testing.T) {
	for _, host := range noticeHosts {
		if host == "claude" {
			continue
		}
		for _, where := range []string{"say.before", "say.saved", "hook.before", "hook.sending", "hook.answered", "ack.before", "ack.saved"} {
			t.Run(host+"/"+where, func(t *testing.T) {
				t.Parallel()
				s := newStage(t, host)
				s.preLand(`echo '{"decision":"deny","reason":"缺少说明"}'`)
				s.write(s.file(), "v1\n")
				s.dieAt(where)
				s.has(s.fire(onStop, ""), "缺少说明")
				s.died()
				s.delivered(1)
				if got := s.fire(onStop, ""); strings.Contains(got, "· ") {
					t.Error("说了第二次", got)
				}
			})
		}
	}
	for _, where := range []string{"say.before", "say.saved", "hook.before", "hook.sending", "hook.answered"} {
		t.Run(where, func(t *testing.T) {
			t.Parallel()
			s := newStage(t, "claude")
			s.write(s.file(), "v1\n")
			s.tool("check", "")
			s.dieAt(where)
			s.has(s.fire(onStop, ""), "`go test`")
			s.died()
			s.delivered(1)
			if got := s.fire(onStop, ""); strings.Contains(got, "· ") {
				t.Errorf("说了第二次：%s", got)
			}
		})
	}
}

// unheard 跑一次 hook，但宿主那头写不进去。
func (s *stage) unheard(kind, arg string) {
	s.t.Helper()
	deaf, err := os.Open(os.Args[0]) // 只读，写就失败
	if err != nil {
		s.t.Fatal(err)
	}
	defer func() { _ = deaf.Close() }()
	s.stdout = deaf
	defer func() { s.stdout = nil }()
	s.fire(kind, arg)
}

// 写给宿主失败不算说过，要它动手的从外面叫醒它再说，看看就行的下一轮再说。
func TestNoticesUnwritten(t *testing.T) {
	for _, host := range noticeHosts {
		if host == "claude" {
			continue
		}
		t.Run(host, func(t *testing.T) {
			t.Parallel()
			s := newStage(t, host)
			s.preLand(`echo '{"decision":"deny","reason":"缺少说明"}'`)
			s.write(s.file(), "v1\n")
			s.unheard(onStop, "")
			text := s.arrived(1)
			s.has(text, "缺少说明")
			s.remember(s.line(text))
			s.fire(onPrompt, text)
			s.delivered(1)
		})
		t.Run(host+"/被撤回", func(t *testing.T) {
			t.Parallel()
			s := newStage(t, host)
			s.aigit("claude/bob", "revert", s.landAndLeave(""))
			s.sent(1)
			s.unheard(onPrompt, "继续")
			s.fire(onStop, "")
			s.has(s.fire(onPrompt, "再来"), "你落地的", "撤回")
			s.delivered(1)
		})
	}
	t.Run("没进主干", func(t *testing.T) {
		t.Parallel()
		s := newStage(t, "claude")
		s.write(s.file(), "v1\n")
		s.tool("check", "")
		s.unheard(onStop, "")
		text := s.arrived(1)
		s.has(text, "这次的改动没进主干", "`go test`")
		s.remember(s.line(text))
		s.delivered(1)
	})
	t.Run("被撤回", func(t *testing.T) {
		t.Parallel()
		s := newStage(t, "claude")
		s.aigit("claude/bob", "revert", s.landAndLeave(""))
		s.sent(1)
		s.unheard(onPrompt, "继续")
		s.fire(onStop, "")
		s.has(s.fire(onPrompt, "再来"), "你落地的", "撤回")
		s.delivered(1)
	})
}

// 旧回执迟到时，同一个会话正在收另一条撤回通知。只有第二次写出才能结清它。
func TestNoticesLateAck(t *testing.T) {
	for _, host := range noticeHosts {
		t.Run(host, func(t *testing.T) {
			t.Parallel()
			s := newStage(t, host)
			first := s.landAndLeave("")
			s.aigit("claude/bob", "revert", first)
			s.sent(1)
			s.has(s.fire(onPrompt, "继续"), first[:12])
			s.delivered(1)
			var history struct{ Events []seen }
			s.ask(&history, "events", "--match", `{"type":"turn.start"}`)
			old, _, _ := strings.Cut(history.Events[len(history.Events)-1].ID, ".")
			second := s.landAndLeave("")
			s.aigit("claude/bob", "revert", second)
			s.sent(2)
			raw, err := json.Marshal(s.raw(onPrompt, "再来"))
			if err != nil {
				t.Fatal(err)
			}
			c, err := s.home.Dial(time.Second)
			if err != nil {
				t.Fatal(err)
			}
			defer func() { _ = c.Close() }()
			id := wire.NewID()
			hook := wire.NewHook(host)
			reply, why := s.home.Ask(c, wire.Request{V: wire.Version, Op: "hook", ID: id, Cwd: s.dir, Size: len(raw)}, *hook, raw)
			if why != "" {
				t.Fatal(why)
			}
			s.has(string(reply.Data), second[:12])
			s.home.Ack(old, true)
			s.home.Ack(old, false)
			var got struct{ Messages []said }
			s.ask(&got, "messages", "--to", s.to, "--all")
			if len(got.Messages) != 2 || got.Messages[0].State != "delivered" || got.Messages[1].State != "sending" {
				t.Fatal(got)
			}
			if !strings.Contains(string(reply.Data), got.Messages[1].ID) {
				t.Fatal("第二条未写出")
			}
			s.home.Ack(id, true)
			s.delivered(2)
			if got := s.fire(onPrompt, "下一轮"); strings.Contains(got, "撤回") {
				t.Error(got)
			}
		})
	}
}
