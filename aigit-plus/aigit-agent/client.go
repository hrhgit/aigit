package main

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime/debug"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/serve"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	// patience 是一次 hook 里连不上底座的时间加起来最多多久，过了就放行。
	patience = time.Second
)

// connect 连上底座，没在跑就启动它。最多等 wait。
func connect(home wire.Home, wait time.Duration) (*wire.Conn, error) {
	until := time.Now().Add(wait)
	started := false
	for {
		c, err := home.Dial(max(time.Until(until), 10*time.Millisecond))
		if err == nil {
			return c, nil
		}
		if !time.Now().Before(until) {
			return nil, kit.Errorf("no_service", "%s 内没能启动底座：%v", wait, err)
		}
		if busy, _ := kit.LockBusy(home.Lock()); !busy && !started {
			// 同时来几个时可能各起一个，抢不到锁的自己退出。
			if err := spawn(home); err != nil {
				return nil, err
			}
			started = true
		} else if !busy {
			// 起来过又没了，歇一下再试，别连着起。
			started = false
			time.Sleep(50 * time.Millisecond)
		}
		time.Sleep(5 * time.Millisecond)
	}
}

func spawn(home wire.Home) error {
	exe, err := kit.PluginLauncher()
	if err != nil {
		return err
	}
	// 底座不属于哪个会话，不能带着叫它起来的那个会话的变量。
	for _, pair := range os.Environ() {
		name, _, _ := strings.Cut(pair, "=")
		for _, h := range serve.Hosts {
			if h.Private(name) || name == "AIGIT_AGENT" || strings.HasPrefix(name, "AIGIT_CARD_") {
				_ = os.Unsetenv(name)
			}
		}
	}
	_, err = kit.SpawnDetached(exe, []string{"serve"}, string(home), home.Log())
	return err
}

// slowHook 接着办快路没办成的一次 hook：连不上、断了或没回音。编号不变，所以不会重复记。
// 不论出什么错都不挡 agent。
func slowHook(host string) {
	defer func() {
		if cause := recover(); cause != nil {
			kit.Log(kit.LevelError, "hook_panic", fmt.Sprintf("%v\n%s", cause, debug.Stack()))
		}
	}()
	h := wire.NewHook(host)
	cwd, err := os.Getwd()
	if h == nil || err != nil {
		kit.Log(kit.LevelError, "hook", fmt.Sprintf("办不了 %s 的 hook：%v", host, err))
		return
	}
	if !serve.Managed(cwd) {
		return
	}
	raw, err := io.ReadAll(os.Stdin)
	if err != nil {
		return
	}
	req := wire.Request{V: wire.Version, Op: "hook", ID: os.Getenv(wire.HookID), Cwd: cwd, Size: len(raw)}
	home, err := wire.FindHome()
	if err != nil {
		return
	}
	var lost time.Duration
	switch os.Getenv(wire.HookWhy) {
	case wire.WhySilent:
		// 快路已经等过一阵，直接问它还活着没有。
		h.Tries = 1
		if !home.Alive(req.ID) {
			kill(home, crash.Running(home))
		}
	case wire.WhyLost:
		h.Tries = 1
	}
	if req.ID == "" {
		req.ID = wire.NewID()
	}
	for {
		began := time.Now()
		c, err := connect(home, patience-lost)
		lost += time.Since(began)
		if err != nil {
			passed(home, req, *h, raw, err)
			return
		}
		if h.Tries > 0 {
			h.LostMS = lost.Milliseconds()
		}
		run := crash.Running(home)
		reply, why := home.Ask(c, req, *h, raw)
		if why == wire.WhySilent {
			kill(home, run)
		}
		if why == "" {
			var hook wire.HookReply
			if reply.OK && json.Unmarshal(reply.Data, &hook) == nil {
				_, err := os.Stdout.WriteString(hook.Out)
				if hook.Ack {
					home.Ack(req.ID, err == nil)
				}
			} else if !reply.OK {
				kit.LogIn(cwd, kit.LevelError, reply.Error, reply.Message)
			}
			return
		}
		h.Tries++
	}
}

// onEvent 由 aigit 启动，标准输入一行一条内核事件。有一条没交给底座就报错，内核会从头重发。
func onEvent() error {
	home, err := wire.FindHome()
	if err != nil {
		return err
	}
	cwd, err := os.Getwd()
	if err != nil {
		return err
	}
	return kit.ReceiveEvents(os.Stdin, func(e kit.Event) error {
		args, err := json.Marshal(map[string]any{"event": e})
		if err != nil {
			return err
		}
		c, reply, err := request(home, wire.Request{V: wire.Version, Op: "on-event", ID: wire.NewID(), Cwd: cwd, Args: args})
		if err != nil {
			return err
		}
		_ = c.Close()
		if !reply.OK {
			return &kit.Error{Code: reply.Error, Message: reply.Message}
		}
		return nil
	})
}

