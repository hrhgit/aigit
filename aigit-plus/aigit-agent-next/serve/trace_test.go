package serve

import (
	"fmt"
	"os"
	"path/filepath"
	"testing"
	"testing/synctest"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/codex"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/message"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
)

// 让真实适配器读完记录，在交回结果前办完上一回的失败回执和新一回的附话。
type lateRecorder struct {
	codex.Host
	beforeReturn func(host.Trace, error)
}

func (r lateRecorder) Trace(to host.Target, sent host.Sent, marks []string) (host.Trace, error) {
	got, err := r.Host.Trace(to, sent, marks)
	r.beforeReturn(got, err)
	return got, err
}

func TestLateTrace(t *testing.T) {
	for _, result := range []string{"refuse", "doubt"} {
		t.Run(result, func(t *testing.T) {
			synctest.Test(t, func(t *testing.T) { lateTrace(t, result) })
		})
	}
}

// 同一次 hook 断线重问时，第一次附话可能已经进入 unsure。
// 如果另挑新话，写出新话的回执就会把从未写出的旧话也算作送到。
func TestRetryAfterDoubt(t *testing.T) {
	mail, _, err := message.Open(filepath.Join(t.TempDir(), messagesName))
	if err != nil {
		t.Fatal(err)
	}
	defer mail.Close()
	const name = "codex/s1"
	s := &Service{mail: mail, sessions: map[string]*entry{}}
	accept := func(id string) {
		t.Helper()
		m := &message.Message{ID: id, Request: id, From: "ci", To: name, Text: id,
			State: message.Waiting, Ripe: true, Need: message.Read, At: time.Now().UnixMilli()}
		if _, err := mail.Accept([]*message.Message{m}); err != nil {
			t.Fatal(err)
		}
	}
	offer := func(id string) string {
		t.Helper()
		hook := turn{s: s, name: name, id: id, r: &host.Report{}, f: &flight{}}
		text, err := hook.offer(message.Text, "")
		if err != nil || !hook.ack {
			t.Fatalf("%s 未生成待确认附话：%v", id, err)
		}
		return text
	}
	accept("first")
	first := offer("one")
	if err := mail.Doubt("one", []string{"first"}, "回话中断"); err != nil {
		t.Fatal(err)
	}
	accept("second")
	if retry := offer("one"); retry != first {
		t.Errorf("重问返回了 %q，应当是 %q", retry, first)
	}
	if err := mail.Ack("one", true); err != nil {
		t.Fatal(err)
	}
	if left := mail.List(func(m message.Message) bool { return m.State == message.Waiting }); len(left) != 1 || left[0].ID != "second" {
		t.Fatalf("第二句应当仍在等待：%v", left)
	}
}

func lateTrace(t *testing.T, result string) {
	dir := t.TempDir()
	mail, _, err := message.Open(filepath.Join(dir, messagesName))
	if err != nil {
		t.Fatal(err)
	}
	defer mail.Close()
	const name = "codex/s1"
	m := &message.Message{
		ID: "1111111111111111", Request: "req", From: "ci", To: name, Text: "核对进度",
		State: message.Waiting, Ripe: true, Need: message.Read, At: time.Now().UnixMilli(),
	}
	if _, err := mail.Accept([]*message.Message{m}); err != nil {
		t.Fatal(err)
	}
	p := &pump{running: true}
	s := &Service{mail: mail, pumps: map[string]*pump{name: p}}
	slot := message.Slot{Session: name, Way: message.Text, Busy: true}
	send := func(id string) {
		t.Helper()
		_, ids, err := s.prepare(slot, id, message.MaxText)
		if err != nil || len(ids) != 1 || ids[0] != m.ID {
			t.Fatalf("%s 附话：%v，%v", id, ids, err)
		}
	}
	send("first")
	time.Sleep(silentHook) // 虚拟时钟走到核对第一次附话的时刻
	path := filepath.Join(dir, "rollout.jsonl")
	var line string
	if result == "refuse" {
		line = fmt.Sprintf(`{"type":"event_msg","timestamp":%q,"payload":{"type":"task_complete"}}`+"\n", time.Now().Format(time.RFC3339Nano))
	}
	if err := os.WriteFile(path, []byte(line), 0o600); err != nil {
		t.Fatal(err)
	}
	Hosts["late"] = lateRecorder{beforeReturn: func(got host.Trace, err error) {
		if err != nil || len(got.Found) != 0 || got.Settled != (result == "refuse") {
			t.Fatalf("首次附话的核对结果不符：%+v，%v", got, err)
		}
		if _, err := s.ack(&wire.Request{ID: "first", Args: []byte(`{"ok":false}`)}); err != nil {
			t.Fatal(err)
		}
		send("second")
	}}
	defer delete(Hosts, "late")
	s.verify(view{name: name, host: "late", target: host.Target{Address: host.Address{"transcript": path}}}, p)
	current := func() message.Message { return mail.List(func(m message.Message) bool { return m.To == name })[0] }
	if got := current(); got.State != message.Sending || got.Try.ID != "second" {
		t.Errorf("第一次核对返回后，第二次应仍在发送，实际为 %s，尝试 %v", got.State, got.Try)
	}
	if err := mail.Ack("second", true); err != nil {
		t.Fatal(err)
	}
	if got := current(); got.State != message.Delivered {
		t.Errorf("第二次确认后应已送到，实际为 %s", got.State)
	}
}
