package main

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
)

func TestFirstEditGitProcesses(t *testing.T) {
	s := setupStage(t, "claude")
	trace := filepath.Join(s.base, "git-trace.jsonl")
	s.scene.env = append(s.scene.env, "GIT_TRACE2_EVENT="+trace)
	p := payload{
		"hook_event_name": "PreToolUse",
		"tool_name":       "Edit",
		"tool_use_id":     "first-edit",
		"tool_input":      payload{"file_path": filepath.Join(s.dir, "f"), "old_string": "seed", "new_string": "changed"},
	}
	started := time.Now()
	s.hook(p)
	cold := time.Since(started)
	data, err := os.ReadFile(trace)
	if err != nil && !os.IsNotExist(err) {
		t.Fatal(err)
	}
	commands := map[string]int{}
	for line := range strings.Lines(string(data)) {
		var e struct {
			Event string   `json:"event"`
			Argv  []string `json:"argv"`
		}
		if json.Unmarshal([]byte(line), &e) == nil && e.Event == "start" {
			t.Logf("首次编辑 Git %q", e.Argv)
			for _, command := range []string{"config", "ls-tree"} {
				if slices.Contains(e.Argv, command) {
					commands[command]++
				}
			}
			if !slices.Contains(e.Argv, "config") && !slices.Contains(e.Argv, "ls-tree") {
				t.Errorf("首次编辑多启动了 Git %q", e.Argv)
			}
		}
	}
	t.Logf("冷启动 %v，Git %v", cold, commands)
	if commands["config"] != 1 || commands["ls-tree"] != 1 {
		t.Fatal(commands)
	}
	p["hook_event_name"] = "PostToolUse"
	p["tool_response"] = payload{"filePath": filepath.Join(s.dir, "f")}
	s.write(filepath.Join(s.dir, "f"), "changed\n")
	s.hook(p)
	if err := os.Remove(trace); err != nil && !os.IsNotExist(err) {
		t.Fatal(err)
	}
	p["hook_event_name"], p["tool_use_id"] = "PreToolUse", "next-edit"
	delete(p, "tool_response")
	started = time.Now()
	s.hook(p)
	if data, err := os.ReadFile(trace); err == nil && len(data) > 0 || err != nil && !os.IsNotExist(err) {
		t.Fatalf("已启动的服务仍让 Git 处理普通编辑：%s %v", data, err)
	}
	t.Logf("服务已启动后 %v，Git 0 次", time.Since(started))
	p["hook_event_name"] = "PostToolUse"
	p["tool_response"] = payload{"filePath": filepath.Join(s.dir, "f")}
	s.hook(p)
	s.hook(payload{"hook_event_name": "Stop", "stop_hook_active": false})
	s.git("-C", s.dir, "diff", "--exit-code", "refs/aigit/main", "--", "f")
}

// 底座处理一次事件要多久，不算 hook 程序自己的启动。几种情形轮着量，机器忙闲对它们一样。
//
//	go test -run '^$' -bench Service -benchtime 30x .
func BenchmarkService(b *testing.B) {
	type kind struct {
		name string
		set  func(s *scene)
		want int // 该有几家回答
		s    *scene
		took []time.Duration
	}
	rules := func(n int) func(*scene) {
		return func(s *scene) {
			for i := range n {
				s.rule(fmt.Sprintf("r%d.js", i), `on({ type: "tool.ask" }, e => { if (e.data.command === "ls") return text("在") })`)
			}
		}
	}
	serves := func(n int) func(*scene) {
		return func(s *scene) {
			for i := range n {
				name := fmt.Sprintf("p%d", i)
				s.plugin(name, `{"v":1,"match":{"type":"tool.ask"},"answer":true}`)
				s.git("-C", s.dir, "config", "aigit-agent.run."+name, "serve")
			}
		}
	}
	kinds := []*kind{
		{name: "nobody", set: func(*scene) {}},
		{name: "rule", set: rules(1), want: 1},
		{name: "rules10", set: rules(10), want: 10},
		{name: "state", set: func(s *scene) {
			s.rule("s.js", `on({ type: "tool.ask" }, e => { const s = state(e.session); s.set("n", (s.get("n") ?? 0) + 1); return text("在") })`)
		}, want: 1},
		{name: "serve", set: serves(1), want: 1},
		{name: "serve10", set: serves(10), want: 10},
		{name: "deaf", set: func(s *scene) {
			s.rule("s.js", `on({ type: "tool.ask", command: "git push" }, () => deny("不行"))`)
		}},
	}
	for _, k := range kinds {
		k.s = newScene(b)
		k.set(k.s)
		for i := range 30 {
			k.s.direct(fmt.Sprintf("warm%d", i))
		}
	}
	for i := 0; b.Loop(); i++ {
		for _, k := range kinds {
			for j := range 10 {
				out, took := k.s.direct(fmt.Sprintf("c%d-%d", i, j))
				if strings.Count(out, "在") != k.want {
					b.Fatalf("%s 回的是 %s", k.name, out)
				}
				if j > 0 { // 第一次是刚从别的情形换过来，缓存是冷的
					k.took = append(k.took, took)
				}
			}
		}
	}
	for _, k := range kinds {
		slices.Sort(k.took)
		b.ReportMetric(float64(k.took[len(k.took)/2].Microseconds())/1000, k.name+"-ms")
		// 机器忙时中位数主要是在排队，最快的那一成更接近它自己要的时间。
		b.ReportMetric(float64(k.took[len(k.took)/10].Microseconds())/1000, k.name+"-p10-ms")
	}
}

// direct 不启动 hook 程序，直接从连接上报一次工具调用，给出问它那一下用了多久。
// 随后报它结束，不然没完的工具越攒越多，会话记录跟着变大。
func (s *scene) direct(call string) (string, time.Duration) {
	s.t.Helper()
	out, took := s.report(pre(call, "ls"))
	end := pre(call, "ls")
	end["hook_event_name"], end["tool_response"] = "PostToolUse", map[string]any{"stdout": "x"}
	s.report(end)
	return out, took
}

func (s *scene) report(p payload) (string, time.Duration) {
	s.t.Helper()
	p["session_id"], p["cwd"], p["prompt_id"] = "s1", s.dir, "p1"
	raw, err := json.Marshal(p)
	if err != nil {
		s.t.Fatal(err)
	}
	began := time.Now()
	c, err := s.home.Dial(time.Second)
	if err != nil {
		return s.hook(p), 0 // 还没起来
	}
	h := wire.NewHook("claude")
	reply, why := s.home.Ask(c, wire.Request{V: wire.Version, Op: "hook", ID: wire.NewID(), Cwd: s.dir, Size: len(raw)}, *h, raw)
	took := time.Since(began)
	if why != "" {
		s.t.Fatal(why)
	}
	var hook wire.HookReply
	if err := json.Unmarshal(reply.Data, &hook); err != nil {
		s.t.Fatal(err)
	}
	return hook.Out, took
}
