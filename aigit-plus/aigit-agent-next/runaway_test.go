package main

import (
	"encoding/json/v2"
	"fmt"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/serve"
)

// scripts 是脚本进程。
func (s *scene) scripts() []int { return pids(s.t, s.scriptsExe) }

// 一条规则怎样失控，都只是它自己没意见，别的规则照常，会话最多等几秒。
func TestRunawayRules(t *testing.T) {
	for name, c := range map[string]struct {
		body, problem string
		dies          bool // 只能连脚本进程一起重起
	}{
		"死循环":     {`() => { for (;;); }`, "bad.js:1 一口气算了超过 1s，打断了", false},
		"异步的死循环":  {`async () => { for (;;) await 0 }`, "一口气算了超过 1s", false},
		"等待后死循环":  {`async () => { await run("true"); for (;;); }`, "一口气算了超过 1s", false},
		"一直递归":    {`() => { const f = () => f() + 1; f() }`, "停不下来", false},
		"抛错":      {`() => { null.x }`, "bad.js:1 TypeError", false},
		"等不到":     {`() => new Promise(() => {})`, "超过 3s 没回答", false},
		"回答的样子不对": {`() => ({ deni: "x" })`, "读不出来", false},
		"正则回溯":    {`() => { /^(a+)+$/.test("a".repeat(40) + "b") }`, "打断不了", true},
	} {
		t.Run(name, func(t *testing.T) {
			s := newScene(t)
			s.rule("bad.js", `on({ type: "tool.ask", command: "ls" }, { timeout: 3 }, `+c.body+`)`)
			s.rule("good.js", `on({ type: "tool.ask" }, () => text("好的"))`)
			s.bash("c0", "pwd") // 先起好
			before := s.scripts()
			for i := range 2 {
				began := time.Now()
				out := s.bash(fmt.Sprintf("c%d", i+1), "ls")
				has(t, out, "[me/good] 好的")
				if took := time.Since(began); took > 7*time.Second || strings.Contains(out, "[me/bad]") {
					t.Errorf("等了 %s，回的是 %s", took, out)
				}
			}
			v := s.one("me/bad")
			has(t, v.Error, c.problem)
			if v.Times != 2 || s.one("me/good").Failed != 0 {
				t.Errorf("坏的运行了 %d 次，好的是 %+v", v.Times, s.one("me/good"))
			}
			if after := s.scripts(); len(before) != 1 || slices.Contains(after, before[0]) == c.dies {
				t.Errorf("脚本进程原来是 %v，后来是 %v", before, after)
			}
			for _, crashed := range s.crashes() {
				if crashed.Kind != crash.Scripts || !c.dies {
					t.Errorf("记了一次崩溃：%+v", crashed)
				}
			}
		})
	}
}

// 一次次攒着不放，把内存吃光时，只重起脚本进程，底座没事。
func TestRulesEatMemory(t *testing.T) {
	s := newScene(t)
	s.rule("bad.js", `
const all = []
on({ type: "tool.ask", command: "ls" }, () => {
  all.push("ab".repeat(1 << 24))
  for (const t = Date.now(); Date.now() - t < 100;);
})`)
	s.rule("good.js", `on({ type: "tool.ask" }, () => text("好的"))`)
	service := 0
	for i := range 40 {
		has(t, s.bash(fmt.Sprintf("c%d", i), "ls"), "[me/good] 好的")
		if service == 0 {
			service = s.pid()
		}
		if strings.Contains(s.one("me/bad").Error, "内存") {
			break
		}
	}
	has(t, s.bash("z", "pwd"), "好的")
	crashes := s.crashes()
	if len(crashes) != 1 || crashes[0].Kind != crash.Scripts || s.pid() != service {
		t.Errorf("记下的崩溃是 %+v，底座原来是 %d，现在是 %d", crashes, service, s.pid())
	}
}

