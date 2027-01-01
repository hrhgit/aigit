package main

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
)

type flowView struct {
	ID, Rule, State, Error string
	Step                   int
	Waiting                []pipe.Action
}

func (s *scene) flows() []flowView {
	s.t.Helper()
	var got struct{ Flows []flowView }
	s.ask(&got, "flows", "--all")
	return got.Flows
}

func (s *scene) awaitFlow(state string, n int) flowView {
	s.t.Helper()
	var got flowView
	s.eventually("没有等到流程 "+state, func() bool {
		for _, f := range s.flows() {
			if f.State == state && f.Step >= n {
				got = f
				return true
			}
			if f.State == "done" && f.Step < n {
				out, _ := s.try("flows", "show", f.ID)
				s.t.Fatalf("提前结束：%s", out)
			}
			if f.State == "failed" || f.State == "unsure" {
				s.t.Fatalf("流程出错：%+v", f)
			}
		}
		return false
	})
	return got
}

func reviewExample(t *testing.T) string {
	doc, err := os.ReadFile("../../docs/plan-agent/scripts.md")
	if err != nil {
		t.Fatal(err)
	}
	return regexp.MustCompile("(?s)```js\n(.*?)```").FindAllStringSubmatch(string(doc), 3)[2][1]
}

// 用独立的宿主进程记下每次启动的原话。
func (s *scene) reviewer() {
	s.t.Helper()
	program, err := os.Executable()
	if err != nil {
		s.t.Fatal(err)
	}
	bin := filepath.Join(s.base, "bin")
	s.copy(program, filepath.Join(bin, exeName("codex")))
	s.env = append(s.env, "PATH="+bin+string(os.PathListSeparator)+os.Getenv("PATH"), "CONTROL_HOST=codex", "REVIEW_CALLS="+filepath.Join(s.base, "reviews"))
}

func (s *scene) author() {
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "修改"})
	s.ask(&payload{}, "tag", "claude/s1", "--set", `{"role":"author"}`)
	for _, path := range []string{"api/a.go", "other.go"} {
		s.hook(payload{"hook_event_name": "PreToolUse", "tool_name": "Write", "tool_use_id": path, "tool_input": payload{"file_path": filepath.Join(s.dir, path), "content": "x"}})
	}
	s.hook(payload{"hook_event_name": "Stop", "last_assistant_message": "完成"})
}

func (r *rig) reviewReply(turn, text string) {
	r.t.Helper()
	for _, p := range []payload{{"hook_event_name": "UserPromptSubmit", "prompt": "审查"}, {"hook_event_name": "Stop", "last_assistant_message": text}} {
		p["session_id"], p["cwd"], p["turn_id"] = "reviewer", r.dir, turn
		data, err := json.Marshal(p)
		if err != nil {
			r.t.Fatal(err)
		}
		cmd := exec.Command(r.hookExe, "codex")
		cmd.Dir, cmd.Env, cmd.Stdin = r.dir, r.scene.env, strings.NewReader(string(data))
		if out, err := cmd.CombinedOutput(); err != nil {
			r.t.Fatalf("%v %s", err, out)
		}
	}
}

func TestReviewFlow(t *testing.T) {
	for i, op := range []string{"files", "start", "wait", "say", "wait", "say", "wait"} {
		for _, point := range []string{"before", "called", "saved"} {
			name := fmt.Sprintf("%d.%s.%s", i+1, op, point)
			t.Run(name, func(t *testing.T) {
				r := newRig(t, "claude")
				r.reviewer()
				t.Cleanup(func() { r.write(filepath.Join(r.base, "reviews.end"), "") })
				r.rule("review.js", reviewExample(t))
				r.dieAt("flow." + name)
				// 每次给出下一轮输入前，先让截至这次 wait 的中断发生、确认已经恢复。
				through := i + 1
				if op == "wait" && point != "before" {
					through++
				}
				advance := func(first, last int) {
					t.Helper()
					if through >= first && through <= last {
						r.died()
					}
					r.awaitFlow("running", last)
				}
				r.author()
				advance(1, 3)
				if name == "3.wait.before" {
					// 服务被杀以后，审查者继续写标准输出也能活下来。
					path := filepath.Join(r.base, "reviews")
					r.write(path+".write", "")
					r.eventually("宿主输出管道断开", func() bool { return exists(path + ".ok") })
				}
				r.reviewReply("first", "请改")
				advance(4, 5)
				r.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "改好了", "prompt_id": "p2"})
				r.hook(payload{"hook_event_name": "Stop", "prompt_id": "p2"})
				advance(6, 7)
				r.reviewReply("second", "通过")
				if through == 8 {
					r.died()
				}
				f := r.awaitFlow("done", 7)
				var got struct {
					Results []pipe.Outcome
					Steps   []pipe.Action
				}
				r.ask(&got, "flows", "show", f.ID)
				if len(got.Results) != 7 || len(got.Steps) != 7 {
					t.Fatalf("%+v", got)
				}
				data, err := os.ReadFile(filepath.Join(r.base, "reviews"))
				if err != nil || string(data) != "审查这些文件的接口改动，没问题只回“通过”：api/a.go\n" {
					t.Fatalf("启动次数或文件不对：%s %v", data, err)
				}
				var all struct{ Messages []said }
				r.ask(&all, "messages", "--all")
				if len(all.Messages) != 2 || all.Messages[0].To == all.Messages[1].To {
					t.Fatalf("送话重复或丢失：%+v", all)
				}
				if len(r.crashes()) == 0 {
					t.Fatal("没记下崩溃")
				}
			})
		}
	}
}

