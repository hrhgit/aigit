package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 几路同时触发，不停强杀。每次都有回答，不漏记也不重复记。
func TestKilledOverAndOver(t *testing.T) {
	s := newScene(t)
	s.plugin("note", askBash, `say {"text":"收到"}`)
	s.bash("warm", "ls")
	stop := make(chan struct{})
	var killer sync.WaitGroup
	kills := 0
	killer.Go(func() {
		for {
			select {
			case <-stop:
				return
			case <-time.After(300 * time.Millisecond):
				if s.kill() {
					kills++
				}
			}
		}
	})
	var workers sync.WaitGroup
	var mu sync.Mutex
	asked, silent, slowest := 0, 0, time.Duration(0)
	until := time.Now().Add(5 * time.Second)
	for w := range 3 {
		workers.Go(func() {
			for i := 0; time.Now().Before(until); i++ {
				began := time.Now()
				p := pre(fmt.Sprintf("w%d-%d", w, i), "ls")
				p["session_id"] = fmt.Sprint("s", w)
				out := s.hook(p)
				mu.Lock()
				asked++
				if !strings.Contains(out, "收到") {
					silent++
				}
				slowest = max(slowest, time.Since(began))
				mu.Unlock()
			}
		})
	}
	workers.Wait()
	close(stop)
	killer.Wait()
	calls := map[string]int{}
	for _, e := range s.events() {
		if e.Type == "tool.ask" {
			calls[fmt.Sprint(e.Data["call"])]++
		}
	}
	twice := 0
	for _, n := range calls {
		if n > 1 {
			twice++
		}
	}
	crashes := len(s.crashes())
	t.Logf("%d 次 hook，强杀 %d 次，放行 %d，最慢 %s，记下崩溃 %d 次", asked, kills, silent, slowest, crashes)
	if kills < 4 || len(calls) != asked+1 || twice > 0 || silent > asked/50 {
		t.Errorf("记下 %d 个调用，重复 %d 个", len(calls), twice)
	}
	if crashes < kills {
		t.Errorf("强杀 %d 次，只记了 %d 次", kills, crashes)
	}
}

// 问到一半崩了：答过的不再问，没答完的重问。
func TestKilledWhileAsking(t *testing.T) {
	s := newScene(t)
	s.plugin("quick", askBash, `say {"text":"快的"}`)
	s.plugin("slow", askBash, "sleep 700", `say {"text":"慢的"}`)
	cmd, out := s.start(pre("c1", "ls"))
	s.eventually("快的没答完", func() bool {
		data, _ := os.ReadFile(filepath.Join(s.dir, ".git/aigit/agent-service/events/1.jsonl"))
		return strings.Contains(string(data), `"by":"quick"`)
	})
	s.kill()
	if err := cmd.Wait(); err != nil {
		t.Fatal(err)
	}
	has(t, out.String(), "快的", "慢的")
	if quick, slow := len(s.got("quick")), len(s.got("slow")); quick != 1 || slow != 2 {
		t.Errorf("快的问了 %d 次，慢的 %d 次", quick, slow)
	}
	if a, b := s.got("slow")[0]["id"], s.got("slow")[1]["id"]; a != b {
		t.Errorf("重问时编号变了：%v %v", a, b)
	}
	c := s.crashes()
	if len(c) != 1 || c[0].Kind != crash.Service || len(c[0].Hooks) != 1 || c[0].Hooks[0].Passed || c[0].Hooks[0].Session != "claude/s1" {
		t.Errorf("崩溃记录不对：%+v", c)
	}
	if st := s.status(); len(st.Crashes) != 1 || st.Crashes[0].Times != 1 || !st.Running {
		t.Errorf("状态不对：%+v", st)
	}
}

// 刚崩、还没人叫它起来时，也查得到。
func TestCrashIsVisibleBeforeRestart(t *testing.T) {
	s := newScene(t)
	s.bash("c1", "ls")
	s.kill()
	s.eventually("锁没放", func() bool { return s.pid() == 0 })
	if st := s.status(); st.Running || len(st.Crashes) != 1 {
		t.Errorf("状态不对：%+v", st)
	}
}

// 起不来：1 秒左右放行，原文留着，好了以后补记，说得出谁没起作用。
func TestCannotStart(t *testing.T) {
	s := newScene(t)
	s.plugin("guard", askBash, `say {"deny":"不许"}`)
	s.plugin("ear", `{"v":1,"match":{"type":"tool.*"}}`)
	lock, err := kit.TryLock(s.home.Lock())
	if err != nil || lock == nil {
		t.Fatal("占不住锁")
	}
	began := time.Now()
	if out := s.bash("c1", "ls"); out != "" {
		t.Errorf("应当放行：%s", out)
	}
	if took := time.Since(began); took > 2*time.Second {
		t.Errorf("等了 %s 才放行", took)
	}
	c := s.crashes()
	if len(c) != 1 || c[0].Kind != crash.Down || !c[0].Hooks[0].Passed {
		t.Fatalf("应当记下起不来：%+v", c)
	}
	lock.Unlock()
	has(t, s.bash("c2", "ls"), "不许")
	late := []string{}
	for _, e := range s.events() {
		if e.Late {
			late = append(late, e.Type+" "+fmt.Sprint(e.Data["call"]))
		}
	}
	if strings.Join(late, ",") != "tool.ask c1,tool.start c1" {
		t.Errorf("补记的是 %v", late)
	}
	if len(s.got("guard")) != 1 {
		t.Errorf("迟到的不该再问，问了 %d 次", len(s.got("guard")))
	}
	if h := s.crashes()[0].Hooks[0]; h.Session != "claude/s1" || strings.Join(h.Skipped, ",") != "guard" {
		t.Errorf("没说清谁没起作用：%+v", h)
	}
	if left, _ := os.ReadDir(s.home.Missed()); len(left) != 0 {
		t.Errorf("补记后没清掉：%v", left)
	}
}

