package main

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

// 七种共用通知从中心的真实事件一直走到宿主收到的那段话：真实的 aigit、底座和两个插件，
// 宿主是 rig 里的替身。一种场景一个子测试，每家宿主跑同一份。
//
// 接一家新宿主：在 noticeHosts 里加上它，在 after 里写出它报工具结果的原文。
// 场景和预期不用改。单跑一家：
//
//	aigit run -- go test -count=1 -run 'TestNotices/claude' ./aigit-plus/aigit-agent-next
var noticeHosts = []string{"claude"}

// stage 是接好一个工作目录的真实中心。
type stage struct {
	*rig
	main string // 主检出
}

func newStage(t *testing.T, host string) *stage {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("落地前的检查用 sh 写")
	}
	r := newRig(t, host)
	s := &stage{rig: r, main: r.dir}
	bin := filepath.Dir(s.exe)
	s.copy(kittest.Program(t, "aigit", ""), filepath.Join(bin, "aigit"))
	for _, name := range []string{"aigit-autoland", "aigit-notice"} {
		s.copy(kittest.Program(t, name, "aigit-plus/"+name), filepath.Join(bin, name))
	}
	s.env = slices.DeleteFunc(s.env, func(pair string) bool { return strings.HasPrefix(pair, "PATH=") })
	s.scene.env = append(slices.DeleteFunc(s.scene.env, func(pair string) bool { return strings.HasPrefix(pair, "PATH=") }),
		"PATH="+bin+string(os.PathListSeparator)+cleanPath(), "GIT_CONFIG_GLOBAL="+filepath.Join(s.base, "gitconfig"), "AIGIT_NO_SERVICE=1")
	s.write(filepath.Join(s.base, "gitconfig"), "[user]\n\tname = t\n\temail = t@example.invalid\n[init]\n\tdefaultBranch = main\n")
	// 夹具只建了空的数据目录，这里换成真实的中心。
	if err := os.Remove(filepath.Join(s.main, ".git", "aigit")); err != nil {
		t.Fatal(err)
	}
	s.git("-C", s.main, "symbolic-ref", "HEAD", "refs/heads/main")
	s.write(filepath.Join(s.main, "f"), "seed\n")
	s.git("-C", s.main, "add", "f")
	s.git("-C", s.main, "commit", "-q", "-m", "seed")
	s.aigit("", "init")
	s.dir = filepath.Join(s.base, "work")
	s.aigit("", "connect", s.dir)
	s.aigit("", "plugin", "add", "agent-next", "--on-event", "--events", "landed", "--events", "noop", "--events", "rejected", "--events", "canceled", "--events", "reverted")
	s.run("", "aigit-autoland", "install")
	s.run("", "aigit-notice", "install")
	s.fire(onStart, "startup")
	s.fire(onPrompt, "改一下")
	t.Cleanup(func() {
		if t.Failed() {
			for _, op := range [][]string{{"crashes"}, {"events", "--last", "40"}} {
				out, _ := s.try(op...)
				t.Logf("%s：%s", op[0], out)
			}
		}
	})
	return s
}

// cleanPath 去掉装着正式 aigit 的目录，测试里只用刚编的。
func cleanPath() string {
	dirs := filepath.SplitList(os.Getenv("PATH"))
	return strings.Join(slices.DeleteFunc(dirs, func(dir string) bool { return exists(filepath.Join(dir, "aigit")) }), string(os.PathListSeparator))
}

// run 以 agent 的身份在主检出跑一条命令，空的是没有身份。
func (s *stage) run(agent, program string, args ...string) map[string]any {
	s.t.Helper()
	dir := s.main
	if program == "aigit" && len(args) > 0 && args[0] != "init" && args[0] != "connect" && args[0] != "plugin" {
		dir = s.dir
	}
	cmd := exec.Command(filepath.Join(filepath.Dir(s.exe), program), append(args, "--json")...)
	cmd.Dir, cmd.Env = dir, s.scene.env
	if agent != "" {
		cmd.Env = append(slices.Clone(cmd.Env), "AIGIT_AGENT="+agent)
	}
	out, err := cmd.Output()
	got := map[string]any{}
	if err != nil || json.Unmarshal(out, &got) != nil {
		s.t.Fatalf("%s %v：%v %s", program, args, err, out)
	}
	return got
}

func (s *stage) aigit(agent string, args ...string) map[string]any {
	s.t.Helper()
	return s.run(agent, "aigit", args...)
}

func (s *stage) preLand(script string) {
	s.t.Helper()
	path := filepath.Join(s.main, ".git", "aigit", "hooks", "pre-land")
	s.write(path, "#!/bin/sh\n"+script+"\n")
	if err := os.Chmod(path, 0o700); err != nil {
		s.t.Fatal(err)
	}
}

