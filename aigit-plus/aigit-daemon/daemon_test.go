package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

func TestRunOptionsBelongAfterTheCommand(t *testing.T) {
	repo := kittest.New(t)
	exe := kittest.Program(t, name, "aigit-plus/aigit-daemon")
	for _, args := range [][]string{{"--once", "run"}, {"--C", ".", "status"}, {"run", "--once=false"}} {
		out := repo.Run(repo.Dir, exe, append(args, "--json")...)
		if out.Code != 2 || out.Error() != "usage" {
			t.Fatalf("%v: %+v", args, out)
		}
	}
}

// 两个进程一起争锁。杀掉胜出的那个，再启动必须能在同一路径接管。
func TestConcurrentRunAndRestart(t *testing.T) {
	exe := kittest.Program(t, name, "aigit-plus/aigit-daemon")
	root := t.TempDir()
	home := filepath.Join(root, "aigit", "daemon")
	start := func() *exec.Cmd {
		cmd := exec.Command(exe, "run")
		cmd.Dir = root
		cmd.Env = append(os.Environ(), "HOME="+root, "XDG_STATE_HOME="+root, "GIT_CONFIG_GLOBAL="+filepath.Join(root, "gitconfig"), "AIGIT_NO_SERVICE=1")
		cmd.Stderr = os.Stderr
		if err := cmd.Start(); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() {
			if cmd.ProcessState == nil {
				_ = cmd.Process.Kill()
				_ = cmd.Wait()
			}
		})
		return cmd
	}
	owner := func(a, b *exec.Cmd) *exec.Cmd {
		for {
			if pid := loadState(home).PID; pid != nil {
				for _, c := range []*exec.Cmd{a, b} {
					if c != nil && c.Process.Pid == *pid {
						return c
					}
				}
			}
			time.Sleep(10 * time.Millisecond)
		}
	}
	a, b := start(), start()
	if owner(a, b) == b {
		a, b = b, a
	}
	if err := b.Wait(); err != nil {
		t.Fatal(err)
	}
	check := func(want bool) {
		held, err := kit.LockBusy(filepath.Join(home, "lock"))
		if err != nil || held != want {
			t.Fatalf("锁状态 %v，预期 %v：%v", held, want, err)
		}
	}
	check(true)
	if err := a.Process.Kill(); err != nil {
		t.Fatal(err)
	}
	if err := a.Wait(); err == nil {
		t.Fatal("常驻进程提前退出")
	}
	// 刚派生的 git 在执行新程序时才关闭继承的文件。等系统释放锁后重新启动。
	lock, err := kit.Lock(filepath.Join(home, "lock"))
	if err != nil {
		t.Fatal(err)
	}
	lock.Unlock()
	check(false)
	owner(start(), nil)
	check(true)
}
