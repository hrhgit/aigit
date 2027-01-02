package main

import (
	"bufio"
	"encoding/json/v2"
	"fmt"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// rig 是一家假宿主：按它真实的格式触发 hook，按它真实的方式收外面送来的话。
type rig struct {
	*scene
	host  string
	to    string // 会话地址
	env   []string
	turn  int
	calls int
	path  string // 会话记录
	// raw 写出一次 hook 的原文，extra 是这一次特有的。
	raw    func(kind, arg string) payload
	stdout *os.File // 不空就让 hook 往这里回话
	// line 写出会话记录里用户说的一行。
	line func(text string) payload

	mu     sync.Mutex
	taken  []string
	answer string // 收到话以后怎么回：空的是收下，refuse 拒绝，silent 不吭声
}

// 每家都有的几种 hook。
const (
	onStart  = "start"
	onPrompt = "prompt"
	onStep   = "step"  // 正在干活时能附话的一次
	onWrite  = "write" // 改一个文件
	onStop   = "stop"
	onEnd    = "end"
)

var rigs = []string{"claude", "codex", "agy", "dsh"}

func newRig(t *testing.T, name string) *rig {
	t.Helper()
	r := &rig{scene: newScene(t), host: name}
	r.to = name + "/" + map[string]string{"claude": "s1", "codex": "s1", "agy": "s1", "dsh": "s1"}[name]
	map[string]func(){"claude": r.claude, "codex": r.codex, "agy": r.agy, "dsh": r.dsh}[name]()
	r.write(r.path, "")
	r.scene.env = append(r.scene.env, "AIGIT_AGENT_DIE="+filepath.Join(r.base, "die"))
	return r
}

// dieAt 让底座走到这一步时当场没了。
func (r *rig) dieAt(where string) { r.write(filepath.Join(r.base, "die"), where) }

func (r *rig) died() {
	r.t.Helper()
	r.eventually("底座没有死在那一步", func() bool { return !exists(filepath.Join(r.base, "die")) })
}

func (r *rig) write(path, text string) {
	r.t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		r.t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
		r.t.Fatal(err)
	}
}

// remember 往会话记录里加一行。
func (r *rig) remember(row payload) {
	r.t.Helper()
	line, err := json.Marshal(row)
	if err != nil {
		r.t.Fatal(err)
	}
	f, err := os.OpenFile(r.path, os.O_APPEND|os.O_WRONLY, 0o600)
	if err != nil {
		r.t.Fatal(err)
	}
	defer func() { _ = f.Close() }()
	if _, err := f.Write(append(line, '\n')); err != nil {
		r.t.Fatal(err)
	}
}

func now() string { return time.Now().UTC().Format(time.RFC3339Nano) }

// take 收下外面送来的一句话，给出该怎么回。
func (r *rig) take(text string) string {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.answer != "refuse" {
		r.taken = append(r.taken, text)
	}
	return r.answer
}

func (r *rig) set(answer string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.answer = answer
}

func (r *rig) got() []string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return slices.Clone(r.taken)
}

// arrived 等外面送来第 n 句话。
func (r *rig) arrived(n int) string {
	r.t.Helper()
	r.eventually(fmt.Sprintf("第 %d 句话没送来", n), func() bool { return len(r.got()) >= n })
	return r.got()[n-1]
}

// launch 触发一次 hook，不等它。
func (r *rig) launch(kind, arg string) (*exec.Cmd, *strings.Builder) {
	r.t.Helper()
	switch kind {
	case onPrompt:
		r.turn++
		r.calls = 0
		r.status("busy")
	case onStep, onWrite:
		r.calls++
	}
	raw, err := json.Marshal(r.raw(kind, arg))
	if err != nil {
		r.t.Fatal(err)
	}
	cmd := exec.Command(r.hookExe, r.host)
	out := &strings.Builder{}
	cmd.Dir, cmd.Env, cmd.Stdin, cmd.Stdout, cmd.Stderr = r.dir, append(slices.Clone(r.scene.env), r.env...), strings.NewReader(string(raw)), out, os.Stderr
	if r.stdout != nil {
		cmd.Stdout = r.stdout
	}
	if err := cmd.Start(); err != nil {
		r.t.Fatal(err)
	}
	return cmd, out
}

// fire 触发一次 hook，给出写给宿主的。没被留下的停下以后就闲了。
func (r *rig) fire(kind, arg string) string {
	r.t.Helper()
	cmd, out := r.launch(kind, arg)
	return r.finish(kind, cmd, out)
}

