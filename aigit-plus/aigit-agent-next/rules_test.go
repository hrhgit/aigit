package main

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/serve"
)

// rule 在自己的规则目录里写一个文件。
func (s *scene) rule(name, text string) {
	s.t.Helper()
	s.file(filepath.Join(s.dir, ".git", "aigit", "rules", name), text)
}

func (s *scene) file(path, text string) {
	s.t.Helper()
	err := os.MkdirAll(filepath.Dir(path), 0o700)
	if err == nil {
		err = os.WriteFile(path, []byte(text), 0o600)
	}
	if err != nil {
		s.t.Fatal(err)
	}
}

type listed struct {
	Rules    []serve.RuleView `json:"rules"`
	Problems []string         `json:"problems"`
}

func (s *scene) rules() listed {
	s.t.Helper()
	var got listed
	s.op(&got, "rules")
	return got
}

// one 是名字叫这个的规则。
func (s *scene) one(name string) serve.RuleView {
	s.t.Helper()
	var names []string
	for _, v := range s.rules().Rules {
		if v.Name == name {
			return v
		}
		names = append(names, v.Name)
	}
	s.t.Fatalf("没有规则 %s，有 %v", name, names)
	return serve.RuleView{}
}

func (s *scene) ran(call, command string, ok bool) string {
	s.t.Helper()
	p := pre(call, command)
	p["hook_event_name"], p["tool_response"] = "PostToolUse", map[string]any{"stdout": "x", "stderr": ""}
	if !ok {
		p["hook_event_name"], p["error"] = "PostToolUseFailure", "Exit code 1"
		delete(p, "tool_response")
	}
	return s.hook(p)
}

func (s *scene) wrote(call, path string) string {
	s.t.Helper()
	return s.hook(payload{
		"hook_event_name": "PostToolUse", "tool_name": "Write", "tool_use_id": call,
		"tool_input": map[string]any{"file_path": filepath.Join(s.dir, path), "content": "x"}, "tool_response": map[string]any{},
	})
}

// 文档里写的例子，照原文就能用。
func TestRulesFromTheDocument(t *testing.T) {
	doc, err := os.ReadFile("../../docs/plan-agent/scripts.md")
	if err != nil {
		t.Fatal(err)
	}
	examples := regexp.MustCompile("(?s)```js\n(.*?)```").FindAllStringSubmatch(string(doc), 2)
	s := newScene(t)
	s.rule("push.js", examples[0][1])
	s.rule("again.js", examples[1][1])
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "改一下"})
	if out := s.bash("t0", "git push"); out != "" {
		t.Errorf("还没改过代码，不该拦：%s", out)
	}
	s.wrote("t1", "src/a.rs")
	has(t, s.bash("t2", "git push origin main"), "deny", "[me/push#3] 改完代码还没跑过测试，先跑 cargo test。")
	s.ran("t3", "cargo test", false)
	has(t, s.bash("t4", "git push"), "改完代码还没跑过测试")
	s.ran("t5", "cargo test --lib", true)
	if out := s.bash("t6", "git push"); out != "" {
		t.Errorf("跑过测试了，不该拦：%s", out)
	}
	// 第二个：连续失败三次。
	for i, call := range []string{"f1", "f2", "f3", "f4"} {
		out := s.ran(call, "cargo test", false)
		if (i == 2) != strings.Contains(out, "[me/again] 已经连续失败三次。先把原因写清楚，再改代码。") {
			t.Errorf("第 %d 次失败后：%s", i+1, out)
		}
	}
	v := s.one("me/push#3")
	if v.Where != ".git/aigit/rules/push.js:4" || v.Times != 4 || !v.Answer || v.State != "on" || v.Fired == 0 {
		t.Errorf("列出来的是 %+v", v)
	}
	// 记着的值跟着会话走，底座重启也还在。
	s.wrote("t7", "src/b.rs")
	s.eventually("规则没听到写文件", func() bool { return s.one("me/push#1").Times == 2 })
	s.kill()
	has(t, s.bash("t8", "git push"), "改完代码还没跑过测试")
	other := pre("u1", "git push")
	other["session_id"] = "s2"
	if out := s.hook(other); out != "" {
		t.Errorf("别的会话没改过代码，不该拦：%s", out)
	}
}

