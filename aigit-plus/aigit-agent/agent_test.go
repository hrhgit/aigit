package main

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/serve"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 测试程序自己也当插件用：名字是 aigit-<名> 时，按 PLUG_<名> 里写的做。
func TestMain(m *testing.M) {
	if h := os.Getenv("CONTROL_HOST"); h != "" && filepath.Base(os.Args[0]) == exeName(h) {
		controlHost(h)
		os.Exit(0)
	}
	if strings.HasPrefix(filepath.Base(os.Args[0]), "codex") {
		os.Exit(fakeCodex())
	}
	name, isPlugin := strings.CutPrefix(strings.TrimSuffix(filepath.Base(os.Args[0]), ".exe"), "aigit-")
	if isPlugin && len(os.Args) == 2 && os.Args[1] == "agent-serve" {
		// 一直开着的：每条都说“在”。
		_ = pipe.Lines(os.Stdin, func(line []byte) {
			var d struct{ N uint64 }
			if json.Unmarshal(line, &d, json.MatchCaseInsensitiveNames(true)) == nil && d.N != 0 {
				fmt.Printf(`{"n":%d,"reply":{"text":"在"}}`+"\n", d.N)
			}
		})
		os.Exit(0)
	}
	if !isPlugin || len(os.Args) != 2 || os.Args[1] != "agent-event" {
		code := m.Run()
		if built.path != "" {
			_ = os.RemoveAll(built.path)
		}
		os.Exit(code)
	}
	os.Exit(plugin(name))
}

