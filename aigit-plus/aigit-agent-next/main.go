// aigit-agent-next 是新的 agent 底座：把各家宿主的动静翻成同一套事件，再把插件的回答翻回去。
// 设计见 docs/plan-agent。换过去以后改名为 aigit-agent。
package main

import (
	"encoding/json/v2"
	"os"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/serve"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const name = "aigit-agent-next"

func main() {
	if len(os.Args) == 3 && os.Args[1] == "_read-session" {
		serve.ReadSession(os.Args[2])
		return
	}
	app := kit.Start(name, name+" <操作> [选项]", about())
	defer app.Recover()
	// 小的 hook 程序没办成的，由这里接着办。
	if len(os.Args) == 3 && os.Args[1] == "hook" {
		slowHook(os.Args[2])
		return
	}
	if len(os.Args) == 2 && os.Args[1] == "on-event" {
		if err := onEvent(); err != nil {
			app.Fail(err)
		}
		return
	}
	var op *serve.Op
	for _, arg := range os.Args[1:] {
		if op = serve.Find(arg); op != nil {
			break
		}
	}
	args := map[string]any{}
	if op != nil {
		params(app, op)
	}
	check, idle := false, 30*time.Minute
	if op == nil {
		app.Flags.BoolVar(&check, "check", check, "只读一遍现有数据，不启动")
		app.Flags.DurationVar(&idle, "idle", idle, "闲多久后退出")
		for _, hidden := range []string{"check", "idle"} {
			_ = app.Flags.MarkHidden(hidden)
		}
	}
	rest := app.Parse()
	home, err := wire.FindHome()
	if err != nil {
		app.Fail(err)
	}
	switch {
	case len(rest) == 0:
		app.Misused("要写明做什么")
	case rest[0] == "serve" && check:
		err = serve.Check(home)
	case rest[0] == "serve":
		err = serve.Run(home, idle)
	case op == nil || rest[0] != op.Name:
		app.Misused("没有操作 %s", rest[0])
	default:
		if err = collect(app, op, rest[1:], args); err == nil {
			err = runOp(app, home, op, args)
		}
	}
	if err != nil {
		app.Fail(err, "usage", "not_found", "no_repo", "differs", "when", "match", "unsupported", "no_session", "session_ended", "no_actor", "rule")
	}
}

func about() string {
	var b strings.Builder
	b.WriteString("agent 底座：统一各家宿主的事件和回答\n\n操作：\n")
	for _, op := range serve.Ops {
		b.WriteString("  " + op.Name + strings.Repeat(" ", 14-len(op.Name)) + op.About + "\n")
	}
	return strings.TrimSpace(b.String())
}

// params 按操作表登记命令行选项。
func params(app *kit.App, op *serve.Op) {
	for _, p := range op.Params {
		switch p.Type {
		case "bool":
			app.Flags.Bool(p.Name, false, p.About)
		case "list":
		default:
			app.Flags.String(p.Name, "", p.About)
		}
	}
}

func collect(app *kit.App, op *serve.Op, rest []string, args map[string]any) error {
	if (op.Name == "recent" || op.Name == "stop-reason") && len(rest) == 2 {
		rest = []string{rest[0] + "/" + rest[1]}
	}
	for _, p := range op.Params {
		if p.Type == "list" {
			args[p.Name], rest = rest, nil
			continue
		}
		flag := app.Flags.Lookup(p.Name)
		text := flag.Value.String()
		if !flag.Changed && slices.Contains(op.Args, p.Name) && len(rest) > 0 {
			text, rest = rest[0], rest[1:]
		} else if !flag.Changed {
			continue
		}
		switch p.Type {
		case "bool":
			args[p.Name] = text == "true"
		case "int":
			n, err := strconv.ParseInt(text, 10, 64)
			if err != nil {
				return kit.Errorf("usage", "%s 要写数字", p.Name)
			}
			args[p.Name] = n
		case "json":
			var value any
			if err := json.Unmarshal([]byte(text), &value); err != nil {
				return kit.Errorf("usage", "%s 不是 JSON：%v", p.Name, err)
			}
			args[p.Name] = value
		case "any":
			if args[p.Name] = any(text); strings.HasPrefix(text, "{") || strings.HasPrefix(text, "[") {
				var value any
				if err := json.Unmarshal([]byte(text), &value); err != nil {
					return kit.Errorf("usage", "%s 不是 JSON：%v", p.Name, err)
				}
				args[p.Name] = value
			}
		default:
			args[p.Name] = text
		}
	}
	if len(rest) > 0 {
		return kit.Errorf("usage", "多了 %s", rest[0])
	}
	return nil
}
