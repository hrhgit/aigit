package script

import (
	"bufio"
	"encoding/json/v2"
	"io"
	"slices"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
)

// far 是底座那一头。
type far struct {
	t   *testing.T
	in  *io.PipeWriter
	out *bufio.Scanner
	n   uint64
}

func start(t *testing.T) *far {
	t.Helper()
	inRead, in := io.Pipe()
	outRead, out := io.Pipe()
	done := make(chan error, 1)
	go func() { done <- Run(inRead, out) }()
	t.Cleanup(func() {
		_ = in.Close()
		if err := <-done; err != nil {
			t.Error(err)
		}
	})
	return &far{t: t, in: in, out: bufio.NewScanner(outRead)}
}

func (f *far) say(d pipe.Down) uint64 {
	f.t.Helper()
	f.n++
	d.N = f.n
	line, err := pipe.Line(d)
	if err == nil {
		_, err = f.in.Write(line)
	}
	if err != nil {
		f.t.Fatal(err)
	}
	return d.N
}

func (f *far) hear() (up pipe.Up) {
	f.t.Helper()
	if !f.out.Scan() {
		f.t.Fatal("它没话了")
	}
	if err := json.Unmarshal(f.out.Bytes(), &up, json.RejectUnknownMembers(true)); err != nil {
		f.t.Fatal(err)
	}
	return up
}

func (f *far) load(files map[string]string) *pipe.Loaded {
	f.t.Helper()
	f.say(pipe.Down{Load: &pipe.Load{File: "f", Name: "me/a", Main: "a.js", Files: files, Ops: []string{"say", "sessions"}}})
	return f.hear().Loaded
}

func (f *far) fire(at int) uint64 {
	f.t.Helper()
	return f.say(pipe.Down{Event: []byte(`{"session":"s","dir":"/w"}`), Rule: &pipe.Rule{File: "f", At: at}})
}

// 换了新的一版，正在等结果的旧规则照样做完。
func TestReplacedWhileWaiting(t *testing.T) {
	f := start(t)
	f.load(map[string]string{"a.js": `on({ type: "tool.ask" }, async e => { state(e.session).set("k", 1); await say("x", "y"); return text("旧") })`})
	old := f.fire(0)
	if up := f.hear(); up.Op != "state" {
		t.Fatalf("先要取记着的值，来的是 %+v", up)
	} else {
		ok := true
		f.say(pipe.Down{ID: up.ID, OK: &ok, Data: []byte(`{}`)})
	}
	asked := f.hear()
	if asked.Op != "say" || asked.Cwd != "/w" || string(asked.Args) != `{"to":"x","text":"y"}` {
		t.Fatalf("要做的是 %+v", asked)
	}
	f.load(map[string]string{"a.js": `on({ type: "tool.ask" }, () => text("新"))`})
	now := f.fire(0)
	if up := f.hear(); up.N != now || string(up.Reply) != `{"text":"新"}` {
		t.Errorf("新的回了 %+v", up)
	}
	ok := true
	f.say(pipe.Down{ID: asked.ID, OK: &ok, Data: []byte(`{}`)})
	if up := f.hear(); up.N != old || string(up.Reply) != `{"text":"旧"}` || len(up.State) != 1 || string(up.State[0].Value) != "1" {
		t.Errorf("旧的回了 %+v", up)
	}
}

// 写错的说得清错在哪个文件第几行，原来的接着用。
func TestLoadErrors(t *testing.T) {
	f := start(t)
	good := map[string]string{"a.js": `on({ type: "tool.ask" }, () => text("在"))`}
	if got := f.load(good); got.Error != "" || len(got.Rules) != 1 || !got.Rules[0].Answer || got.Rules[0].Line != 1 || !slices.Equal(got.Used, []string{"a.js"}) {
		t.Fatalf("%+v", got)
	}
	for text, want := range map[string]string{
		"let a\nlet b = ;":                           "a.js:2 ",
		"on({ type: 'tool.ask' }, () => {":           "a.js:1 到文件末尾还没写完",
		"\non({ typ: 'x' }, () => {})":               "a.js:2 ",
		"on({ type: 'tool.ask' })":                   "最后一项要是函数",
		"on({ type: 'tool.ask' }, { x: 1 }, a => a)": "能写 answer",
		"require('fs')":                              "只能引同目录的文件",
		"state('s').get('x')":                        "只能在规则运行时用",
		"say('x', 'y')":                              "只能在规则运行时用",
		"for (;;);":                                  "一口气算了超过 1s",
		"on({ type: 'tool.ask' }, { name: 'a' }, () => {})\non({ type: 'tool.ask' }, { name: 'a' }, () => {})": "a.js:2 有两条规则都叫 a",
	} {
		if got := f.load(map[string]string{"a.js": text}); !strings.Contains(got.Error, want) {
			t.Errorf("%s\n报的是 %q，里面该有 %q", text, got.Error, want)
		}
	}
	n := f.fire(0)
	if up := f.hear(); up.N != n || string(up.Reply) != `{"text":"在"}` {
		t.Errorf("原来的不能用了：%+v", up)
	}
}