// 换了坏的新版本：自查不过，旧的继续跑。换了好的：让位，数据接着用。
func TestReplacingTheProgram(t *testing.T) {
	s := newScene(t)
	cmd := exec.Command(s.exe, "serve", "--idle", "4s")
	cmd.Env = s.env
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	s.eventually("底座没起来", func() bool { return s.pid() != 0 && exists(s.home.Socket()) })
	s.bash("c1", "ls")
	first := s.pid()
	if err := os.Rename(s.exe, s.exe+".old"); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(s.exe, []byte("#!/bin/sh\necho 这一版读不了数据; exit 1\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	s.eventually("没记下换版失败", func() bool { c := s.crashes(); return len(c) == 1 && c[0].Kind == crash.Upgrade })
	if s.pid() != first {
		t.Error("坏的新版本不该换上")
	}
	has(t, s.crashes()[0].Error, "这一版读不了数据")
}

func TestGoodReplacementTakesOver(t *testing.T) {
	s := newScene(t)
	cmd := exec.Command(s.exe, "serve", "--idle", "4s")
	cmd.Env = s.env
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	s.eventually("底座没起来", func() bool { return s.pid() != 0 && exists(s.home.Socket()) })
	s.bash("c1", "ls")
	data, _ := os.ReadFile(s.exe)
	if err := os.Rename(s.exe, s.exe+".old"); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(s.exe, append(data, 0), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := cmd.Wait(); err != nil {
		t.Fatalf("应当正常让位：%v", err)
	}
	s.bash("c2", "ls")
	if got := s.events(); len(got) != 5 || len(s.crashes()) != 0 {
		t.Errorf("换版后有 %d 条事件，%d 次崩溃", len(got), len(s.crashes()))
	}
}

// 会话的进程没了，补上结束。没有会话后，闲够了自己退出，不算崩溃。
func TestGoneSessionAndIdleExit(t *testing.T) {
	s := newScene(t)
	dead := exec.Command(s.exe, "schema")
	if err := dead.Run(); err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(s.exe, "serve", "--idle", "1s")
	cmd.Env = s.env
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	s.eventually("底座没起来", func() bool { return exists(s.home.Socket()) })
	s.hook(pre("c1", "ls"), fmt.Sprintf("CLAUDE_PID=%d", dead.Process.Pid))
	if err := cmd.Wait(); err != nil {
		t.Fatalf("应当正常退出：%v", err)
	}
	if len(s.crashes()) != 0 || crash.Running(s.home) != nil {
		t.Error("正常退出不该算崩溃")
	}
	got := s.events()
	if len(got) != 5 || got[3].Type != "tool.end" || got[4].Type != "session.end" || got[4].Data["reason"] != "process_gone" {
		t.Errorf("没补上结束：%+v", got)
	}
}

// 临时仓库清理了整个服务目录，服务不能继续占着已删除的锁。
func TestRemovedServiceLockStopsServer(t *testing.T) {
	s := newScene(t)
	cmd := exec.Command(s.exe, "serve", "--idle", "30s")
	cmd.Env = s.env
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	done := make(chan error, 1)
	go func() { done <- cmd.Wait() }()
	t.Cleanup(func() { _ = cmd.Process.Kill() })
	s.eventually("底座没起来", func() bool { return exists(s.home.Socket()) })
	if err := os.RemoveAll(string(s.home)); err != nil {
		t.Fatal(err)
	}
	// An in-flight event can recreate the directory while teardown finishes.
	if err := os.MkdirAll(string(s.home), 0o700); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(12 * time.Second):
		t.Fatal("服务的锁文件已经删除，底座仍在跑")
	}
}

// 一个仓库的数据坏了，只停这一个。原来的内容不动。
func TestBrokenDataStopsOnlyThatRepository(t *testing.T) {
	s := newScene(t)
	s.plugin("note", askBash, `say {"text":"收到"}`)
	bad := s.dir
	events := filepath.Join(bad, ".git/aigit/agent-service/events")
	if err := os.MkdirAll(events, 0o700); err != nil {
		t.Fatal(err)
	}
	broken := filepath.Join(events, "1.jsonl")
	if err := os.WriteFile(broken, []byte("乱的\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	for range 3 {
		if out := s.bash("c1", "ls"); out != "" {
			t.Errorf("应当放行：%s", out)
		}
	}
	if c := s.crashes(); len(c) != 1 || c[0].Kind != crash.Data {
		t.Errorf("应当只记一次：%+v", c)
	}
	if data, _ := os.ReadFile(broken); string(data) != "乱的\n" {
		t.Errorf("坏掉的数据被改了：%q", data)
	}
	s.dir = filepath.Join(s.base, "other")
	s.git("init", "-q", s.dir)
	if err := os.Mkdir(filepath.Join(s.dir, ".git", "aigit"), 0o700); err != nil {
		t.Fatal(err)
	}
	s.plugin("note", askBash, `say {"text":"收到"}`)
	has(t, s.bash("c2", "ls"), "收到")
}

func exists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}