// after 是工具做完后宿主报来的原文。kind 是 write、read 或 check（一条没过的检查）。
func (s *stage) after(hook, kind, path string) string {
	s.t.Helper()
	if s.host != "claude" {
		s.t.Fatalf("还没写 %s 怎样报工具结果", s.host)
	}
	raw, old := map[string]payload{
		"write": {"tool_name": "Write", "tool_input": payload{"file_path": path, "content": "x"}, "tool_response": payload{"type": "update"}},
		"read":  {"tool_name": "Read", "tool_input": payload{"file_path": path}, "tool_response": payload{"type": "text"}},
		"check": {"tool_name": "Bash", "tool_input": payload{"command": "go test ./..."}, "error": "Exit code 1"},
	}[kind], s.raw
	raw["hook_event_name"] = hook
	if kind == "check" && hook == "PostToolUse" {
		raw["hook_event_name"] = "PostToolUseFailure"
	}
	defer func() { s.raw = old }()
	s.raw = func(string, string) payload {
		p := old(onStep, "")
		delete(p, "tool_response")
		for key, value := range raw {
			p[key] = value
		}
		p["tool_use_id"] = "n-" + kind + fmt.Sprint(s.turn)
		return p
	}
	return s.fire("", "")
}

func (s *stage) tool(kind, path string) string {
	s.t.Helper()
	return s.after("PreToolUse", kind, path) + s.after("PostToolUse", kind, path)
}

// others 换成另一个会话做一件事。
func (s *stage) others(session string, do func() string) string {
	old := s.raw
	defer func() { s.raw = old }()
	s.raw = func(kind, arg string) payload {
		p := old(kind, arg)
		p["session_id"] = session
		return p
	}
	return do()
}

func (s *stage) main1() string {
	s.t.Helper()
	cmd := exec.Command("git", "show", "refs/aigit/main:f")
	cmd.Dir, cmd.Env = s.main, s.scene.env
	out, err := cmd.Output()
	if err != nil {
		s.t.Fatal(err)
	}
	return strings.TrimSpace(string(out))
}

// delivered 核对这一家一共收下几句，全部送到。
func (s *stage) delivered(n int) {
	s.t.Helper()
	var got struct{ Messages []said }
	s.eventually(fmt.Sprintf("没有 %d 句都送到", n), func() bool {
		s.ask(&got, "messages", "--to", s.to, "--all")
		return len(got.Messages) == n && !slices.ContainsFunc(got.Messages, func(m said) bool { return m.State != "delivered" })
	})
}

// has 核对宿主收到的一段话。
func (s *stage) has(got string, parts ...string) {
	s.t.Helper()
	for _, part := range parts {
		if !strings.Contains(got, part) {
			s.t.Errorf("宿主收到 %q，里面没有 %q", got, part)
		}
	}
}

func (s *stage) alarms() (texts []string) {
	s.t.Helper()
	for _, raw := range s.run("", "aigit-autoland", "status")["alarms"].([]any) {
		texts = append(texts, raw.(map[string]any)["text"].(string))
	}
	return texts
}

func (s *stage) file() string { return filepath.Join(s.dir, "f") }