func (r *rig) finish(kind string, cmd *exec.Cmd, out *strings.Builder) string {
	r.t.Helper()
	if err := cmd.Wait(); err != nil {
		r.t.Fatalf("hook 不该失败：%v", err)
	}
	if kind == onStop && !strings.Contains(out.String(), "· ") {
		r.status("idle")
	}
	return out.String()
}

// status 写 Claude Code 给会话的登记，别家不需要。
func (r *rig) status(now string) {
	if r.host == "claude" {
		r.write(filepath.Join(r.base, ".claude", "sessions", "cc.json"), fmt.Sprintf(
			`{"sessionId":"s1","messagingSocketPath":%q,"status":%q,"statusUpdatedAt":%d}`, filepath.Join(r.base, "cc.sock"), now, time.Now().UnixMilli()))
	}
}

func (r *rig) listen(network, address string, each func(net.Conn)) net.Listener {
	r.t.Helper()
	l, err := net.Listen(network, address)
	if err != nil {
		r.t.Fatal(err)
	}
	r.t.Cleanup(func() { _ = l.Close() })
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				return
			}
			go func() {
				defer func() { _ = c.Close() }()
				each(c)
			}()
		}
	}()
	return l
}

func (r *rig) claude() {
	r.path = filepath.Join(r.base, "transcript.jsonl")
	socket := filepath.Join(r.base, "cc.sock")
	r.env = []string{"CLAUDE_CODE_MESSAGING_SOCKET=" + socket, "CLAUDE_CODE_MESSAGING_TOKEN=secret"}
	r.status("idle")
	r.listen("unix", socket, func(c net.Conn) {
		in := bufio.NewReader(c)
		auth, _ := in.ReadString('\n')
		var user struct {
			Message struct{ Content string } `json:"message"`
		}
		line, _ := in.ReadBytes('\n')
		if strings.Contains(auth, "secret") && json.Unmarshal(line, &user, json.MatchCaseInsensitiveNames(true)) == nil && user.Message.Content != "" {
			r.take(user.Message.Content) // 它从不回话
		}
	})
	r.raw = func(kind, arg string) payload {
		p := payload{"session_id": "s1", "cwd": r.dir, "transcript_path": r.path, "prompt_id": fmt.Sprint("p", r.turn)}
		for key, value := range map[string]payload{
			onStart:  {"hook_event_name": "SessionStart", "source": arg},
			onPrompt: {"hook_event_name": "UserPromptSubmit", "prompt": arg},
			onStep:   pre(r.call(), "ls"),
			onWrite:  {"hook_event_name": "PreToolUse", "tool_name": "Write", "tool_use_id": r.call(), "tool_input": map[string]any{"file_path": filepath.Join(r.dir, arg), "content": "x"}},
			onStop:   {"hook_event_name": "Stop", "stop_hook_active": false},
			onEnd:    {"hook_event_name": "SessionEnd", "reason": "other"},
		}[kind] {
			p[key] = value
		}
		return p
	}
	r.line = func(text string) payload {
		return payload{"type": "user", "timestamp": now(), "message": payload{"content": text}}
	}
}

func (r *rig) call() string { return fmt.Sprintf("c%d-%d", r.turn, r.calls) }

