package main

import (
	"bufio"
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

type fields = map[string]any

type scene struct {
	*kittest.Repo
	t                    *testing.T
	repo, session, actor string
	seq                  int
	plugin               *exec.Cmd
	in                   io.WriteCloser
	out                  *bufio.Reader
	stderr               bytes.Buffer
	// 替底座记着插件要它做的。away 是已经离开的会话，unknown 是底座没见过的。
	said          []kit.Say
	timers        []string
	recalled      []string
	away, unknown map[string]bool
	refuse        string // 让 say 报这个错误码
}

func setup(t *testing.T) *scene {
	r := kittest.New(t)
	r.Install("aigit-autoland", kittest.Program(t, "aigit-autoland", "aigit-plus/aigit-autoland"))
	r.Write(filepath.Join(r.Dir, "f"), "seed")
	r.Git("add", "f")
	r.Git("commit", "-m", "seed")
	r.Aigit("init")
	dir := filepath.Join(r.Root, "a")
	r.Aigit("connect", dir)
	s := &scene{Repo: r, t: t, repo: filepath.Join(r.Dir, ".git"), session: "claude/alice"}
	r.Dir = dir
	t.Cleanup(s.shutdown)
	return s
}

func (s *scene) shutdown() {
	if s.plugin == nil {
		return
	}
	_ = s.in.Close()
	if err := s.plugin.Wait(); err != nil {
		s.t.Errorf("插件退出 %v %s", err, s.stderr.String())
	}
	s.plugin = nil
}
func (s *scene) begin() {
	s.plugin = s.Command(s.Dir, "aigit-autoland", "agent-serve")
	var err error
	if s.in, err = s.plugin.StdinPipe(); err != nil {
		s.t.Fatal(err)
	}
	out, err := s.plugin.StdoutPipe()
	if err != nil {
		s.t.Fatal(err)
	}
	s.out = bufio.NewReader(out)
	s.plugin.Stderr = &s.stderr
	if err = s.plugin.Start(); err != nil {
		s.t.Fatal(err)
	}
	if err = send(s.in, fields{"hello": fields{"v": 1, "repo": s.repo}}); err != nil {
		s.t.Fatal(err)
	}
}
func (s *scene) emit(kind string, data fields) string {
	s.t.Helper()
	if s.plugin == nil {
		s.begin()
	}
	s.seq++
	return s.send(fmt.Sprint(s.seq), kind, data)
}

// send 发一条事件，替底座答完它要的操作，给出它说给这个会话的话。
func (s *scene) send(id, kind string, data fields) string {
	s.t.Helper()
	if s.plugin == nil {
		s.begin()
	}
	if kind == "tool.end" && data["tool"] == nil {
		data["tool"] = "test"
	}
	var actor any
	if s.actor != "" {
		actor = s.actor
	}
	e := fields{"v": 1, "id": id, "seq": s.seq, "session": s.session, "actor": actor, "dir": s.Dir, "repo": s.repo, "type": kind, "cause": nil, "data": data}
	if strings.HasPrefix(kind, "aigit.") || kind == "timer.fired" {
		e["session"], e["cause"] = "", "autoland"
	}
	if data["late"] == true {
		e["late"] = true
	}
	if err := send(s.in, fields{"event": e, "n": s.seq, "answer": true}); err != nil {
		s.t.Fatal(err)
	}
	before := len(s.said)
	for {
		line, err := s.out.ReadString('\n')
		if err != nil {
			s.t.Fatal(err, s.stderr.String())
		}
		var up struct {
			N     int            `json:"n"`
			Error string         `json:"error"`
			Op    string         `json:"op"`
			ID    string         `json:"id"`
			Args  jsontext.Value `json:"args"`
		}
		if err := json.Unmarshal([]byte(line), &up); err != nil {
			s.t.Fatal(err, line)
		}
		if up.Op != "" {
			if err := send(s.in, s.operate(up.Op, up.ID, up.Args)); err != nil {
				s.t.Fatal(err)
			}
			continue
		}
		if up.Error != "" || up.N != s.seq {
			s.t.Fatalf("%s: %s", kind, line)
		}
		break
	}
	var texts []string
	for _, m := range s.said[before:] {
		if m.To == s.session {
			texts = append(texts, m.Text)
		}
	}
	return strings.Join(texts, "\n\n")
}

// operate 照底座的规矩答一个操作。编号相同的话只收一次。
func (s *scene) operate(op, id string, args jsontext.Value) fields {
	s.t.Helper()
	failed := func(code string) fields { return fields{"id": id, "ok": false, "error": code, "message": code} }
	done := func(data fields) fields { return fields{"id": id, "ok": true, "data": data} }
	var a struct {
		kit.Say
		Match struct {
			Session string `json:"session"`
		} `json:"match"`
	}
	if err := json.Unmarshal(args, &a); err != nil {
		s.t.Fatal(err)
	}
	switch op {
	case "emit":
		return done(fields{"seq": s.seq})
	case "sessions":
		if s.away[a.Match.Session] || s.unknown[a.Match.Session] {
			return done(fields{"sessions": []fields{}})
		}
		return done(fields{"sessions": []fields{{"phase": "busy"}}})
	case "say":
		if s.refuse != "" {
			return failed(s.refuse)
		}
		if s.unknown[a.To] {
			return failed("no_session")
		}
		if !slices.ContainsFunc(s.said, func(m kit.Say) bool { return m.ID == a.ID }) {
			s.said = append(s.said, a.Say)
		}
		return done(fields{"messages": []fields{}})
	case "messages":
		// 只在作者离开时问，算它一句都没看到。
		waiting := []fields{}
		for _, m := range s.said {
			if m.To == a.To {
				waiting = append(waiting, fields{"id": m.ID, "to": m.To, "state": "waiting", "key": m.Key, "from": "autoland"})
			}
		}
		return done(fields{"messages": waiting})
	case "recall":
		s.recalled = append(s.recalled, a.Key)
		return done(fields{"messages": []fields{}})
	case "timer":
		s.timers = append(s.timers, a.ID)
		return done(fields{})
	}
	s.t.Fatalf("没料到的操作 %s", op)
	return nil
}
func send(out io.Writer, value any) error {
	data, err := json.Marshal(value)
	if err == nil {
		_, err = out.Write(append(data, '\n'))
	}
	return err
}
func (s *scene) edit(text string) { s.Write(filepath.Join(s.Dir, "f"), text) }
func (s *scene) write(text string) {
	s.edit(text)
	s.emit("tool.end", fields{"call": "edit", "command": nil, "background": false, "writes": []string{"f"}, "ok": true})
}
func (s *scene) stop() string { return s.emit("turn.end", fields{"background": false}) }
func (s *scene) want(text string, holds int) {
	s.t.Helper()
	if got := s.Git("show", "refs/aigit/main:f"); got != text {
		s.t.Errorf("主干 %q，期望 %q", got, text)
	}
	list := s.Aigit("hold", "--list")["holds"].([]any)
	if len(list) != holds {
		s.t.Errorf("占位 %v，期望 %d", list, holds)
	}
}
func (s *scene) counts(versions, queued, landed int) {
	s.t.Helper()
	got := map[string]int{}
	for _, event := range s.Aigit("events")["events"].([]any) {
		got[event.(fields)["kind"].(string)]++
	}
	if got["version"] != versions || got["enqueued"] != queued || got["landed"] != landed {
		s.t.Errorf("中心事件 %v，期望版本/排队/落地 %d/%d/%d", got, versions, queued, landed)
	}
}
func bash(call, cmd string, ok bool) fields {
	return fields{"call": call, "command": cmd, "commands": [][]string{strings.Fields(cmd)}, "background": false, "writes": nil, "ok": ok}
}
func (s *scene) check(cmd string, pass bool) {
	d := bash("test", cmd, pass)
	s.emit("tool.start", d)
	s.emit("tool.end", d)
}

func TestRecord(t *testing.T) {
	s := setup(t)
	s.edit("unreported")
	s.emit("tool.end", fields{"call": "r", "writes": []string{}, "command": nil, "background": false})
	s.emit("tool.end", fields{"call": "late", "writes": nil, "late": true, "command": nil, "background": nil})
	s.counts(0, 0, 0)
	s.emit("tool.end", bash("failed", "editor", false))
	s.counts(1, 0, 0)
	s.write("one")
	s.counts(2, 0, 0)
	s.edit("missed")
	if reply := s.stop(); reply != "" {
		t.Fatal(reply)
	}
	s.stop()
	s.want("missed", 0)
	s.counts(3, 1, 1)
	if title := s.Git("log", "-1", "--format=%s", "refs/aigit/main"); !strings.Contains(title, "f") {
		t.Fatal(title)
	}
}
func TestChecks(t *testing.T) {
	s := setup(t)
	s.write("v1")
	d := bash("check", "go test ./...", true)
	s.emit("tool.start", d)
	s.edit("v2")
	s.emit("tool.end", d)
	s.want("seed", 0)
	s.check("cargo test -p foo", false)
	s.check("go vet ./...", false)
	s.stop()
	s.shutdown()
	s.session = "claude/bob"
	s.check("cargo test -p bar", true)
	s.check("go vet ./...", true)
	s.stop()
	s.want("seed", 0)
	s.check("cargo test --package foo -p bar", true)
	s.want("v2", 0)
}
func TestCommit(t *testing.T) {
	s := setup(t)
	s.write("before")
	s.check("go test ./...", false)
	d := bash("commit", "git commit -am subject", true)
	s.emit("tool.start", d)
	s.want("seed", 1)
	s.Git("commit", "-am", "first")
	s.edit("second")
	s.Git("commit", "-am", "subject")
	s.edit("after")
	s.emit("tool.end", d)
	s.want("after", 0)
	if got := s.Git("log", "-1", "--format=%B", "refs/aigit/main"); !strings.Contains(got, "subject") || !strings.Contains(got, "first") {
		t.Fatal(got)
	}
}
func TestWritersAndExternalHold(t *testing.T) {
	s := setup(t)
	s.write("a")
	s.session = "claude/bob"
	s.write("b")
	s.stop()
	s.want("seed", 0)
	s.Aigit("hold", "external", "--for", "60")
	s.session = "claude/alice"
	s.stop()
	s.want("seed", 1)
	s.Aigit("hold", "external", "--release")
	s.stop()
	s.want("b", 0)
	s.counts(2, 1, 1)
}

// run 的占位只挡跟进，不挡排队。看上去相似的外部键仍须等主人放开。
func TestRunnerKeepsItsHoldAcrossLanding(t *testing.T) {
	s := setup(t)
	run := kit.RunHold(s.Dir, t.TempDir())
	external := "aigit-run-123456789abcdefg"
	s.Aigit("hold", run.Key, "--for", "60")
	s.Aigit("hold", external, "--for", "60")
	s.write("edited")
	s.stop()
	s.want("seed", 2)
	s.Aigit("hold", "--release", external)
	s.stop()
	s.want("edited", 1)
	s.Aigit("hold", "--release", run.Key)
	s.want("edited", 0)
}

func TestChildrenAndTasks(t *testing.T) {
	s := setup(t)
	s.write("a")
	for i, call := range []string{"one", "two"} {
		d := bash(call, "sleep 1", true)
		d["background"] = true
		s.emit("tool.start", d)
		if i == 0 {
			s.emit("tool.end", d)
		}
		s.emit("task.start", fields{"task": call, "call": call})
		if i == 1 {
			s.emit("tool.end", d)
		}
	}
	s.actor = "sub"
	s.emit("actor.start", fields{})
	s.write("child")
	s.actor = ""
	s.stop()
	s.want("seed", 3)
	s.shutdown()
	for i, call := range []string{"one", "two"} {
		s.emit("task.end", fields{"task": call, "call": call, "outcome": "normal"})
		s.want("seed", 2-i)
	}
	s.actor = "sub"
	s.edit("last")
	s.emit("actor.end", fields{})
	s.want("last", 0)
	s.counts(3, 1, 1)
}
func TestConflict(t *testing.T) {
	s := setup(t)
	s.write("local")
	dir := s.Dir
	s.Dir = filepath.Dir(s.repo)
	peer := filepath.Join(s.Root, "peer")
	s.Aigit("connect", peer)
	s.Dir = peer
	s.edit("other")
	s.Aigit("land")
	s.Dir = dir
	s.check("go test ./...", true)
	if reply := s.stop(); !strings.Contains(reply, "aigit merge") || !strings.Contains(reply, "f") {
		t.Fatal(reply)
	}
	s.shutdown()
	if reply := s.stop(); reply != "" {
		t.Fatal(reply)
	}
	s.want("other", 0)
}

// 在临时中心真实执行命令，在请求发出前或已写入、应答尚未返回时杀掉插件。
func TestHostRestart(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("故障注入使用 sh 和 kill")
	}
	s := setup(t)
	for name, dir := range map[string]string{"aigit-agent": "aigit-plus/aigit-agent", "aigit-agent-hook": "aigit-plus/aigit-agent/hook"} {
		s.Install(name, kittest.Program(t, name, dir))
	}
	home, err := os.MkdirTemp("", "al")
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = os.RemoveAll(home) }()
	proxy := filepath.Join(s.Root, "proxy")
	s.Write(proxy, `#!/bin/sh
if [ "$1" = request ]; then
  IFS= read -r line || exit 1
  printf '%s\n' "$line" > "$HOME/input"
  exec < "$HOME/input"
fi
if [ -f "$HOME/$1.before" ]; then
  mv "$HOME/$1.before" "$HOME/seen.before"
  kill -9 "$PPID"
  exit 1
fi
"$HOME/bin/aigit" "$@" > "$HOME/result"
status=$?
if [ -f "$HOME/$1.after" ]; then
  mv "$HOME/$1.after" "$HOME/seen.$1"
  kill -9 "$PPID"
fi
cat "$HOME/result"
exit "$status"
`)
	if err := os.Chmod(proxy, 0700); err != nil {
		t.Fatal(err)
	}
	launcher := filepath.Join(s.Root, "plugin")
	s.Write(launcher, `#!/bin/sh
export AIGIT_EXE="$HOME/proxy"
exec "$HOME/bin/aigit-autoland" "$@"
`)
	if err := os.Chmod(launcher, 0700); err != nil {
		t.Fatal(err)
	}
	s.Env = []string{"AIGIT_AGENT_HOME=" + home}
	s.Git("config", "aigit.autoland.program", launcher)
	for range 2 {
		if o := s.Run(s.Dir, "aigit-autoland", "install"); o.Code != 0 {
			t.Fatal(o)
		}
	}
	service := s.Command(s.Dir, "aigit-agent", "serve")
	service.Stderr = os.Stderr
	if err := service.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() { _ = service.Process.Kill(); _ = service.Wait() }()
	hook := func(kind, call string) {
		f := fields{"session_id": "test", "cwd": s.Dir, "hook_event_name": kind, "prompt_id": call, "prompt": "edit", "tool_use_id": call, "tool_name": "Edit", "tool_input": fields{"file_path": filepath.Join(s.Dir, "f")}, "tool_response": fields{"success": true}, "background_tasks": []string{}}
		cmd := s.Command(s.Dir, "aigit-agent-hook", "claude")
		var in bytes.Buffer
		if err := send(&in, f); err != nil {
			t.Fatal(err)
		}
		cmd.Stdin = &in
		if out, err := cmd.CombinedOutput(); err != nil {
			t.Fatalf("%v %s", err, out)
		}
	}
	// 首轮后编辑先记在上一基线，Stop 跟上主干时同一棵树换基线再记一次。
	for i, point := range []string{"publish.after", "request.before", "request.after"} {
		hook("UserPromptSubmit", point)
		s.edit(point)
		s.Write(filepath.Join(s.Root, point), "")
		hook("PostToolUse", point)
		s.counts(max(1, 2*i), i, i)
		hook("Stop", point)
		s.want(point, 0)
		s.counts(2*i+1, i+1, i+1)
	}
	seen := map[string]bool{}
	for _, raw := range s.Aigit("events")["events"].([]any) {
		e := raw.(fields)
		if e["kind"] != "version" {
			continue
		}
		d := e["data"].(fields)
		k := d["base"].(string) + d["tree"].(string)
		if seen[k] {
			t.Fatal("同一基线重复记版本", k)
		}
		seen[k] = true
	}
	for _, name := range []string{"seen.publish", "seen.before", "seen.request"} {
		if _, err := os.Stat(filepath.Join(s.Root, name)); err != nil {
			t.Error(err)
		}
	}
	if got := s.Git("rev-list", "--count", "refs/aigit/main"); got != "4" {
		t.Error(got)
	}
	if o := s.Run(s.Dir, "aigit-autoland", "uninstall"); o.Code != 0 {
		t.Fatal(o)
	}
}