// noticeScenes 是七种通知。名字、先后和预期就是交接给别家的那一份。
var noticeScenes = []struct {
	name string
	run  func(*stage)
}{
	// 停下时当场让它接着做，只说一次，改好就落。
	{"检查没过", func(s *stage) {
		s.write(s.file(), "v1\n")
		s.tool("check", "")
		s.has(s.fire(onStop, ""), "这次的改动没进主干", "`go test`")
		if got := s.fire(onStop, ""); strings.Contains(got, "· ") {
			s.t.Errorf("说了第二次：%s", got)
		}
		s.delivered(1)
	}},
	{"落地前的检查没放行", func(s *stage) {
		s.preLand(`echo '{"decision":"deny","reason":"缺少说明"}'`)
		s.write(s.file(), "v1\n")
		s.has(s.fire(onStop, ""), "没通过", "缺少说明")
		s.delivered(1)
		s.preLand("exit 0")
		s.write(s.file(), "v2\n")
		s.fire(onStop, "")
		if got := s.main1(); got != "v2" {
			s.t.Error("改好后没有落地", got)
		}
	}},
	{"没记下版本", func(s *stage) {
		s.git("-C", s.dir, "checkout", "-q", "-b", "side")
		s.write(s.file(), "side\n")
		s.git("-C", s.dir, "commit", "-qam", "side")
		s.git("-C", s.dir, "checkout", "-q", "-")
		s.write(s.file(), "v1\n")
		s.git("-C", s.dir, "commit", "-qam", "mine")
		cmd := exec.Command("git", "-C", s.dir, "merge", "side")
		cmd.Env = s.scene.env
		if cmd.Run() == nil {
			s.t.Fatal("应当冲突")
		}
		s.has(s.fire(onStop, ""), "没能记下这次改动")
		s.delivered(1)
	}},
	// 会话办不了的不告诉它，报警给人看。
	{"落地环境出错", func(s *stage) {
		s.preLand(`echo '{"decision":"deny","reason":"磁盘满了","infra":true}'`)
		s.write(s.file(), "v1\n")
		s.fire(onStop, "")
		s.delivered(0)
		if all := s.alarms(); len(all) != 1 || !strings.Contains(all[0], "磁盘满了") {
			s.t.Error("没有报警", all)
		}
	}},
	// 还在排就不出声。会话闲下来以后才被拒，从外面叫醒它说。
	{"排队过久后被拒", func(s *stage) {
		mark := filepath.Join(s.base, "no")
		s.preLand(`while [ ! -f '` + mark + `' ]; do sleep 0.1; done; echo '{"decision":"deny","reason":"编译不过"}'`)
		s.write(s.file(), "v1\n")
		if got := s.fire(onStop, ""); strings.Contains(got, "· ") {
			s.t.Errorf("还在排就说了：%s", got)
		}
		s.delivered(0)
		if all := s.alarms(); len(all) != 0 {
			s.t.Error("还在排就报警", all)
		}
		s.write(mark, "")
		text := s.arrived(1)
		s.has(text, "编译不过")
		s.remember(s.line(text)) // 宿主把它记成用户说的话
		s.delivered(1)
	}},
	// 作者下一轮开头看到自己的，不被叫醒。
	{"被别人撤回", func(s *stage) {
		landing := s.landAndLeave("")
		s.fire(onPrompt, "继续")
		s.fire(onStop, "")
		s.aigit("claude/bob", "revert", landing)
		s.sent(1)
		if got := s.got(); len(got) != 0 {
			s.t.Error("不该叫醒", got)
		}
		if got := s.others("s3", func() string { return s.tool("read", s.file()) }); strings.Contains(got, "撤回") {
			s.t.Error("作者还在，不用告诉别人", got)
		}
		s.has(s.fire(onPrompt, "继续"), "你落地的", "撤回")
		s.delivered(1)
	}},
	{"撤回后别人先碰文件", func(s *stage) { s.reverted(false) }},
	{"撤回后作者先回来", func(s *stage) { s.reverted(true) }},
	{"误写主检出", func(s *stage) {
		path := filepath.Join(s.main, "f")
		s.has(s.tool("write", path), "主检出", "f", s.dir)
		if got := s.tool("write", s.file()); strings.Contains(got, "主检出") {
			s.t.Error("自己目录里的不用说", got)
		}
		s.delivered(1)
	}},
}

// landAndLeave 让收话的会话落一笔。end 不空时它随后离开。
func (s *stage) landAndLeave(end string) string {
	s.t.Helper()
	s.write(s.file(), "v1\n")
	s.fire(onStop, "")
	if got := s.main1(); got != "v1" {
		s.t.Fatal("没有落地", got)
	}
	if end != "" {
		s.fire(onEnd, "")
	}
	cmd := exec.Command("git", "rev-parse", "refs/aigit/main")
	cmd.Dir, cmd.Env = s.main, s.scene.env
	out, err := cmd.Output()
	if err != nil {
		s.t.Fatal(err)
	}
	return strings.TrimSpace(string(out))
}

// sent 等底座收下给这个会话的第 n 句。
func (s *stage) sent(n int) {
	s.t.Helper()
	s.eventually(fmt.Sprintf("底座没收下第 %d 句", n), func() bool {
		var got struct{ Messages []said }
		s.ask(&got, "messages", "--to", s.to, "--all")
		return len(got.Messages) == n
	})
}

// reverted 是作者离开后被撤回。back 是它先回来。
func (s *stage) reverted(back bool) {
	s.t.Helper()
	s.aigit("claude/bob", "revert", s.landAndLeave("end"))
	s.sent(1)
	author := func() {
		s.fire(onStart, "resume")
		s.has(s.fire(onPrompt, "继续"), "你落地的", "撤回")
		if got := s.fire(onPrompt, "再来"); strings.Contains(got, "撤回") {
			s.t.Error("作者又看到一次", got)
		}
	}
	if back {
		author()
	}
	other := func() string { return s.tool("read", s.file()) }
	first := s.others("s2", other)
	s.has(first, "撤回")
	if strings.Contains(first, "你落地的") || strings.Contains(first, s.to) {
		s.t.Error("给别人的应当是中性的", first)
	}
	if got := s.others("s2", other) + s.others("s3", other); strings.Contains(got, "撤回") {
		s.t.Error("别人只看到一次", got)
	}
	if !back {
		author()
	}
	s.delivered(1)
}

func TestNotices(t *testing.T) {
	for _, host := range noticeHosts {
		for _, c := range noticeScenes {
			t.Run(host+"/"+c.name, func(t *testing.T) {
				t.Parallel()
				c.run(newStage(t, host))
			})
		}
	}
}

// 收下和送出前后杀掉底座，不丢也不多说。
func TestNoticesSurvive(t *testing.T) {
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