// 脚本进程被杀了，正在问的重新问，记着的值还在。
func TestScriptsKilled(t *testing.T) {
	s := newScene(t)
	s.rule("a.js", `
on({ type: "tool.ask", command: "count" }, e => { const s = state(e.session), n = (s.get("n") ?? 0) + 1; s.set("n", n); return text("第" + n) })
on({ type: "tool.ask", command: "slow" }, async e => { await run("sleep", "0.5"); return text("答了") })`)
	has(t, s.bash("c1", "count"), "第1")
	killAll(s.scripts())
	has(t, s.bash("c2", "count"), "第2")
	cmd, out := s.start(pre("c3", "slow"))
	time.Sleep(250 * time.Millisecond)
	killAll(s.scripts())
	if err := cmd.Wait(); err != nil {
		t.Error(err)
	}
	has(t, out.String(), "[me/a#2] 答了")
	has(t, s.bash("c4", "count"), "第3")
}

// 连着出错十次就停用，状态里报出来，改过文件后恢复，也能手动恢复。
func TestStoppedAfterTenErrors(t *testing.T) {
	s := newScene(t)
	s.rule("a.js", `
on({ type: "tool.ask" }, { name: "bad" }, () => { throw new Error("坏了") })
on({ type: "tool.ask" }, { name: "good" }, () => text("好的"))`)
	fail := func(n int) {
		for range n {
			has(t, s.bash(fmt.Sprintf("c%d", s.count()), "ls"), "好的")
		}
	}
	fail(12)
	v := s.one("me/a#bad")
	if v.State != "stopped" || v.Times != 10 {
		t.Errorf("该停用了：%+v", v)
	}
	if s.one("me/a#good").Times != 12 {
		t.Error("好的那条也停了")
	}
	has(t, strings.Join(s.status().Rules, ""), "me/a#bad", "连着出错 10 次", "坏了")
	s.kill()
	fail(1)
	if v := s.one("me/a#bad"); v.Times != 10 {
		t.Errorf("底座重起后又运行了：%+v", v)
	}
	s.op(&listed{}, "rules", "on", "me/a#bad")
	fail(1)
	if v := s.one("me/a#bad"); v.Times != 11 || v.State != "on" {
		t.Errorf("恢复后是 %+v", v)
	}
	s.rule("a.js", `on({ type: "tool.ask" }, { name: "bad" }, () => text("好的，修了"))`)
	has(t, s.bash("z", "ls"), "[me/a#bad] 好的，修了")
	if st := s.status(); len(st.Rules) != 0 {
		t.Errorf("修好了还报 %v", st.Rules)
	}
}

// 底座十分钟内崩了三次，先停用刚装上的规则再起。
func TestFreshRulesStopWhenTheServiceKeepsCrashing(t *testing.T) {
	s := newScene(t)
	s.rule("a.js", `on({ type: "tool.ask" }, () => text("在"))`)
	for i := range 3 {
		has(t, s.bash(fmt.Sprintf("c%d", i), "ls"), "在")
		s.kill()
	}
	if out := s.bash("c4", "ls"); out != "" {
		t.Errorf("刚装上的规则该停用了：%s", out)
	}
	has(t, strings.Join(s.status().Rules, ""), "me/a", "崩了 3 次")
	s.rule("a.js", `on({ type: "tool.ask" }, () => text("改了"))`)
	has(t, s.bash("c5", "ls"), "改了")
}

