package message

import (
	"bytes"
	"maps"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"testing/synctest"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	oldID   = "1111111111111111"
	newID   = "2222222222222222"
	session = "claude/fixture"
)

func note(id, request string) *Message {
	key := "card:7"
	return &Message{ID: id, Request: request, From: "board", To: session, Key: &key,
		Text: "进度" + id, When: []When{word(next)}, Need: Read, State: Waiting, At: time.Now().UnixMilli()}
}

func openBook(t *testing.T, path string) *Book {
	t.Helper()
	b, bad, err := Open(path)
	if err != nil || bad != 0 {
		t.Fatalf("重开时有 %d 条损坏：%v", bad, err)
	}
	return b
}

type checkpoint struct {
	Op     string `json:"op"`
	Ticket int    `json:"ticket"`
	Old    State  `json:"old"`
	Fresh  *State `json:"fresh" kit:"nullable"`
}

// 子进程在新消息第一次向外报告时退出，来不及执行 Accept 的后半段。
func TestMailGolden(t *testing.T) {
	if path := os.Getenv("AIGIT_TEST_EXIT_ON_ANNOUNCE"); path != "" {
		b := openBook(t, path)
		b.Start(func(m Message) {
			if m.ID == newID && m.State == Waiting {
				os.Exit(42)
			}
		})
		_, err := b.Accept([]*Message{note(newID, "new")})
		t.Fatalf("没有发出新消息事件：%v", err)
	}
	data, err := os.ReadFile("../../../formal/mail-golden.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases [][]checkpoint
	if err := kit.Decode(data, &cases); err != nil || len(cases) == 0 {
		t.Fatalf("没有读到场景：%v", err)
	}
	for i, steps := range cases {
		t.Run(strconv.Itoa(i), func(t *testing.T) { replay(t, steps) })
	}
}

func replay(t *testing.T, steps []checkpoint) {
	path := filepath.Join(t.TempDir(), "messages.jsonl")
	b := openBook(t, path)
	defer func() { b.Close() }()
	if _, err := b.Accept([]*Message{note(oldID, "old")}); err != nil {
		t.Fatal(err)
	}
	for i, step := range steps {
		ticket := strconv.Itoa(step.Ticket)
		var err error
		switch step.Op {
		case "save":
			b.Close()
			cmd := exec.Command(os.Args[0], "-test.run=^TestMailGolden$")
			cmd.Env = append(os.Environ(), "AIGIT_TEST_EXIT_ON_ANNOUNCE="+path)
			if out, problem := cmd.CombinedOutput(); cmd.ProcessState == nil || cmd.ProcessState.ExitCode() != 42 {
				t.Fatalf("未在报告时退出：%v %s", problem, out)
			}
		case "crash":
			b.Close()
			b = openBook(t, path)
			b.Start(func(Message) {})
		case "retry":
			id := newID
			if len(b.List(func(m Message) bool { return m.Request == "new" })) != 0 {
				id = "3333333333333333"
			}
			got, problem := b.Accept([]*Message{note(id, "new")})
			if problem != nil || len(got) != 1 || got[0].ID != newID {
				t.Fatalf("请求重试返回 %+v，%v", got, problem)
			}
		case "send":
			text := prepare(t, b, ticket)
			if step.Old == Dropped && strings.Contains(text, oldID) {
				t.Errorf("附话仍有旧内容：%s", text)
			}
		case "recall":
			_, err = b.Recall(func(m Message) bool { return m.ID == oldID })
		case "doubt":
			err = b.Doubt(ticket, []string{oldID}, "没收到回话")
		case "ack", "refuse":
			err = b.Ack(ticket, step.Op == "ack")
		default:
			t.Fatalf("未知操作 %q", step.Op)
		}
		if err != nil {
			t.Fatal(err)
		}
		got, err := Peek(path)
		if err != nil {
			t.Fatal(err)
		}
		states := map[string]State{}
		for _, m := range got {
			states[m.ID] = m.State
		}
		want := map[string]State{oldID: step.Old}
		if step.Fresh != nil {
			want[newID] = *step.Fresh
		}
		if !maps.Equal(states, want) {
			t.Errorf("第 %d 步 %s 后读到 %v，预期 %v", i+1, step.Op, states, want)
		}
	}
}

func prepare(t *testing.T, b *Book, ticket string) string {
	t.Helper()
	if err := b.Ripen(session, Moment{}); err != nil {
		t.Fatal(err)
	}
	taken := b.Take(Slot{Session: session, Way: Text, Busy: true})
	var picked []*Message
	for i := range taken {
		picked = append(picked, &taken[i])
	}
	defer b.Release(picked)
	sent, err := b.Send(picked, Text, ticket)
	if err != nil {
		t.Fatal(err)
	}
	text, _, _ := Compose(sent, MaxText)
	return text
}

// 第一行完整后退出，原请求重发仍要找得到两个收件人。
func TestRecipientBatch(t *testing.T) {
	path := filepath.Join(t.TempDir(), "messages.jsonl")
	b := openBook(t, path)
	accept := func() {
		a, other := note(oldID, "both"), note(newID, "both")
		other.To = "codex/other"
		got, err := b.Accept([]*Message{a, other})
		if err != nil || len(got) != 2 || got[0].To == got[1].To {
			t.Fatalf("同一请求的两个收件人：%v %v", got, err)
		}
	}
	accept()
	b.Close()
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Truncate(path, int64(bytes.IndexByte(data, '\n')+1)); err != nil {
		t.Fatal(err)
	}
	b = openBook(t, path)
	defer b.Close()
	accept()
}

// 选中后还没 Send，撤回已经成功就不该再靠旧进程的 Release 收尾。
func TestRecallDuringCheck(t *testing.T) {
	path := filepath.Join(t.TempDir(), "messages.jsonl")
	b := openBook(t, path)
	m := note(oldID, "old")
	m.Ripe = true
	if _, err := b.Accept([]*Message{m}); err != nil {
		t.Fatal(err)
	}
	if len(b.Take(Slot{Session: session, Way: Text, Busy: true})) != 1 {
		t.Fatal("没有选中旧消息")
	}
	if _, err := b.Recall(func(m Message) bool { return m.ID == oldID }); err != nil {
		t.Fatal(err)
	}
	b.Close()
	b = openBook(t, path)
	defer b.Close()
	if b.Live(session) {
		t.Error("重启后已撤回的消息仍需处理")
	}
}

func TestExpiresDuringCheck(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		b := openBook(t, filepath.Join(t.TempDir(), "messages.jsonl"))
		defer b.Close()
		m := note(oldID, "old")
		until := m.At + 1
		m.Until, m.Ripe = &until, true
		if _, err := b.Accept([]*Message{m}); err != nil {
			t.Fatal(err)
		}
		taken := b.Take(Slot{Session: session, Way: Text, Busy: true})
		if len(taken) != 1 {
			t.Fatal("核对前应当选中")
		}
		time.Sleep(time.Millisecond) // 虚拟时钟走到截至时刻
		got, err := b.Send([]*Message{&taken[0]}, Text, "1")
		if err != nil || len(got) != 0 {
			t.Fatalf("到了截至时刻仍送出 %d 条，%v", len(got), err)
		}
		if state := b.List(func(m Message) bool { return m.ID == oldID })[0]; state.State != Dropped || state.Reason == nil || *state.Reason != Expired {
			t.Errorf("应记录过期：%+v", state)
		}
	})
}

