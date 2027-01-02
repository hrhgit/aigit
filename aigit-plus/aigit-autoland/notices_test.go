package main

import (
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 改动没进主干、落地被撤回时谁听到什么。底座由 scene.operate 代答，
// 真实底座和宿主的送达在 aigit-agent-next/notices_test.go。

// preLand 换一份落地前的检查。空的是去掉。
func (s *scene) preLand(script string) {
	s.t.Helper()
	if runtime.GOOS == "windows" {
		s.t.Skip("落地前的检查用 sh 写")
	}
	path := filepath.Join(s.repo, "aigit", "hooks", "pre-land")
	if script == "" {
		if err := os.Remove(path); err != nil {
			s.t.Fatal(err)
		}
		return
	}
	s.Write(path, "#!/bin/sh\n"+script+"\n")
	if err := os.Chmod(path, 0o700); err != nil {
		s.t.Fatal(err)
	}
}

func (s *scene) alarms() []any {
	s.t.Helper()
	o := s.Run(s.Dir, "aigit-autoland", "status", "--json")
	if o.Code != 0 {
		s.t.Fatal(o)
	}
	return o.JSON["alarms"].([]any)
}

// alarmed 核对报着的警。写空的是没有警报。
func (s *scene) alarmed(part string) {
	s.t.Helper()
	all := s.alarms()
	if part == "" {
		if len(all) != 0 {
			s.t.Errorf("不该报警：%v", all)
		}
		return
	}
	if len(all) != 1 || !strings.Contains(all[0].(fields)["text"].(string), part) || all[0].(fields)["dir"] != s.Dir {
		s.t.Errorf("警报 %v，期望一条带 %q", all, part)
	}
}

// fire 让最近定的那个时间到点。
func (s *scene) fire() {
	s.t.Helper()
	if len(s.timers) == 0 {
		s.t.Fatal("没有定下再核对的时间")
	}
	s.emit("timer.fired", fields{"id": s.timers[len(s.timers)-1], "due": 1})
}

// center 把中心最近一条这样的事件原样转给插件，和底座转的一样。
func (s *scene) center(kind string) {
	s.t.Helper()
	all := s.Aigit("events", "--kind", kind)["events"].([]any)
	if len(all) == 0 {
		s.t.Fatal("中心没有事件", kind)
	}
	e := all[len(all)-1].(fields)
	data := fields{"change": e["change"]}
	for key, v := range e["data"].(fields) {
		data[key] = v
	}
	s.emit("aigit."+kind, data)
}

// judge 让排着的问完落地前的检查，再把结局转给插件。平时由排队的后台程序做，
// 夹具里没有它，所以收尾时总是等不到结局。
func (s *scene) judge(outcome string) {
	s.t.Helper()
	if o := s.Run(s.Dir, "aigit", "queue", "run"); o.Code != 0 {
		s.t.Fatal(o)
	}
	s.center(outcome)
}

// heard 核对一共说了几句，最后一句带着这些内容。
func (s *scene) heard(n int, parts ...string) {
	s.t.Helper()
	if len(s.said) != n {
		s.t.Fatalf("说了 %d 句，期望 %d：%+v", len(s.said), n, s.said)
	}
	for _, part := range parts {
		if !strings.Contains(s.said[n-1].Text, part) {
			s.t.Errorf("%q 里没有 %q", s.said[n-1].Text, part)
		}
	}
}

// 检查没过：停下才说，说一次。修好就落。
func TestTellsFailedCheck(t *testing.T) {
	t.Parallel()
	s := setup(t)
	s.write("v1")
	s.check("go test ./...", false)
	s.heard(0)
	if got := s.stop(); !strings.Contains(got, "`go test`") || !strings.Contains(got, "提交") {
		t.Fatal(got)
	}
	s.stop()
	s.heard(1)
	m := s.said[0]
	if m.Need != "act" || !m.Wake || len(m.When) != 2 {
		t.Errorf("%+v", m)
	}
	s.alarmed("")
	s.check("go test ./...", true)
	s.want("v1", 0)
	if len(s.recalled) != 1 || s.recalled[0] != m.Key {
		t.Error("落上以后没有撤回还没送出的话", s.recalled)
	}
}

// 落地前的检查没放行：同一版说一次，改了一版还没过再说一次。
func TestTellsDeniedLanding(t *testing.T) {
	t.Parallel()
	s := setup(t)
	s.preLand(`echo '{"decision":"deny","reason":"缺少说明","paths":["f"]}'`)
	s.write("v1")
	d := bash("commit", "git commit -am one", true)
	s.emit("tool.start", d)
	s.Git("commit", "-am", "one")
	s.emit("tool.end", d)
	s.judge("rejected")
	s.heard(0) // 还没停下
	if got := s.stop(); !strings.Contains(got, "pre-land") || !strings.Contains(got, "缺少说明") || !strings.Contains(got, "f") {
		t.Fatal(got)
	}
	s.stop()
	s.heard(1)
	s.write("v2")
	s.stop()
	s.heard(1) // 还在排
	s.judge("rejected")
	s.heard(2, "缺少说明")
	s.alarmed("")
	s.preLand("")
	s.write("v3")
	s.stop()
	s.want("v3", 0)
	s.heard(2)
}

// 没记下版本：中途不说。停下时和没过的检查合成一条。
func TestTellsUnrecorded(t *testing.T) {
	t.Parallel()
	s := setup(t)
	s.Git("checkout", "-b", "side")
	s.edit("side")
	s.Git("commit", "-am", "side")
	s.Git("checkout", "-")
	s.write("v1")
	s.check("go vet ./...", false)
	s.Git("commit", "-am", "mine")
	if o := s.Run(s.Dir, "git", "merge", "side"); o.Code == 0 {
		t.Fatal("应当冲突")
	}
	s.emit("tool.end", bash("merge", "git merge side", false))
	s.heard(0)
	got := s.stop()
	for _, part := range []string{"2 个原因", "没能记下", "`go vet`"} {
		if !strings.Contains(got, part) {
			t.Errorf("%q 里没有 %q", got, part)
		}
	}
	s.stop()
	s.heard(1)
	s.edit("merged")
	d := bash("commit", "git commit -am merged", true)
	s.emit("tool.start", d)
	s.Git("commit", "-am", "merged")
	s.emit("tool.end", d)
	s.stop()
	s.want("merged", 0)
	s.heard(1)
}

// 环境出错：会话办不了，不告诉它，报警给人看。环境好了自己补落。
func TestAlarmsBrokenEnvironment(t *testing.T) {
	t.Parallel()
	s := setup(t)
	s.preLand(`echo '{"decision":"deny","reason":"磁盘满了","infra":true}'`)
	s.write("v1")
	if got := s.stop(); got != "" {
		t.Fatal(got)
	}
	s.judge("rejected")
	s.heard(0)
	s.alarmed("磁盘满了")
	s.stop()
	s.emit("timer.fired", fields{"id": "recheck/other/1", "due": 1})
	if len(s.timers) != 1 {
		t.Error("一次只定一个再核对的时间", s.timers)
	}
	s.want("seed", 0)
	s.preLand("")
	s.fire()
	s.want("v1", 0)
	s.alarmed("")
	s.heard(0)
}

// 连版本都记不下、会话也办不了时同样报警。
func TestAlarmsBrokenCenter(t *testing.T) {
	t.Parallel()
	if runtime.GOOS == "windows" || os.Getuid() == 0 {
		t.Skip("靠去掉写权限造出故障")
	}
	s := setup(t)
	s.edit("v1")
	objects := filepath.Join(s.repo, "objects")
	lock := func(mode os.FileMode) {
		err := filepath.WalkDir(objects, func(path string, d os.DirEntry, err error) error {
			if err == nil && d.IsDir() {
				return os.Chmod(path, mode)
			}
			return err
		})
		if err != nil {
			t.Fatal(err)
		}
	}
	defer lock(0o700)
	lock(0o500)
	s.stop()
	s.heard(0)
	s.alarmed("没能记下这次改动")
	lock(0o700)
	s.fire()
	s.want("v1", 0)
	s.alarmed("")
}

// 还在排就什么都不说。后来被拒了，会话已经闲着，照样告诉它。
func TestQuietWhileQueued(t *testing.T) {
	t.Parallel()
	s := setup(t)
	s.preLand(`echo '{"decision":"pending","reason":"等编译"}'`)
	s.write("v1")
	s.stop()
	if o := s.Run(s.Dir, "aigit", "queue", "run"); o.Code != 0 {
		t.Fatal(o)
	}
	s.stop()
	s.heard(0)
	s.alarmed("")
	s.want("seed", 0)
	s.preLand(`echo '{"decision":"deny","reason":"编译不过"}'`)
	s.Aigit("queue", "retry", "1")
	s.judge("rejected")
	s.heard(1, "编译不过")
	s.center("rejected")
	s.heard(1)
}

// 目录一直被占着：先不说，太久了转成警报。放开后自己落。
func TestStuckBecomesAlarm(t *testing.T) {
	t.Parallel()
	s := setup(t)
	s.Aigit("hold", "external", "--for", "600")
	s.write("v1")
	s.stop()
	s.alarmed("")
	s.Git("config", "aigit.queueAlarm", "1") // 先查完不报警再调短，机器慢也不会提前到
	time.Sleep(1100 * time.Millisecond)
	s.fire()
	s.alarmed("一直被占着")
	s.heard(0)
	s.Aigit("hold", "external", "--release")
	s.fire()
	s.want("v1", 0)
	s.alarmed("")
}

// 能处理的会话都走了：话仍留给作者，另外报警。有人接着做就说给他。
func TestNobodyLeftToTell(t *testing.T) {
	t.Parallel()
	s := setup(t)
	s.write("v1")
	s.check("go test ./...", false)
	s.away = map[string]bool{"claude/alice": true}
	s.stop()
	s.heard(1, "`go test`")
	s.alarmed("已经离开")
	s.session = "claude/bob"
	s.check("go test ./...", true)
	s.stop()
	s.want("v1", 0)
	s.alarmed("")

	s.session = "claude/alice"
	s.write("v2")
	s.check("go test ./...", false)
	s.session = "claude/bob"
	s.emit("session.end", fields{})
	delete(s.away, "claude/bob")
	s.away["claude/alice"] = true
	s.emit("turn.end", fields{"background": false})
	s.session = "claude/alice"
	s.emit("session.end", fields{})
	s.session = "claude/bob"
	s.stop()
	s.heard(2)
	if s.said[1].To != "claude/bob" {
		t.Error("应当说给引出收尾的会话", s.said[1].To)
	}
}

// 底座没收下：先报警，到时候再说一次，说成了就不报。
func TestRefusedBySeat(t *testing.T) {
	t.Parallel()
	s := setup(t)
	s.write("v1")
	s.check("go test ./...", false)
	s.refuse = "io"
	s.stop()
	s.heard(0)
	s.alarmed("没能告诉会话")
	s.refuse = ""
	s.fire()
	s.heard(1, "`go test`")
	s.alarmed("")
}

// 说完还没存下就中断。重问同一件事，编号不变，底座只收一次。
func TestSameSayAfterCrash(t *testing.T) {
	t.Parallel()
	s := setup(t)
	s.write("v1")
	s.check("go test ./...", false)
	path := statePath(s.repo, s.Dir)
	before, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	s.stop()
	s.shutdown()
	s.Write(path, string(before))
	s.send("again", "turn.end", fields{"background": false})
	s.heard(1)
}

// landed 让一个会话在自己的目录里落一笔，给出落地提交。
func (s *scene) landed(session, text string) string {
	s.t.Helper()
	s.Env = []string{"AIGIT_AGENT=" + session}
	defer func() { s.Env = nil }()
	s.Aigit("sync")
	s.edit(text)
	s.Aigit("land", "-m", "写成 "+text)
	return s.Git("rev-parse", "refs/aigit/main")
}

func (s *scene) revert(session string, args ...string) {
	s.t.Helper()
	s.Env = []string{"AIGIT_AGENT=" + session}
	defer func() { s.Env = nil }()
	s.Aigit(append([]string{"revert"}, args...)...)
}

// touch 是 session 读了 f。给出当场附给它的话。
func (s *scene) touch(session string) string {
	old := s.session
	defer func() { s.session = old }()
	s.session = session
	return s.emit("tool.end", fields{"call": "r", "reads": []fields{{"path": "f"}}, "writes": []string{}, "command": nil, "background": false, "ok": true})
}

// 作者还在：只有它听到一句事实，不叫醒它。
func TestRevertedTellsAuthor(t *testing.T) {
	t.Parallel()
	s := setup(t)
	landing := s.landed("claude/alice", "v1")
	s.revert("claude/bob", landing)
	s.center("reverted")
	s.heard(1, "你落地的", "写成 v1", landing[:12], "f")
	m := s.said[0]
	when, _ := m.When[0].(map[string]any)
	if m.To != "claude/alice" || m.Need != "read" || m.Wake || when["type"] != "turn.start" {
		t.Errorf("%+v", m)
	}
	s.center("reverted") // 中心重发
	s.touch("claude/carol")
	s.touch("claude/alice")
	s.heard(1)
}

// 作者离开了，别人先碰文件，或作者先回来。两种先后，别人都只看到一次中性提示，作者都收到自己的。
func TestRevertedWhileAway(t *testing.T) {
	t.Parallel()
	for _, first := range []string{"别人先碰", "作者先回", "先认识后离开"} {
		t.Run(first, func(t *testing.T) {
			t.Parallel()
			s := setup(t)
			landing := s.landed("claude/alice", "v1")
			s.revert("claude/bob", landing)
			if first != "先认识后离开" {
				s.unknown = map[string]bool{"claude/alice": true}
			}
			s.center("reverted")
			back := func() {
				s.unknown = nil
				s.emit("turn.start", fields{})
				s.emit("turn.start", fields{})
			}
			switch first {
			case "作者先回":
				back()
			case "先认识后离开":
				s.emit("session.end", fields{})
			}
			if got := s.touch("claude/bob"); got != "" {
				t.Error("撤回的人自己知道", got)
			}
			got := s.touch("claude/carol")
			if !strings.Contains(got, "写成 v1") || strings.Contains(got, "你落地的") || strings.Contains(got, "claude/") {
				t.Errorf("中性提示不对：%q", got)
			}
			if got := s.touch("claude/carol") + s.touch("claude/dave"); got != "" {
				t.Error("只提示一次", got)
			}
			if first == "别人先碰" {
				back()
			}
			s.heard(2)
			mine := slices.DeleteFunc(slices.Clone(s.said), func(m kit.Say) bool { return m.To != "claude/alice" })
			if len(mine) != 1 || !strings.Contains(mine[0].Text, "你落地的") {
				t.Errorf("作者没收到自己的：%+v", s.said)
			}
		})
	}
}

// 自己撤的、停放后由 aigit-fix 叫回的，都不再说。
func TestRevertedSilently(t *testing.T) {
	t.Parallel()
	s := setup(t)
	landing := s.landed("claude/alice", "v1")
	s.revert("claude/alice", landing)
	s.center("reverted")
	landing = s.landed("claude/alice", "v2")
	s.revert("claude/bob", landing, "-m", "停下\n\nAigit-Parked: "+landing)
	s.center("reverted")
	s.touch("claude/carol")
	s.heard(0)
}

// 一次退回撤掉几笔，合成一条。
func TestRevertedTogether(t *testing.T) {
	t.Parallel()
	s := setup(t)
	seed := s.Git("rev-parse", "refs/aigit/main")
	s.landed("claude/alice", "v1")
	s.landed("claude/alice", "v2")
	s.revert("claude/bob", "--to", seed)
	for _, raw := range s.Aigit("events", "--kind", "reverted")["events"].([]any) {
		e := raw.(fields)
		data := fields{"change": e["change"]}
		for key, v := range e["data"].(fields) {
			data[key] = v
		}
		s.emit("aigit.reverted", data)
	}
	last := s.said[len(s.said)-1]
	if len(s.said) != 2 || last.Key != s.said[0].Key || !strings.Contains(last.Text, "写成 v1") || !strings.Contains(last.Text, "写成 v2") {
		t.Errorf("后一句应当带齐两笔并替换前一句：%+v", s.said)
	}
}