// plugin 照旁边 <名>.do 文件里写的做：先记下收到的，再逐条执行。
func plugin(name string) int {
	dir := filepath.Dir(os.Args[0])
	var in bytes.Buffer
	_, _ = in.ReadFrom(os.Stdin)
	f, _ := os.OpenFile(filepath.Join(dir, name+".got"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o600)
	_, _ = f.Write(append(in.Bytes(), '\n'))
	_ = f.Close()
	do, _ := os.ReadFile(filepath.Join(dir, name+".do"))
	for step := range strings.Lines(string(do)) {
		verb, rest, _ := strings.Cut(strings.TrimSpace(step), " ")
		switch verb {
		case "say":
			fmt.Println(rest)
		case "sleep":
			ms, _ := strconv.Atoi(rest)
			time.Sleep(time.Duration(ms) * time.Millisecond)
		case "crash":
			fmt.Fprintln(os.Stderr, rest)
			return 3
		case "crash-once":
			mark := filepath.Join(dir, name+".crashed")
			if _, err := os.Stat(mark); err != nil {
				_ = os.WriteFile(mark, nil, 0o600)
				return 3
			}
		}
	}
	return 0
}

type scene struct {
	t               testing.TB
	exe, hookExe    string
	scriptsExe      string
	dir, plug, base string
	home            wire.Home
	env             []string
	n               int
}

var built struct {
	once sync.Once
	path string
}

func newScene(t testing.TB) *scene {
	t.Helper()
	// Unix socket 的路径不能太长，不用 t.TempDir。
	temp := ""
	if runtime.GOOS == "darwin" {
		temp = "/tmp"
	}
	base, err := os.MkdirTemp(temp, "aa")
	if err != nil {
		t.Fatal(err)
	}
	if base, err = filepath.EvalSymlinks(base); err != nil {
		t.Fatal(err)
	}
	s := &scene{t: t, base: base, dir: filepath.Join(base, "repo"), plug: filepath.Join(base, "plug"), home: wire.Home(filepath.Join(base, "home"))}
	s.exe, s.hookExe = filepath.Join(base, "bin", exeName(name)), filepath.Join(base, "bin", exeName("aigit-agent-hook"))
	for _, dir := range []string{filepath.Join(s.dir, ".git", "aigit"), s.plug, filepath.Dir(s.exe)} {
		if err := os.MkdirAll(dir, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	built.once.Do(func() {
		// 只编一次，全部跑完再删。
		dir, err := os.MkdirTemp("", "aa-build")
		if err != nil {
			t.Fatal(err)
		}
		built.path = dir
		for path, pkg := range map[string]string{name: ".", "aigit-agent-hook": "./hook", "aigit-agent-scripts": "./scripts"} {
			if out, err := exec.Command("go", "build", "-o", filepath.Join(dir, exeName(path)), pkg).CombinedOutput(); err != nil {
				t.Fatalf("编不过：%s", out)
			}
		}
	})
	s.copy(filepath.Join(built.path, filepath.Base(s.exe)), s.exe)
	s.copy(filepath.Join(built.path, filepath.Base(s.hookExe)), s.hookExe)
	s.scriptsExe = filepath.Join(filepath.Dir(s.exe), exeName("aigit-agent-scripts"))
	s.copy(filepath.Join(built.path, filepath.Base(s.scriptsExe)), s.scriptsExe)
	s.env = append(slices.DeleteFunc(os.Environ(), func(pair string) bool {
		return strings.HasPrefix(pair, "CLAUDE") || strings.HasPrefix(pair, "CODEX") || strings.HasPrefix(pair, "AIGIT") || strings.HasPrefix(pair, "GIT_")
	}), "AIGIT_AGENT_HOME="+string(s.home), "HOME="+base, "GIT_CONFIG_NOSYSTEM=1", "XDG_CONFIG_HOME="+base)
	s.git("init", "-q", s.dir)
	t.Cleanup(func() {
		s.kill()
		log, _ := os.ReadFile(s.home.Log())
		if bytes.Contains(log, []byte("DATA RACE")) { // GOFLAGS=-race 时服务把它写在自己的日志里
			t.Error("服务里有竞态")
		}
		if t.Failed() {
			t.Logf("底座的输出：%s", log)
		}
		time.Sleep(50 * time.Millisecond)
		_ = os.RemoveAll(base)
	})
	return s
}

func exeName(name string) string {
	if runtime.GOOS == "windows" {
		return name + ".exe"
	}
	return name
}

func (s *scene) copy(from, to string) {
	s.t.Helper()
	data, err := os.ReadFile(from)
	if err == nil {
		// 正在跑的程序不能原地写，换一个文件上去。
		err = errors.Join(os.WriteFile(to+".new", data, 0o700), os.Rename(to+".new", to))
	}
	if err != nil {
		s.t.Fatal(err)
	}
}

func (s *scene) git(args ...string) {
	s.t.Helper()
	cmd := exec.Command("git", append([]string{"-C", s.base}, args...)...)
	cmd.Env = s.env
	if out, err := cmd.CombinedOutput(); err != nil {
		s.t.Fatalf("git %v：%s", args, out)
	}
}

// plugin 装上一个插件：听什么，收到后做什么。
func (s *scene) plugin(name, register string, do ...string) {
	s.t.Helper()
	self, err := os.Executable()
	if err != nil {
		s.t.Fatal(err)
	}
	program := filepath.Join(s.plug, exeName("aigit-"+name))
	s.copy(self, program)
	s.do(name, do...)
	s.git("-C", s.dir, "config", "aigit."+name+".program", program)
	s.git("-C", s.dir, "config", "--add", "aigit-agent.on."+name, register)
}

func (s *scene) do(name string, do ...string) {
	s.t.Helper()
	if err := os.WriteFile(filepath.Join(s.plug, name+".do"), []byte(strings.Join(do, "\n")), 0o600); err != nil {
		s.t.Fatal(err)
	}
}

// got 是插件收到过的事件。
func (s *scene) got(name string) (events []map[string]any) {
	data, _ := os.ReadFile(filepath.Join(s.plug, name+".got"))
	for line := range bytes.Lines(data) {
		var e map[string]any
		if json.Unmarshal(line, &e) == nil {
			events = append(events, e)
		}
	}
	return events
}

type payload map[string]any

func (s *scene) start(p payload, env ...string) (*exec.Cmd, *bytes.Buffer) {
	s.t.Helper()
	full := payload{"session_id": "s1", "cwd": s.dir, "prompt_id": "p1"}
	for key, value := range p {
		full[key] = value
	}
	raw, err := json.Marshal(full)
	if err != nil {
		s.t.Fatal(err)
	}
	cmd := exec.Command(s.hookExe, "claude")
	var out bytes.Buffer
	cmd.Dir, cmd.Env, cmd.Stdin, cmd.Stdout, cmd.Stderr = s.dir, append(slices.Clone(s.env), env...), bytes.NewReader(raw), &out, os.Stderr
	if err := cmd.Start(); err != nil {
		s.t.Fatal(err)
	}
	return cmd, &out
}

// hook 触发一次，给出写给宿主的话。
func (s *scene) hook(p payload, env ...string) string {
	s.t.Helper()
	cmd, out := s.start(p, env...)
	if err := cmd.Wait(); err != nil {
		s.t.Fatalf("hook 不该失败：%v", err)
	}
	return out.String()
}

func (s *scene) bash(call, command string) string {
	s.t.Helper()
	return s.hook(pre(call, command))
}

func pre(call, command string) payload {
	return payload{"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": call, "tool_input": map[string]any{"command": command, "timeout": 5}}
}

// op 做一个操作，读出 JSON。
func (s *scene) op(into any, args ...string) {
	s.t.Helper()
	cmd := exec.Command(s.exe, append(args, "--json")...)
	cmd.Dir, cmd.Env = s.dir, s.env
	out, err := cmd.Output()
	if err != nil {
		s.t.Fatalf("%v：%v %s", args, err, out)
	}
	if err := json.Unmarshal(out, into); err != nil {
		s.t.Fatalf("%v：%v", args, err)
	}
}

type seen struct {
	Seq      uint64
	ID, Type string
	Late     bool
	Inferred bool
	Data     map[string]any
}

func (s *scene) events() []seen {
	s.t.Helper()
	var got struct{ Events []seen }
	cmd := exec.Command(s.exe, "events", "--last", "100000", "--json")
	cmd.Dir, cmd.Env = s.dir, s.env
	out, err := cmd.Output()
	if err == nil {
		err = json.Unmarshal(out, &got, json.MatchCaseInsensitiveNames(true))
	}
	if err != nil {
		s.t.Fatalf("查事件：%v %s", err, out)
	}
	return got.Events
}

func (s *scene) crashes() []crash.Crash {
	s.t.Helper()
	all, err := crash.Recent(s.home, 0)
	if err != nil {
		s.t.Fatal(err)
	}
	return all
}

func (s *scene) why() []struct {
	Answers []store.Answer
	Result  *store.Result
} {
	s.t.Helper()
	var got struct {
		Events []struct {
			Answers []store.Answer
			Result  *store.Result
		}
	}
	cmd := exec.Command(s.exe, "why", "--json")
	cmd.Dir, cmd.Env = s.dir, s.env
	out, err := cmd.Output()
	if err == nil {
		err = json.Unmarshal(out, &got, json.MatchCaseInsensitiveNames(true))
	}
	if err != nil {
		s.t.Fatalf("why：%v %s", err, out)
	}
	return got.Events
}

func (s *scene) pid() int {
	if busy, _ := kit.LockBusy(s.home.Lock()); !busy {
		return 0
	}
	if run := crash.Running(s.home); run != nil {
		return run.PID
	}
	return 0
}

func (s *scene) kill() bool {
	pid := s.pid()
	if pid == 0 {
		return false
	}
	p, err := os.FindProcess(pid)
	return err == nil && p.Kill() == nil
}

func (s *scene) eventually(what string, ok func() bool) {
	s.t.Helper()
	for until := time.Now().Add(10 * time.Second); !ok(); time.Sleep(20 * time.Millisecond) {
		if time.Now().After(until) {
			s.t.Fatalf("等了 10 秒，%s", what)
		}
	}
}

func (s *scene) status() serve.Status {
	s.t.Helper()
	var st serve.Status
	s.op(&st, "status")
	return st
}