// 没有回音又查不清的，下次随 hook 再说一遍并写明，不再从外面叫它。迟到的回音仍算数。
func TestRetriesWithoutWaking(t *testing.T) {
	path := filepath.Join(t.TempDir(), "messages.jsonl")
	b := openBook(t, path)
	defer func() { b.Close() }()
	m := note(oldID, "old")
	m.Need, m.Wake, m.When = Act, true, []When{word(now)}
	if _, err := b.Accept([]*Message{m}); err != nil {
		t.Fatal(err)
	}
	if err := b.Ripen(session, Moment{}); err != nil {
		t.Fatal(err)
	}
	offer := func(way Way, try string) string {
		t.Helper()
		taken := b.Take(Slot{Session: session, Way: way, Busy: true})
		all := make([]*Message, len(taken))
		for i := range taken {
			all[i] = &taken[i]
		}
		sent, err := b.Send(all, way, try)
		if err != nil {
			t.Fatal(err)
		}
		text, _, _ := Compose(sent, MaxText)
		return text
	}
	if text := offer(Interrupt, "1"); !strings.Contains(text, oldID) || strings.Contains(text, "送到过") {
		t.Fatalf("头一次：%s", text)
	}
	for _, try := range []string{"1", "2"} {
		if err := b.Doubt(try, []string{oldID}, "没有回音"); err != nil {
			t.Fatal(err)
		}
		if err := b.Retry(try, []string{oldID}); err != nil {
			t.Fatal(err)
		}
		for _, way := range []Way{Wake, Interrupt} {
			if text := offer(way, "x"); text != "" {
				t.Fatalf("不该再从外面叫它：%s", text)
			}
		}
		if try == "1" {
			if text := offer(Text, "2"); !strings.Contains(text, oldID) || !strings.Contains(text, "可能已经送到过") {
				t.Fatalf("应当再说一遍并写明：%s", text)
			}
		}
	}
	if err := b.Ack("2", true); err != nil {
		t.Fatal(err)
	}
	if got := b.List(func(Message) bool { return true }); got[0].State != Delivered {
		t.Fatalf("迟到的回音应当算数：%+v", got[0])
	}
}