// 三处放规则的位置都算，改了自动重新载入，写错了接着用上一版。
func TestPlacesAndReload(t *testing.T) {
	s := newScene(t)
	deny := func(why string) string { return `on({ type: "tool.ask" }, () => deny("` + why + `"))` }
	s.git("-C", s.dir, "config", "user.name", "x")
	s.git("-C", s.dir, "config", "user.email", "x@example.com")
	land := func() {
		s.git("-C", s.dir, "add", "-A")
		s.git("-C", s.dir, "commit", "-qm", "x")
		s.git("-C", s.dir, "update-ref", "refs/aigit/main", "HEAD")
	}
	s.rule("a.js", deny("自己的"))
	shared := filepath.Join(s.dir, ".aigit", "rules", "a.js")
	s.file(shared, `const why = require("./lib/why"), more = require("./lib/more.json")`+"\n"+`on({ type: "tool.ask" }, () => deny(why + more.n))`)
	s.file(filepath.Join(s.dir, ".aigit", "rules", "lib", "why.js"), `module.exports = "共用的"`)
	s.file(filepath.Join(s.dir, ".aigit", "rules", "lib", "more.json"), `{"n": 1}`)
	bundled := filepath.Join(s.base, "demo-rules")
	s.file(filepath.Join(bundled, "b.js"), `on({ type: "tool.ask" }, () => deny("插件的" + config("word")))`)
	s.git("-C", s.dir, "config", "aigit-agent.rules.demo", bundled)
	s.git("-C", s.dir, "config", "aigit.demo.word", "词")
	out := s.bash("t1", "ls")
	has(t, out, "[demo/b] 插件的词", "[me/a] 自己的")
	if strings.Contains(out, "共用的") {
		t.Error("还没落到主干就生效了")
	}
	land()
	has(t, s.bash("t2", "ls"), "[demo/b] 插件的词", "[me/a] 自己的", "[repo/a] 共用的1")

	s.rule("a.js", deny("改过的"))
	s.file(filepath.Join(s.dir, ".aigit", "rules", "lib", "why.js"), `module.exports = "也改过"`)
	land()
	has(t, s.bash("t3", "ls"), "[me/a] 改过的", "[repo/a] 也改过1")

	s.rule("a.js", "const x = 1\non({ type: \"tool.ask\" }, () => deny(")
	has(t, s.bash("t4", "ls"), "[me/a] 改过的")
	if v := s.one("me/a"); v.State != "broken" {
		t.Errorf("列出来的是 %+v", v)
	}
	has(t, strings.Join(s.status().Rules, "\n"), "me/a", "接着用上一版", "a.js:2")
	s.kill() // 底座重起以后也还记得上一版
	has(t, s.bash("t5", "ls"), "[me/a] 改过的", "[repo/a]", "[demo/b]")
	s.rule("a.js", `require("./later"); `+deny("好了"))
	has(t, s.bash("t6", "ls"), "[me/a] 改过的")
	s.rule("later.js", "")
	has(t, s.bash("t7", "ls"), "[me/a] 好了")
	if st := s.status(); len(st.Rules) != 0 {
		t.Errorf("都改好了还报 %v", st.Rules)
	}

	// 停用一条，再恢复。删掉文件就没了。
	s.op(&listed{}, "rules", "off", "me/a")
	if out := s.bash("t8", "ls"); strings.Contains(out, "[me/a]") || s.one("me/a").State != "off" {
		t.Errorf("停用后还在答：%s", out)
	}
	s.op(&listed{}, "rules", "on", "me/a")
	has(t, s.bash("t9", "ls"), "[me/a] 好了")
	if code := s.refused("rules", "off", "me/none"); code != "not_found" {
		t.Errorf("停用不存在的规则报的是 %s", code)
	}
	// 一时读不出来不等于删掉了。
	a := filepath.Join(s.dir, ".git", "aigit", "rules", "a.js")
	if os.Getuid() > 0 {
		err := os.Chmod(a, 0)
		has(t, s.bash("t9b", "ls"), "[me/a] 好了")
		has(t, strings.Join(s.rules().Problems, ""), "读不出来")
		if err = errors.Join(err, os.Chmod(a, 0o600)); err != nil {
			t.Fatal(err)
		}
		has(t, s.bash("t9c", "ls"), "[me/a] 好了")
	}
	if err := os.Remove(a); err != nil {
		t.Fatal(err)
	}
	if out := s.bash("t10", "ls"); strings.Contains(out, "[me/a]") {
		t.Errorf("文件删了还在答：%s", out)
	}
	// 写错的文件在底座没跑时删掉，状态也不再报。
	s.rule("later.js", "on(")
	s.bash("t11", "ls")
	if len(s.status().Rules) != 1 {
		t.Error("该报写错")
	}
	s.kill()
	if err := os.Remove(filepath.Join(s.dir, ".git", "aigit", "rules", "later.js")); err != nil {
		t.Fatal(err)
	}
	s.bash("t12", "ls")
	if st := s.status(); len(st.Rules) != 0 {
		t.Errorf("已经删了还报 %v", st.Rules)
	}
}

