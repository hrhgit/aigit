package session

import (
	"fmt"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

// 连着让它接着做的次数：接着做和叫醒都算，用户发话或歇够了重新数。
func TestPushesAreCounted(t *testing.T) {
	st, n, at := New("claude/s"), 0, int64(1000)
	hook := func(kind event.Type, data any, can ...string) *event.Event {
		n++
		at += 10
		id := fmt.Sprint("h", n)
		e := &event.Event{Type: kind, Data: data, Can: can}
		st.Hook(id, at, Place{Repo: "/r"}, &host.Report{Turn: event.Ptr(id), Events: []*event.Event{e}}, false)
		return e
	}
	stop := func(more bool) *event.Event {
		turn := st.Turn
		n++
		at += 10
		id := fmt.Sprint("h", n)
		e := &event.Event{Type: event.TurnEnd, Data: event.Turned{Outcome: event.Normal}, Can: []string{event.CanContinue}}
		st.Hook(id, at, Place{Repo: "/r"}, &host.Report{Turn: turn, Events: []*event.Event{e}}, false)
		st.After(id, at, e, Verdict{Continue: more && len(e.Can) > 0})
		return e
	}
	hook(event.TurnStart, event.Asked{By: event.ByUser}, event.CanText)
	stop(true)
	stop(true)
	stop(false)
	hook(event.TurnStart, event.Asked{By: event.BySay}, event.CanText)
	if st.Pushed != 3 {
		t.Fatalf("两次接着做加一次叫醒应当是 3，数成 %d", st.Pushed)
	}
	if e := stop(true); len(e.Can) != 0 || st.Phase != Idle {
		t.Errorf("满了就该让它停下：%v %s", e.Can, st.Phase)
	}
	if st.Rested(at+1000) || !st.Rested(at+61_000) || st.Pushed != 0 {
		t.Errorf("歇够一分钟才重新数：%d", st.Pushed)
	}
	hook(event.TurnStart, event.Asked{By: event.ByUser}, event.CanText)
	stop(true)
	hook(event.TurnStart, event.Asked{By: event.ByUser}, event.CanText)
	if st.Pushed != 0 {
		t.Errorf("用户发话应当重新数：%d", st.Pushed)
	}
}