// kill 结束卡住的底座，先让它把各处停在哪写进日志。已经换了一个就不动。
func kill(home wire.Home, run *crash.Run) {
	now := crash.Running(home)
	busy, _ := kit.LockBusy(home.Lock())
	if run == nil || now == nil || now.PID != run.PID || !busy {
		return
	}
	_ = crash.SaveHung(home, run.PID)
	dump(run.PID)
	if p, err := os.FindProcess(run.PID); err == nil {
		_ = p.Kill()
	}
}

// passed 是没等到底座就放行：原文留给它以后补记，这一次记成崩溃。
func passed(home wire.Home, req wire.Request, h wire.Hook, raw []byte, cause error) {
	h.Crash = crash.Open(home).Add(crash.Crash{
		Kind: crash.Down, Error: kit.AsError(cause).Message, Dirs: []string{req.Cwd}, Detail: lastWords(home),
		Hooks: []crash.Hook{{ID: req.ID, LostMS: patience.Milliseconds(), Passed: true}},
	}).ID
	args, err := json.Marshal(h)
	if err != nil {
		return
	}
	req.Args = args
	line, err := json.Marshal(req)
	if err != nil {
		return
	}
	path := filepath.Join(home.Missed(), fmt.Sprintf("%d-%s", h.At, req.ID))
	_ = kit.WritePrivateAtomic(path, slices.Concat(line, []byte("\n"), raw))
}

// lastWords 是底座起不来时最后说的话。
func lastWords(home wire.Home) string {
	data, err := os.ReadFile(home.Log())
	if err != nil {
		return ""
	}
	return strings.ToValidUTF8(string(data[max(0, len(data)-2000):]), "")
}

// runOp 做一个操作。
func runOp(app *kit.App, home wire.Home, op *serve.Op, args map[string]any) error {
	dir, err := app.Dir()
	if err != nil {
		return err
	}
	if op.Local != nil {
		data, err := op.Local(home, dir, args)
		if err != nil {
			return err
		}
		line, err := json.Marshal(data)
		if err != nil {
			return err
		}
		return say(app, op, line)
	}
	if dir, err = filepath.Abs(dir); err != nil {
		return err
	}
	// 没有首条消息时把终端交给宿主。目录和续开资格仍由服务核对。
	prompt, _ := args["prompt"].(string)
	interactive := op.Name == "start" && prompt == "" && args["dry-run"] != true && args["unattended"] != true
	if interactive {
		if args["tags"] != nil {
			return kit.Errorf("usage", "带标签启动需要 --prompt")
		}
		args["dry-run"] = true
	}
	req := wire.Request{V: wire.Version, Op: op.Name, ID: wire.NewID(), Cwd: dir}
	if req.Args, err = json.Marshal(args); err != nil {
		return err
	}
	c, reply, err := request(home, req)
	if err != nil {
		return err
	}
	defer func() { _ = c.Close() }()
	if !reply.OK {
		return &kit.Error{Code: reply.Error, Message: reply.Message}
	}
	if interactive {
		var launch struct {
			Agent string `json:"agent"`
			Dir   string `json:"dir"`
			Plan  struct {
				Program string   `json:"program"`
				Args    []string `json:"args"`
			} `json:"plan"`
		}
		if err := kit.Decode(reply.Data, &launch); err != nil {
			return err
		}
		cmd := exec.Command(launch.Plan.Program, launch.Plan.Args...)
		cmd.Dir = launch.Dir
		cmd.Stdin, cmd.Stdout, cmd.Stderr = os.Stdin, os.Stdout, os.Stderr
		if starter, ok := serve.Hosts[launch.Agent].(host.Starter); ok {
			starter.Prepare(cmd)
		}
		kit.RemoveEnv(cmd, "AIGIT_AGENT")
		return cmd.Run()
	}
	if op.Name != "listen" {
		return say(app, op, reply.Data)
	}
	for {
		line, err := c.Line()
		if err != nil {
			return kit.Errorf("lost", "和底座的连接断了")
		}
		kit.Line(strings.TrimSpace(string(line)))
	}
}

// request 问一次。底座中途没了就用同一个编号再问，已经办过的它认得出来。
func request(home wire.Home, req wire.Request) (c *wire.Conn, reply wire.Reply, err error) {
	for range 3 {
		if c, err = connect(home, 5*time.Second); err != nil {
			return nil, reply, err
		}
		if err = c.Send(req, nil); err == nil {
			err = c.Receive(&reply)
		}
		if err == nil {
			return c, reply, nil
		}
		_ = c.Close()
	}
	return nil, reply, kit.Errorf("lost", "底座没答完就断了：%v", err)
}

func say(app *kit.App, op *serve.Op, data jsontext.Value) error {
	if !app.JSON && op.Text != nil {
		kit.Line(op.Text(data))
		return nil
	}
	var fields map[string]jsontext.Value
	if err := json.Unmarshal(data, &fields); err != nil {
		return err
	}
	fields["ok"] = jsontext.Value("true")
	if app.JSON {
		app.Say(fields, "")
		return nil
	}
	pretty, err := json.Marshal(fields, json.Deterministic(true), jsontext.WithIndent("  "))
	kit.Line(string(pretty))
	return err
}