// 各个函数都能用。
func TestWhatRulesCanDo(t *testing.T) {
	s := newScene(t)
	s.rule("lots.js", `
on({ type: "tool.ask", command: "first" }, { name: "first" }, () => rewrite({ command: "second" }))
on({ type: "tool.ask", command: "ask" }, { name: "ask" }, async e => {
  const r = await run("sh", "-c", "cat; echo err >&2; exit 4", { input: "进去的" })
  const all = await sessions()
  state.repo.set("seen", [...(state.repo.get("seen") ?? []), e.data.call])
  log("看到了", { call: e.data.call })
  return text([r.out, r.err.trim(), r.code, r.ok, all.sessions.length, state.repo.get("seen").join("+"), config("word"), config("none")].join("|"))
})
on({ type: "turn.end" }, { answer: true, name: "end" }, e => e.data.again ? null : cont("还有一件"))
on({ type: "tool.end", command: "tell" }, { name: "tell" }, async e => {
  const sent = await say(e.session, "过会儿看", { when: "turn.end", key: "k" })
  await say(e.session, "换成这句", { when: "turn.end", key: "k" })
  if (sent.messages.length !== 1) throw new Error("没给出编号")
})
on({ type: "tool.end", command: "wrong" }, { name: "wrong" }, async e => {
  try { await say("claude/none", "x") } catch (error) { log("代码是 " + error.code) }
})
`)
	s.git("-C", s.dir, "config", "aigit-agent.rule.lots.word", "设的")
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "开始"})
	has(t, s.bash("c1", "first"), `"command":"second"`, `"timeout":5`)
	has(t, s.bash("c2", "ask"), "[me/lots#ask] 进去的|err|4|false|1|c2|设的|")
	has(t, s.bash("c3", "ask"), "|c2+c3|")
	s.ran("c4", "tell", true)
	s.eventually("话没排上", func() bool { return s.one("me/lots#tell").Times == 1 })
	out := s.hook(payload{"hook_event_name": "Stop"})
	has(t, out, "换成这句", "me/lots", "[me/lots#end] 还有一件")
	if strings.Contains(out, "过会儿看") {
		t.Errorf("旧的一句也送了：%s", out)
	}
	s.ran("c6", "wrong", true)
	log := filepath.Join(s.dir, ".git", "aigit", "log")
	s.eventually("日志里没有", func() bool {
		out, _ := exec.Command("grep", "-rhE", "--include=*.jsonl", `看到了 .*c2|代码是 no_session`, log).Output()
		return strings.Count(string(out), "\n") == 2
	})
	for _, v := range s.rules().Rules {
		if v.Error != "" {
			t.Errorf("%s 出错了：%s", v.Name, v.Error)
		}
	}
}

// 改写不了的宿主上，写了 orDeny 就改成拦下。
func TestRewriteOrDeny(t *testing.T) {
	r := newRig(t, "agy")
	r.rule("a.js", `on({ type: "tool.ask", kind: "write" }, () => rewrite({ Path: "b.txt" }, { orDeny: true }))`)
	r.begin()
	has(t, r.fire(onWrite, "a.txt"), "deny", "b.txt")
}

// 自己引起的事件默认不听，写了 nested 才听。
func TestRulesDoNotHearThemselves(t *testing.T) {
	s := newScene(t)
	s.rule("self.js", `
on({ type: "tool.end" }, { name: "say" }, async e => { await say(e.session, "一句", { when: "next" }) })
on({ type: "message.sent" }, { name: "quiet" }, () => {})
on({ type: "message.sent" }, { name: "nested", nested: true }, e => log(e.cause))`)
	s.rule("other.js", `on({ type: "message.sent" }, () => {})`)
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "开始"})
	s.ran("c1", "ls", true)
	s.eventually("别的规则没听到", func() bool {
		return s.one("me/other").Times == 1 && s.one("me/self#nested").Times == 1
	})
	time.Sleep(100 * time.Millisecond)
	if n := s.one("me/self#quiet").Times; n != 0 {
		t.Errorf("听到了自己引起的 %d 次", n)
	}
}

// 送话之前问同一个文件里的规则。
func TestRuleIsAskedBeforeSending(t *testing.T) {
	s := newScene(t)
	s.rule("card.js", `
on({ type: "tool.end", command: "make" }, async e => {
  for (const key of ["keep", "drop", "new"]) await say(e.session, "原来的" + key, { when: "turn.end", key, check: true })
})
on({ type: "message.check" }, e => ({ keep: keep(), drop: drop("过时了"), new: text("新的说法") })[e.data.key])`)
	s.hook(payload{"hook_event_name": "UserPromptSubmit", "prompt": "开始"})
	s.ran("c1", "make", true)
	s.eventually("没排上", func() bool { return s.one("me/card#1").Times == 1 })
	out := s.hook(payload{"hook_event_name": "Stop"})
	has(t, out, "原来的keep", "新的说法")
	if strings.Contains(out, "原来的drop") || strings.Contains(out, "原来的new") || strings.Contains(out, "没能核对") {
		t.Errorf("送的是 %s", out)
	}
}