func (r *rig) codex() {
	home := filepath.Join(r.base, "codex")
	r.path = filepath.Join(home, "sessions", "2027", "01", "01", "rollout-s1.jsonl")
	if err := os.MkdirAll(filepath.Join(home, "thread-writer-locks"), 0o700); err != nil {
		r.t.Fatal(err)
	}
	lock, err := kit.TryLock(filepath.Join(home, "thread-writer-locks", "s1.lock"))
	if err != nil || lock == nil {
		r.t.Fatal("占不住锁")
	}
	r.t.Cleanup(lock.Unlock)
	self, err := os.Executable()
	if err != nil {
		r.t.Fatal(err)
	}
	r.copy(self, filepath.Join(r.base, "bin", exeName("codex")))
	// codex 命令把话转到这个地址，这边决定它怎么退出。
	address := filepath.Join(r.base, "cx.sock")
	r.listen("unix", address, func(c net.Conn) {
		var text string
		line, _ := bufio.NewReader(c).ReadBytes('\n')
		if json.Unmarshal(line, &text) == nil {
			_, _ = c.Write([]byte(r.take(text) + "\n"))
		}
	})
	r.scene.env = append(r.scene.env, "PATH="+filepath.Join(r.base, "bin")+string(os.PathListSeparator)+os.Getenv("PATH"), "FAKE_CODEX="+address)
	r.raw = func(kind, arg string) payload {
		p := payload{"session_id": "s1", "cwd": r.dir, "transcript_path": r.path, "turn_id": fmt.Sprint("t", r.turn), "model": "m"}
		for key, value := range map[string]payload{
			onStart:  {"hook_event_name": "SessionStart", "source": arg},
			onPrompt: {"hook_event_name": "UserPromptSubmit", "prompt": arg},
			onStep:   {"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": r.call(), "tool_input": payload{"command": "ls"}},
			onWrite: {"hook_event_name": "PreToolUse", "tool_name": "apply_patch", "tool_use_id": r.call(), "tool_input": payload{
				"command": "*** Begin Patch\n*** Update File: " + arg + "\n@@\n-a\n+b\n*** End Patch"}},
			onStop: {"hook_event_name": "Stop", "stop_hook_active": false},
			onEnd:  {"hook_event_name": "SessionEnd", "reason": "other"},
		}[kind] {
			p[key] = value
		}
		return p
	}
	r.line = func(text string) payload {
		return payload{"type": "response_item", "timestamp": now(), "payload": payload{
			"type": "message", "role": "user", "content": []payload{{"type": "input_text", "text": text}}}}
	}
}

// fakeCodex 是测试程序自己当 codex 命令用：codex queue --thread s1 --message <话>。
func fakeCodex() int {
	c, err := net.Dial("unix", os.Getenv("FAKE_CODEX"))
	if err != nil {
		return 1
	}
	line, _ := json.Marshal(os.Args[slices.Index(os.Args, "--message")+1])
	_, _ = c.Write(append(line, '\n'))
	how, _ := bufio.NewReader(c).ReadString('\n')
	switch strings.TrimSpace(how) {
	case "refuse":
		fmt.Fprintln(os.Stderr, "no such thread")
		return 1
	case "silent":
		self, _ := os.FindProcess(os.Getpid())
		_ = self.Kill()
		select {}
	}
	return 0
}

func (r *rig) agy() {
	app := filepath.Join(r.base, ".gemini", "antigravity-cli")
	r.path = filepath.Join(app, "brain", "s1", "transcript.jsonl")
	r.env = []string{"ANTIGRAVITY_SERVER_CSRF_TOKEN=secret"}
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		r.t.Fatal(err)
	}
	server := &http.Server{ReadHeaderTimeout: time.Minute, Handler: http.HandlerFunc(func(w http.ResponseWriter, q *http.Request) {
		var body struct {
			Items []struct{ Text string } `json:"items"`
		}
		if q.Header.Get("x-antigravity-csrf-token") != "secret" || json.UnmarshalRead(q.Body, &body, json.MatchCaseInsensitiveNames(true)) != nil || len(body.Items) != 1 {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		switch r.take(body.Items[0].Text) {
		case "refuse":
			w.WriteHeader(http.StatusNotFound)
		case "silent":
			if c, _, err := w.(http.Hijacker).Hijack(); err == nil {
				_ = c.Close()
			}
		}
	})}
	go func() { _ = server.Serve(l) }()
	r.t.Cleanup(func() { _ = server.Close() })
	r.write(filepath.Join(app, "log", "cli-1.log"), fmt.Sprintf(
		"listening on random port at 1 for HTTPS\nlistening on random port at %d for HTTP\nconversation s1\n", l.Addr().(*net.TCPAddr).Port))
	r.raw = func(kind, arg string) payload {
		p := payload{"conversationId": "s1", "rootConversationId": "s1", "cwd": r.dir, "transcriptPath": r.path, "modelName": "m", "lastUserInput": "x"}
		for key, value := range map[string]payload{
			onStart:  {"hookEventName": "SessionStart"},
			onPrompt: {"hookEventName": "PreInvocation", "invocationNum": 0, "lastUserInput": arg},
			onStep:   {"hookEventName": "PreInvocation", "invocationNum": r.calls},
			onWrite:  {"hookEventName": "PreToolUse", "toolCall": payload{"id": r.call(), "name": "write_file", "args": payload{"Path": arg}}},
			onStop:   {"hookEventName": "Stop", "fullyIdle": true, "error": "", "terminationReason": "NO_TOOL_CALL"},
		}[kind] {
			p[key] = value
		}
		return p
	}
	r.line = func(text string) payload {
		return payload{"type": "USER_INPUT", "status": "DONE", "created_at": now(), "content": text}
	}
}

