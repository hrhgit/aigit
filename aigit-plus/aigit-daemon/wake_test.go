package main

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"testing"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 用测试程序充当 aigit，记录真正启动的进程及参数。
func TestMain(m *testing.M) {
	if os.Getenv("AIGIT_DAEMON_TEST_RUNNER") != "1" || len(os.Args) < 2 || os.Args[1] != "-C" {
		os.Exit(m.Run())
	}
	cwd, err := os.Getwd()
	if err != nil || !slices.Equal(os.Args[1:], []string{"-C", cwd, "queue", "run", "--background"}) {
		os.Exit(2)
	}
	if err := os.WriteFile("ran-"+strconv.Itoa(os.Getpid()), nil, 0600); err != nil {
		os.Exit(3)
	}
	os.Exit(0)
}

func waitForWake(ready func() bool) {
	for !ready() {
		time.Sleep(10 * time.Millisecond)
	}
}

func wakeLab(t *testing.T) (string, string) {
	t.Helper()
	for _, key := range wakeOverrides {
		t.Setenv(key, "")
		if err := os.Unsetenv(key); err != nil {
			t.Fatal(err)
		}
	}
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	root := kit.DirKey(t.TempDir())
	t.Setenv("AIGIT_EXE", exe)
	t.Setenv("AIGIT_DAEMON_TEST_RUNNER", "1")
	t.Setenv("GIT_CONFIG_GLOBAL", filepath.Join(root, "gitconfig"))
	t.Setenv("GIT_CONFIG_NOSYSTEM", "1")
	t.Setenv("HOME", root)
	t.Setenv("XDG_CONFIG_HOME", root)
	a, b := filepath.Join(root, "a"), filepath.Join(root, "b")
	for _, common := range []string{a, b} {
		if err := os.MkdirAll(wakeDir(common), 0755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(common, "aigit", "state.db"), nil, 0600); err != nil {
			t.Fatal(err)
		}
		if _, _, err := setRepo(common, true); err != nil {
			t.Fatal(err)
		}
	}
	return a, b
}

func awaitOwner(t *testing.T, common string) {
	t.Helper()
	path := filepath.Join(wakeDir(common), "ready.json")
	var got kit.WakeOwner
	waitForWake(func() bool {
		data, err := os.ReadFile(path)
		return err == nil && kit.Decode(data, &got) == nil && got.PID == os.Getpid()
	})
	want := kit.WakeOwner{
		PID: os.Getpid(), Exe: kit.DirKey(os.Getenv("AIGIT_EXE")),
		Home: os.Getenv("HOME"), XDG: os.Getenv("XDG_CONFIG_HOME"),
		Global: os.Getenv("GIT_CONFIG_GLOBAL"), NoSystem: "1",
	}
	if got != want {
		t.Fatal("监听登记与程序环境不同")
	}
}

func wakeRequest(t *testing.T, common, key string) {
	t.Helper()
	path := filepath.Join(wakeDir(common), "job.json")
	if err := kit.WriteAtomic(path, fmt.Appendf(nil, "{\"key\":%q,\"pid\":0}", key)); err != nil {
		t.Fatal(err)
	}
}

func awaitChild(t *testing.T, common, key string) int {
	t.Helper()
	var job kit.WakeJob
	waitForWake(func() bool {
		data, err := os.ReadFile(filepath.Join(wakeDir(common), "job.json"))
		if err != nil || kit.Decode(data, &job) != nil || job.Key != key || job.PID <= 0 {
			return false
		}
		_, err = os.Stat(filepath.Join(common, "ran-"+strconv.Itoa(job.PID)))
		return err == nil
	})
	return job.PID
}

func TestWakeCoalescesEventsAndKeepsRepositoriesIndependent(t *testing.T) {
	a, b := wakeLab(t)
	s := startWakes()
	defer s.close()
	s.update([]string{a, b})
	awaitOwner(t, a)
	awaitOwner(t, b)
	lock, err := kit.Lock(filepath.Join(wakeDir(a), "dispatch.lock"))
	if err != nil {
		t.Fatal(err)
	}
	func() {
		defer lock.Unlock()
		wakeRequest(t, a, "old")
		wakeRequest(t, a, "latest")
		wakeRequest(t, b, "independent")
		awaitChild(t, b, "independent")
	}()
	first := awaitChild(t, a, "latest")
	for range 5 {
		s.update([]string{a, b})
	}
	// 在同一路径原子替换已记 PID 的请求，macOS 也要立刻收到事件。
	wakeRequest(t, a, "again")
	if next := awaitChild(t, a, "again"); next == first {
		t.Fatal("新请求没有交给新进程")
	}
	s.update(nil)
	waitForWake(func() bool {
		_, err := os.Stat(filepath.Join(wakeDir(a), "ready.json"))
		return os.IsNotExist(err)
	})
	seen, err := filepath.Glob(filepath.Join(a, "ran-*"))
	if err != nil || len(seen) != 2 {
		t.Fatalf("同一请求被多次启动 %v: %v", seen, err)
	}
}