func TestFlowReplay(t *testing.T) {
	s := newScene(t)
	s.rule("lib/m.js", `module.exports="old"`)
	s.rule("sample.js", `const version=require("./lib/m")
 flow("demo",{type:"turn.start"},async(f,e)=>{
 if([typeof run,typeof start,typeof say,typeof state,typeof emit,typeof timer].some(x=>x!=="undefined")) throw Error("有未记账的动作")
 const key=version+Date.now()+Math.random()
 await Promise.all([f.sessions(),f.tag({session:e.session,set:{key}})])
 const winner=await Promise.race([f.wait({type:"user.wait"}),f.wait({type:"turn.end"},{want:["reply"]})])
 await f.say(e.session,version+winner.data.reply,{need:"read",when:"next"})
 })`)
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "first"})
	s.awaitFlow("running", 4)
	s.rule("lib/m.js", `module.exports="new"`)
	s.rule("sample.js", `flow("demo",{type:"turn.start"},()=>{throw Error("new script")})`)
	if !s.kill() {
		t.Fatal("服务没在跑")
	}
	s.hook(payload{"hook_event_name": "Stop", "last_assistant_message": "OK"})
	f := s.awaitFlow("done", 5)
	var got struct{ Steps []pipe.Action }
	s.ask(&got, "flows", "show", f.ID)
	has(t, string(got.Steps[4].Args), "oldOK")
}

func TestTimerRestart(t *testing.T) {
	for _, point := range []string{"before", "called", "saved"} {
		t.Run(point, func(t *testing.T) {
			r := newRig(t, "claude")
			r.dieAt("timer." + point)
			at := fmt.Sprint(time.Now().Add(300 * time.Millisecond).UnixMilli())
			r.ask(&payload{}, "timer", "once", "--at", at)
			r.died()
			r.ask(&payload{}, "timer", "once", "--at", at)
			r.eventually("缺定时事件", func() bool { return slices.Contains(r.types(), "timer.fired") })
			if !r.kill() {
				t.Fatal("没有服务")
			}
			if got := r.types(); !slices.Equal(got, []string{"timer.fired"}) {
				t.Fatalf("重复触发：%v", got)
			}
		})
	}
}

func TestMissedTimer(t *testing.T) {
	s := newScene(t)
	at := fmt.Sprint(time.Now().Add(500 * time.Millisecond).UnixMilli())
	for _, mode := range []string{"latest", "skip"} {
		s.ask(&payload{}, "timer", mode, "--at", at, "--missed", mode)
	}
	if !s.kill() {
		t.Fatal("服务没在跑")
	}
	time.Sleep(550 * time.Millisecond)
	var e payload
	s.ask(&e, "wait", "--since", "0", "--match", `{"type":"timer.fired"}`, "--timeout", "2s")
	raw, _ := json.Marshal(e)
	if !strings.Contains(string(raw), "latest") || len(s.events()) != 1 {
		t.Fatal(string(raw), s.events())
	}
}

func TestFlowRunOnce(t *testing.T) {
	for _, point := range []string{"1.run.before", "run.issued", "1.run.called", "1.run.saved"} {
		t.Run(point, func(t *testing.T) {
			r := newRig(t, "claude")
			r.rule("run.js", `flow("write",{type:"turn.start"},async f=>{
 const x=await f.run("git","config","--local","--add","test.calls","one")
 if(!x.ok)throw Error(x.err)
 })`)
			r.dieAt("flow." + point)
			r.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "run"})
			r.died()
			state := "done"
			if point == "run.issued" {
				state = "unsure"
			}
			r.awaitFlow(state, 1)
			cmd := exec.Command("git", "config", "--get-all", "test.calls")
			cmd.Dir, cmd.Env = r.dir, r.scene.env
			data, err := cmd.Output()
			if err != nil {
				t.Fatal(err)
			}
			if got := strings.TrimSpace(string(data)); got != "one" {
				t.Fatalf("写了多次：%s", got)
			}
		})
	}
}

func TestFlowModes(t *testing.T) {
	for _, mode := range []string{"queue", "replace", "ignore"} {
		t.Run(mode, func(t *testing.T) {
			s := newScene(t)
			s.rule("test.js", fmt.Sprintf(`flow("test",{type:"demo.begin"},{mode:%q},async f=>{await f.wait({type:"demo.end"})})`, mode))
			for _, id := range []string{"a", "a", "b"} {
				s.ask(&payload{}, "emit", "demo.begin", "--from", "demo", "--id", id)
			}
			var runs []flowView
			s.eventually("没记下两个触发", func() bool { runs = s.flows(); return len(runs) == 2 })
			expected := map[string]string{"queue": "running queued", "ignore": "running ignored", "replace": "cancelled running"}
			if runs[0].State+" "+runs[1].State != expected[mode] {
				t.Fatalf("%+v", runs)
			}
			if mode == "queue" {
				s.ask(&payload{}, "flows", "cancel", runs[0].ID)
			}
			active := s.awaitFlow("running", 1)
			if mode != "ignore" && active.ID != runs[1].ID {
				t.Fatal(active)
			}
			s.ask(&payload{}, "emit", "demo.end", "--from", "demo")
			if f := s.awaitFlow("done", 1); f.ID != active.ID {
				t.Fatal(f)
			}
		})
	}
}

func TestFlowWaitDeadline(t *testing.T) {
	r := newRig(t, "claude")
	r.rule("deadline.js", `flow("test",{type:"turn.start"},async f=>{
 const e=await f.wait({type:"turn.end"},{timeout:"50ms"})
 if(e!==null)throw Error("过期以后仍收到了事件")
 })`)
	r.dieAt("flow.1.wait.before")
	r.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "test"})
	r.died()
	time.Sleep(60 * time.Millisecond)
	r.hook(payload{"hook_event_name": "Stop"})
	r.awaitFlow("done", 1)
}
