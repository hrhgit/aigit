package session_test

import (
	"encoding/json/v2"
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/sample"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/serve"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/session"
)

var update = flag.Bool("update", false, "把时间线改成现在的结果")

func samples(t *testing.T) []string {
	t.Helper()
	files, err := filepath.Glob("../*/testdata/*/*.jsonl")
	if err != nil || len(files) == 0 {
		t.Fatalf("找不到样例：%v", err)
	}
	return files
}

// 真实内容翻成的事件和回答的写法，和进仓库时一样。
func TestSamplesTranslateTheSame(t *testing.T) {
	differs, err := sample.Replay(serve.Hosts, samples(t), *update)
	if err != nil {
		t.Fatal(err)
	}
	if len(differs) > 0 && !*update {
		t.Fatalf("对不上：%v。确实要改时加 -update", differs)
	}
}

// 重放只能发现已有样例的变化。反过来核对登记，防止一家或一种 hook 漏掉整套验证。
func TestRegisteredHooksHaveSamples(t *testing.T) {
	seen := make(map[string]map[string]bool)
	for _, file := range samples(t) {
		all, err := sample.Read(file)
		if err != nil {
			t.Fatal(err)
		}
		for _, row := range all {
			h := serve.Hosts[row.Host]
			if h == nil {
				t.Fatalf("%s 未登记宿主 %s", file, row.Host)
			}
			r, err := h.Read(row.Raw, nil)
			if err != nil || r == nil {
				t.Fatalf("%s 读不出 hook：%v", file, err)
			}
			if !slices.Contains(h.Hooks(), r.Hook) {
				t.Errorf("%s 未登记 %s", file, r.Hook)
			}
			if seen[row.Host] == nil {
				seen[row.Host] = make(map[string]bool)
			}
			seen[row.Host][r.Hook] = true
		}
	}
	for name, h := range serve.Hosts {
		for _, hook := range h.Hooks() {
			if !seen[name][hook] {
				t.Errorf("%s 缺少 %s 的真实样例", name, hook)
			}
		}
	}
}

// 把真实会话从头走一遍，得到的时间线和旁边的 .timeline 一样，而且有开始就有结束。
func TestTimeline(t *testing.T) {
	for _, file := range samples(t) {
		t.Run(filepath.Base(file), func(t *testing.T) {
			got := strings.Join(play(t, file, nil), "\n") + "\n"
			golden := strings.TrimSuffix(file, ".jsonl") + ".timeline"
			if *update {
				if err := os.WriteFile(golden, []byte(got), 0o666); err != nil {
					t.Fatal(err)
				}
			}
			want, err := os.ReadFile(golden)
			if err != nil {
				t.Fatal(err)
			}
			if got != string(want) {
				t.Errorf("时间线变了：\n%s", got)
			}
		})
	}
}

// 会话在任何一步断掉，补完结束后，开始和结束都一一对上。
func TestEveryStartHasAnEnd(t *testing.T) {
	for _, file := range samples(t) {
		all, err := sample.Read(file)
		if err != nil {
			t.Fatal(err)
		}
		for cut := 1; cut < len(all); cut++ {
			play(t, file, &cut)
		}
	}
}

// play 走一遍样例。cut 是走几步后进程没了。
func play(t *testing.T, file string, cut *int) (lines []string) {
	t.Helper()
	all, err := sample.Read(file)
	if err != nil {
		t.Fatal(err)
	}
	states := map[string]*session.State{}
	open := map[string]int{}
	log := func(events []*event.Event) {
		for _, e := range events {
			track(t, open, e)
			lines = append(lines, line(e))
		}
	}
	for i := range all {
		if cut != nil && i == *cut {
			break
		}
		r, err := serve.Hosts[all[i].Host].Read(all[i].Raw, nil)
		if err != nil || r == nil {
			t.Fatalf("第 %d 行：%v", i+1, err)
		}
		name := all[i].Host + "/" + r.Session
		st := states[name]
		if st == nil {
			st = session.New(name)
			states[name] = st
		}
		id := fmt.Sprint("h", i)
		events := st.Hook(id, int64(i), session.Place{Repo: "/r", Dir: "/r", Cwd: r.Cwd}, r, false)
		log(events)
		for _, e := range events {
			if e.Type == event.ToolAsk || e.Type == event.TurnEnd || e.Type == event.ActorEnd {
				log(st.After(id, int64(i), e, session.Verdict{}))
			}
		}
	}
	for name, st := range states {
		if st.Phase != session.Ended {
			log(st.Gone("gone"+name, 99))
		}
	}
	for what, n := range open {
		if n != 0 {
			t.Errorf("%s 走 %v 步后，%s 开始比结束多 %d", filepath.Base(file), cut, what, n)
		}
	}
	return lines
}

func track(t *testing.T, open map[string]int, e *event.Event) {
	t.Helper()
	key := ""
	switch d := e.Data.(type) {
	case event.Tool:
		if e.Type == event.ToolAsk {
			return
		}
		key = "工具 " + *d.Call
	case event.Tasked:
		key = "任务 " + d.Task
	case event.Acted:
		key = "子 agent " + *e.Actor
	case event.Asked, event.Turned:
		key = "回合"
	case event.Started:
		if d.Source == "compact" {
			return
		}
		key = "会话 " + e.Session
	case event.Ended:
		key = "会话 " + e.Session
	default:
		return
	}
	if strings.HasSuffix(string(e.Type), ".start") {
		open[key]++
	} else {
		open[key]--
	}
	if open[key] < 0 || open[key] > 1 {
		t.Errorf("%s 的开始和结束对不上：%s", key, e.Type)
	}
}

func line(e *event.Event) string {
	marks := ""
	if e.Inferred {
		marks = " 补"
	}
	if e.Late {
		marks += " 迟"
	}
	if e.Actor != nil {
		marks += " 子"
	}
	var data map[string]any
	raw, _ := json.Marshal(e.Data)
	_ = json.Unmarshal(raw, &data)
	short := []string{}
	for _, key := range []string{"source", "by", "tool", "kind", "command", "background", "ok", "outcome", "reason", "for"} {
		if v, ok := data[key]; ok && v != nil {
			short = append(short, fmt.Sprintf("%s=%v", key, v))
		}
	}
	return string(e.Type) + marks + "  " + strings.Join(short, " ")
}