func TestWakeRestartsWithWaitingJobAndDrainsOnShutdown(t *testing.T) {
	a, _ := wakeLab(t)
	wakeRequest(t, a, "queued")
	s := startWakes()
	s.update([]string{a})
	awaitOwner(t, a)
	pid := awaitChild(t, a, "queued")
	s.close()
	if _, err := os.Stat(filepath.Join(wakeDir(a), "ready.json")); !os.IsNotExist(err) {
		t.Fatalf("退出后仍有登记 %v", err)
	}
	again := startWakes()
	again.update([]string{a})
	awaitOwner(t, a)
	if reread := awaitChild(t, a, "queued"); reread != pid {
		t.Fatal("重启后重复派出已交接请求")
	}
	wakeRequest(t, a, "before-close")
	again.close()
	awaitChild(t, a, "before-close")
}

func TestWakeRejectsTemporaryLocalConfig(t *testing.T) {
	a, _ := wakeLab(t)
	for _, key := range []string{"GIT_CONFIG_COUNT", "AIGIT_NO_LIB"} {
		t.Run(key, func(t *testing.T) {
			t.Setenv(key, "1")
			s := startWakes()
			s.update([]string{a})
			s.close()
			if s != nil {
				t.Fatal("临时配置环境不应接活")
			}
		})
	}
}

func TestWakeRetiresOnlyItsOwnRegistrationAndChecksStaleRoster(t *testing.T) {
	a, _ := wakeLab(t)
	s := startWakes()
	defer s.close()
	r := &wakeRepo{common: a, dir: wakeDir(a)}
	defer func() { _ = r.stop(s.watcher) }()
	if err := r.process(s.watcher, true, true); err != nil {
		t.Fatal(err)
	}
	wakeRequest(t, a, "retire")
	if _, err := updateWake(a, nil, os.Getpid()+1); err != nil {
		t.Fatal(err)
	}
	awaitOwner(t, a)
	if _, _, err := setRepo(a, false); err != nil {
		t.Fatal(err)
	}
	if _, err := updateWake(a, nil, os.Getpid()); err != nil {
		t.Fatal(err)
	}
	awaitChild(t, a, "retire")
	// 已读取的旧名单迟到，重新核对登记后主动撤下。
	if err := r.process(s.watcher, true, true); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(r.dir, "ready.json")); !os.IsNotExist(err) {
		t.Fatalf("卸载后旧名单重新挂上监听 %v", err)
	}
}

func TestWakeFailedStartKeepsPendingForNextCheck(t *testing.T) {
	a, _ := wakeLab(t)
	ready, err := wakeOwner(a)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := updateWake(a, ready, 0); err != nil {
		t.Fatal(err)
	}
	awaitOwner(t, a)
	wakeRequest(t, a, "retry")
	path := filepath.Join(wakeDir(a), "job.json")
	exe := os.Getenv("AIGIT_EXE")
	t.Setenv("AIGIT_EXE", filepath.Join(a, "absent"))
	if _, err := updateWake(a, nil, 0); err == nil {
		t.Fatal("启动失败却报告已接手")
	}
	data, err := os.ReadFile(path)
	var job kit.WakeJob
	if err != nil || kit.Decode(data, &job) != nil || job.Key != "retry" || job.PID != 0 {
		t.Fatalf("启动失败改变了待办 %s %v", data, err)
	}
	if _, err := os.Stat(filepath.Join(wakeDir(a), "ready.json")); !os.IsNotExist(err) {
		t.Fatalf("启动失败后仍宣告就绪，同目标命令无法立即接手 %v", err)
	}
	t.Setenv("AIGIT_EXE", exe)
	if _, err := updateWake(a, ready, 0); err != nil {
		t.Fatal(err)
	}
	awaitOwner(t, a)
	awaitChild(t, a, "retry")
}

func TestWakeFailedStartPreservesSuccessor(t *testing.T) {
	a, _ := wakeLab(t)
	ready := &kit.WakeOwner{PID: os.Getpid() + 1}
	want, err := json.Marshal(ready)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := updateWake(a, ready, 0); err != nil {
		t.Fatal(err)
	}
	wakeRequest(t, a, "after-handoff")
	t.Setenv("AIGIT_EXE", filepath.Join(a, "absent"))
	if _, err := updateWake(a, nil, 0); err == nil {
		t.Fatal("启动失败却报告已接手")
	}
	got, err := os.ReadFile(filepath.Join(wakeDir(a), "ready.json"))
	if err != nil || !slices.Equal(got, want) {
		t.Fatalf("旧进程撤掉了接班者的登记 %v", err)
	}
}