// 试跑只说会做什么，不真做，也不动记着的值。
func TestTryRules(t *testing.T) {
	s := newScene(t)
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "开始"})
	for i := range 3 {
		s.ran(fmt.Sprintf("c%d", i), "make", true)
	}
	s.bash("c9", "git push")
	mark := filepath.Join(s.base, "mark")
	text := `
on({ type: "tool.end", command: "make" }, { name: "count" }, async e => {
  const n = (state.repo.get("n") ?? 0) + 1
  state.repo.set("n", n)
  if (n < 3) return
  await run("touch", "` + mark + `")
  await say(e.session, "三次了")
  log("有", (await sessions()).sessions.length, "个会话")
})
on({ type: "tool.ask", command: "git push" }, { name: "push" }, () => deny("不行"))`
	s.file(filepath.Join(s.base, "draft", "x.js"), text)
	s.rule("x.js", text)
	sample := filepath.Join(s.base, "sample.jsonl")
	var events struct{ Events []any }
	s.ask(&events, "events", "--match", `{"type":"tool.ask"}`)
	s.file(sample, line(t, events.Events[0])+"\n"+line(t, map[string]any{"events": events.Events})+"\n")
	for _, c := range []struct {
		args []string
		name string
		runs int
	}{
		{[]string{"x.js"}, "me/x", 4},
		{[]string{"me/x"}, "me/x", 4},
		{[]string{filepath.Join(s.base, "draft", "x.js")}, "try/x", 4},
		{[]string{"x", "--from", sample}, "me/x", 2},
	} {
		var got serve.Trial
		s.op(&got, append([]string{"rules", "try"}, c.args...)...)
		if got.File != c.name || len(got.Runs) != c.runs || got.Listens != 2 || got.Cut {
			t.Errorf("%v：%+v", c.args, got)
			continue
		}
		last := got.Runs[len(got.Runs)-1]
		if last.Reply.Deny != "不行" || last.Rule != c.name+"#push" {
			t.Errorf("%v：最后一次是 %+v", c.args, last)
		}
		if c.runs == 4 {
			third := got.Runs[2]
			if len(got.Runs[1].Would) != 0 || len(third.Would) != 2 || third.Would[0].Op != "run" || third.Would[1].Op != "say" || len(third.Log) != 1 || third.Error != "" {
				t.Errorf("%v：第三次是 %+v", c.args, third)
			}
			has(t, third.Log[0], "有 1 个会话")
		}
	}
	if exists(mark) {
		t.Error("真的运行了命令")
	}
	var mail struct{ Messages []said }
	s.ask(&mail, "messages", "--all")
	if len(mail.Messages) != 0 {
		t.Errorf("真的送了话：%v", mail.Messages)
	}
	if v := s.one("me/x#count"); v.Times != 0 {
		t.Errorf("算进了触发次数：%+v", v)
	}
	s.rule("x.js", "on(")
	if code := s.refused("rules", "try", "x"); code != "rule" {
		t.Errorf("写错的报的是 %s", code)
	}
	if code := s.refused("rules", "try", "none.js"); code != "not_found" {
		t.Errorf("没有的报的是 %s", code)
	}
}

func line(t *testing.T, value any) string {
	t.Helper()
	data, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		t.Fatal(err)
	}
	return string(data)
}

// 每个结果都说得清是谁、哪一行、为什么。
func TestWhyTellsWhere(t *testing.T) {
	s := newScene(t)
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "开始"})
	s.rule("a.js", `
on({ type: "tool.ask", command: "git push" }, () => deny("先跑测试"))
on({ type: "tool.end", command: "make" }, async e => { await say(e.session, "看一眼", { when: "turn.end" }) })
on({ type: "tool.ask", command: "ls" }, { answer: false }, () => text("白说"))`)
	s.bash("c1", "git push")
	s.ran("c2", "make", true)
	s.eventually("没排上", func() bool { return s.one("me/a#2").Times == 1 })
	s.bash("c3", "ls")
	s.eventually("没听到", func() bool { return s.one("me/a#3").Times == 1 })
	s.bash("c4", "pwd")
	has(t, s.hook(payload{"hook_event_name": "Stop"}), "看一眼")
	var texts []string
	for _, e := range s.events() {
		cmd := exec.Command(s.exe, "why", fmt.Sprint(e.Seq))
		cmd.Dir, cmd.Env = s.dir, s.env
		out, err := cmd.Output()
		if err != nil {
			t.Fatal(err)
		}
		texts = append(texts, string(out))
	}
	all := strings.Join(texts, "\n")
	has(t, all,
		"me/a#1（.git/aigit/rules/a.js:2）", "拦下：先跑测试", "结果：拦下：[me/a#1] 先跑测试",
		"message.sent  claude/s1  由 me/a 引起", "还带上了 me/a 的话：看一眼",
		"没写 { answer: true }", "没有谁在听")
}
