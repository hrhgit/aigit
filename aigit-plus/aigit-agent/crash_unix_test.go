//go:build unix

package main

import (
	"fmt"
	"os/exec"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/crash"
)

// 卡住：没有回音就结束它再起一个。等插件慢慢回答不算卡住。
func TestStuckServiceIsReplaced(t *testing.T) {
	s := newScene(t)
	s.plugin("note", askBash, "sleep 3000", `say {"text":"收到"}`)
	has(t, s.bash("c1", "ls"), "收到")
	if n := len(s.crashes()); n != 0 {
		t.Fatalf("等插件时被当成卡住：%d 次", n)
	}
	s.do("note", `say {"text":"收到"}`)
	if err := syscall.Kill(s.pid(), syscall.SIGSTOP); err != nil {
		t.Fatal(err)
	}
	began := time.Now()
	has(t, s.bash("c2", "ls"), "收到")
	if took := time.Since(began); took > 7*time.Second {
		t.Errorf("过了 %s 才接上", took)
	}
	if c := s.crashes(); len(c) != 1 || c[0].Kind != crash.Hang {
		t.Errorf("应当记成卡住：%+v", c)
	}
}

// 写不进去：放行，记下来，腾出地方后接着用，不留下半截。
func TestDiskFull(t *testing.T) {
	s := newScene(t)
	// 单个文件最多 16 KiB，写到那么多就和磁盘满了一样失败。
	cmd := exec.Command("sh", "-c", "ulimit -f $1; shift; exec \"$@\"", "sh", "32", s.exe, "serve")
	cmd.Env = s.env
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	s.eventually("底座没起来", func() bool { return exists(s.home.Socket()) })
	for i := range 60 {
		if out := s.bash(fmt.Sprint("c", i), "ls "+strings.Repeat("x", 200)); out != "" {
			t.Fatalf("应当放行：%s", out)
		}
	}
	full := 0
	for _, c := range s.crashes() {
		if c.Kind == crash.Data && strings.Contains(c.Error, "写不进") {
			full++
		}
	}
	if full == 0 {
		t.Fatal("没记下写不进去")
	}
	s.kill()
	_ = cmd.Wait()
	s.plugin("note", askBash, `say {"text":"收到"}`)
	has(t, s.bash("again", "ls"), "收到")
	events := s.events()
	var last *seen
	for i := range events {
		if events[i].Type == "tool.start" {
			last = &events[i]
		}
	}
	if last == nil || last.Data["call"] != "again" {
		t.Errorf("恢复后没记上：%+v", last)
	}
}