func (r *rig) dsh() {
	home := filepath.Join(r.base, "dshhome")
	r.path = filepath.Join(home, "sessions", "w", "s1", "session.v1.jsonl")
	r.env = []string{"DSH_HOME=" + home}
	l := r.listen("tcp", "127.0.0.1:0", func(c net.Conn) {
		var ask struct{ Token, Session, Text string }
		line, _ := bufio.NewReader(c).ReadBytes('\n')
		if json.Unmarshal(line, &ask, json.MatchCaseInsensitiveNames(true)) != nil || ask.Token != "secret" || ask.Session != "s1" {
			return
		}
		switch r.take(ask.Text) {
		case "refuse":
			_, _ = c.Write([]byte(`{"ok":false,"why":"busy"}` + "\n"))
		case "":
			_, _ = c.Write([]byte(`{"ok":true}` + "\n"))
		}
	})
	says := func(text string) []payload {
		kind := "user"
		if strings.Contains(text, "· ") {
			kind = "aigit-agent-next"
		}
		return []payload{{"content": []payload{{"type": "text", "text": text}}, "source": payload{"kind": kind}}}
	}
	r.raw = func(kind, arg string) payload {
		if arg == "startup" {
			arg = "new"
		}
		p := payload{"session": "s1", "root": "s1", "cwd": r.dir, "wake": payload{"port": l.Addr().(*net.TCPAddr).Port, "token": "secret"}}
		for key, value := range map[string]payload{
			onStart:  {"hook": "agent/created", "source": arg},
			onPrompt: {"hook": "agent/pre-step", "turn": r.turn, "step": 1, "messages": says(arg)},
			onStep:   {"hook": "tools/pre-execute", "callId": r.call(), "name": "bash", "args": payload{"command": "ls"}},
			onWrite:  {"hook": "tools/pre-execute", "callId": r.call(), "name": "write", "args": payload{"file_path": arg}},
			onStop:   {"hook": "agent/turn-stopping", "turn": r.turn, "again": false},
			onEnd:    {"hook": "session/disposed"},
		}[kind] {
			p[key] = value
		}
		return p
	}
	r.line = func(text string) payload {
		return payload{"type": "user/message", "time": time.Now().UnixMilli(), "data": payload{"content": []payload{{"type": "text", "text": text}}}}
	}
}

// said 是查到的一句话。
type said struct {
	ID, To, State, Text string
	Via, Reason         *string
	Detail              string
}

func (r *rig) say(text string, args ...string) said {
	r.t.Helper()
	var got struct{ Messages []said }
	r.ask(&got, append([]string{"say", r.to, text}, args...)...)
	if len(got.Messages) != 1 {
		r.t.Fatalf("应当收下一句：%+v", got)
	}
	return got.Messages[0]
}

func (s *scene) ask(into any, args ...string) {
	s.t.Helper()
	out, err := s.try(args...)
	if err == nil {
		err = json.Unmarshal(out, into, json.MatchCaseInsensitiveNames(true))
	}
	if err != nil {
		s.t.Fatalf("%v：%v %s", args, err, out)
	}
}

func (s *scene) try(args ...string) ([]byte, error) {
	cmd := exec.Command(s.exe, append(args, "--json")...)
	cmd.Dir, cmd.Env = s.dir, s.env
	return cmd.Output()
}

// refused 做一个该被拒绝的操作，给出错误代码。
func (s *scene) refused(args ...string) string {
	s.t.Helper()
	out, err := s.try(args...)
	var got struct{ Error string }
	if err == nil || json.Unmarshal(out, &got, json.MatchCaseInsensitiveNames(true)) != nil {
		s.t.Errorf("%v 应当被拒绝：%s", args, out)
	}
	return got.Error
}

func (s *scene) message(id string) said {
	s.t.Helper()
	var got struct{ Messages []said }
	s.ask(&got, "messages", id)
	return got.Messages[0]
}

// becomes 等一句话走到某一步。
func (s *scene) becomes(id, state, reason string) said {
	s.t.Helper()
	var m said
	s.eventually(fmt.Sprintf("%s 没有变成 %s %s", id, state, reason), func() bool {
		m = s.message(id)
		return m.State == state && (reason == "" || m.Reason != nil && *m.Reason == reason)
	})
	return m
}

func (s *scene) types() (all []string) {
	for _, e := range s.events() {
		all = append(all, e.Type)
	}
	return all
}
