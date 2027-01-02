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
//	aigit run -- go test -count=1 -run 'TestNotices/claude' ./aigit-plus/aigit-agent
var noticeHosts = rigs

// stage 是接好一个工作目录的真实中心。
type stage struct {
	*rig
	main string // 主检出
}

func newStage(t *testing.T, host string) *stage {
	s := setupStage(t, host)
	s.fake()
	if host == "agy" {
		// agy 无结束通知，走底座启动和收尾，按实际进程退出补记。
		self, err := os.Executable()
		if err != nil {
			t.Fatal(err)
		}
		s.copy(self, filepath.Join(filepath.Dir(s.exe), "agy"))
		s.scene.env = append(s.scene.env, "CONTROL_HOST=agy")
		s.check([]string{"start", "agy", "--prompt", "改一下"}, s.to)
		t.Cleanup(func() { _, _ = s.try("stop", s.to, "--end") })
	}
	s.fire(onStart, "startup")
	s.fire(onPrompt, "改一下")
	return s
}

func setupStage(t *testing.T, host string) *stage { return buildStage(t, host, false) }
func buildStage(t *testing.T, host string, install bool) *stage {
	t.Helper()
	if runtime.GOOS == "windows" {
		t.Skip("落地前的检查用 sh 写")
	}
	r := &rig{scene: newScene(t), host: host}
	s := &stage{rig: r, main: r.dir}
	bin := filepath.Dir(s.exe)
	s.copy(kittest.Program(t, "aigit", ""), filepath.Join(bin, "aigit"))
	for _, name := range []string{"aigit-autoland", "aigit-notice", "aigit-run"} {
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
	// 真实宿主沿用本机登录目录，显式指定临时程序，防止调用已安装的旧版。
	s.git("-C", s.main, "config", "aigit.agent.program", s.exe)
	s.git("-C", s.main, "config", "aigit.run.program", filepath.Join(bin, "aigit-run"))
	if install {
		s.install(t)
	} else {
		s.aigit("", "init")
	}
	s.dir = filepath.Join(s.base, "work")
	s.aigit("", "connect", s.dir)
	if !install {
		s.aigit("", "plugin", "add", "agent", "--on-event", "--events", "landed", "--events", "noop", "--events", "rejected", "--events", "canceled", "--events", "reverted")
		s.run("", "aigit-autoland", "install")
		s.run("", "aigit-notice", "install")
	}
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
		return s.nativeTool(hook, kind, path)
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
		p["tool_use_id"] = "n-" + kind + s.call()
		return p
	}
	return s.fire("", "")
}

// Codex 只报补丁的路径。用同一文件的写入检验碰到它时的提示。
func (s *stage) nativeTool(hook, kind, path string) string {
	old := s.raw
	defer func() { s.raw = old }()
	s.raw = func(string, string) payload {
		p := old(onWrite, path)
		id := "n-" + kind + s.call()
		switch s.host {
		case "codex":
			p["hook_event_name"], p["tool_use_id"] = hook, id
			if kind == "shell-read" {
				p["tool_name"], p["tool_input"] = "Bash", payload{"command": "cat f"}
			}
			if kind == "check" {
				p["tool_name"], p["tool_input"] = "Bash", payload{"command": "go test ./..."}
				p["tool_response"] = "Process exited with code 1"
			} else {
				p["tool_response"] = "Done"
			}
		case "agy":
			p["hookEventName"] = hook
			call := p["toolCall"].(payload)
			call["id"] = id
			p["result"], p["error"] = "ok", ""
			if kind == "read" {
				call["name"] = "read_file"
			}
			if kind == "check" {
				call["name"], call["args"] = "run_command", payload{"CommandLine": "go test ./..."}
				p["result"] = "Exit code: 1"
			}
		case "dsh":
			p["hook"], p["callId"] = "tools/pre-execute", id
			if kind == "read" {
				p["name"] = "read"
			}
			value := payload{}
			if kind == "check" {
				p["name"], p["args"] = "bash", payload{"command": "go test ./..."}
				value = payload{"kind": "foreground", "exitCode": 1}
			}
			if hook == "PostToolUse" {
				p["hook"] = "tools/post-execute"
				p["result"] = payload{"isError": false, "value": value}
			}
		}
		return p
	}
	return s.fire("", "")
}

func (s *stage) tool(kind, path string) string {
	s.t.Helper()
	s.calls++
	before := s.after("PreToolUse", kind, path)
	after := s.after("PostToolUse", kind, path)
	if s.host == "agy" {
		if strings.Contains(before+after, "· ") {
			s.t.Error("工具前后都不能附话", before, after)
		}
		after += s.fire(onStep, "")
	}
	return before + after
}

// others 换成另一个会话做一件事。
func (s *stage) others(session string, do func() string) string {
	old := s.raw
	defer func() { s.raw = old }()
	s.raw = func(kind, arg string) payload {
		p := old(kind, arg)
		switch s.host {
		case "agy":
			p["conversationId"], p["rootConversationId"] = session, session
		case "dsh":
			p["session"], p["root"] = session, session
		default:
			p["session_id"] = session
		}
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
		if s.host == "agy" || s.host == "codex" {
			reply := s.fire(onStop, "")
			s.has(reply, "检查结果未知", "aigit run --", "`go test`")
			s.delivered(1)
			if strings.Contains(reply, "最近一次检查没过") || s.main1() != "seed" {
				s.t.Error("未知结果应暂缓落地且不能报失败", reply)
			}
			return
		}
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
		s.fire(onPrompt, text)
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
		s.has(s.fire(onPrompt, "继续"), "你落地的", "撤回", landing[:12])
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
		if s.host == "agy" {
			s.check([]string{"stop", s.to, "--end"}, s.to)
		} else {
			s.fire(onEnd, "")
		}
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
	landing := s.landAndLeave("end")
	s.aigit("claude/bob", "revert", landing)
	s.sent(1)
	author := func() {
		if s.host == "agy" {
			s.check([]string{"start", "--session", s.to, "--prompt", "继续"}, s.to)
		}
		s.fire(onStart, "resume")
		s.has(s.fire(onPrompt, "继续"), "你落地的", "撤回", landing[:12])
		if got := s.fire(onPrompt, "再来"); strings.Contains(got, "撤回") {
			s.t.Error("作者又看到一次", got)
		}
	}
	if back {
		author()
	}
	other := func() string { return s.tool("read", s.file()) }
	if s.host == "codex" {
		if got := s.others("s2", func() string { return s.tool("shell-read", s.file()) }); strings.Contains(got, "撤回") {
			s.t.Error("命令没有报出读取路径", got)
		}
	}
	first := s.others("s2", other)
	s.has(first, "供参考", "撤回", landing[:12])
	if strings.Contains(first, "你落地的") || strings.Contains(first, s.to) {
		s.t.Error("给别人的应当是中性的", first)
	}
	if got := s.others("s2", other) + s.others("s3", other); strings.Contains(got, "撤回") {
		s.t.Error("别人只看到一次", got)
	}
	if !back {
		author()
	}
	if got := s.tool("read", s.file()); strings.Contains(got, "撤回") {
		s.t.Error("作者碰文件又看到一次", got)
	}
	s.delivered(1)
	s.to = s.host + "/s2"
	s.delivered(1)
	s.to = s.host + "/s3"
	s.delivered(0)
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
