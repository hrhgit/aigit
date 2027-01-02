// aigit-autoland 根据新底座的事件决定何时记版本、占目录和申请落地。
package main

import (
	"encoding/json/jsontext"
	"io"
	"os"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	onKey  = "aigit-agent.on.autoland"
	runKey = "aigit-agent.run.autoland"
	listen = `{"v":1,"match":{"type":["tool.start","tool.end","task.*","actor.*","turn.start","turn.end","session.end",` +
		`"timer.fired","aigit.landed","aigit.noop","aigit.rejected","aigit.canceled","aigit.reverted"]},"answer":true}`
)

func main() {
	app := kit.Start("aigit-autoland", "aigit autoland <install|uninstall|status|agent-serve>", "按工具、后台任务和回合进度记版本、占目录和落地")
	defer app.Recover()
	args := app.Parse()
	if len(args) != 1 {
		app.Misused("需要一个子命令")
	}
	switch args[0] {
	case "agent-serve":
		if err := serve(os.Stdin, os.Stdout); err != nil {
			app.Fail(err)
		}
	case "install", "uninstall", "status":
		dir, err := app.Dir()
		if err != nil {
			app.Fail(err)
		}
		git, err := kit.Discover(dir)
		if err != nil {
			app.Fail(err)
		}
		if args[0] == "status" {
			if err := showAlarms(app, git); err != nil {
				app.Fail(err)
			}
			return
		}
		if err := register(git, args[0] == "install"); err != nil {
			app.Fail(err)
		}
		app.Say(map[string]any{"ok": true, "installed": args[0] == "install"}, "autoland "+args[0])
	default:
		app.Misused("没有这个命令 %s", args[0])
	}
}

func register(g *kit.Git, install bool) error {
	if _, err := g.SetPoints("autoland", []kit.Point{kit.Status}, install); err != nil {
		return err
	}
	if !install {
		if _, err := g.UnsetLocalConfig(onKey); err != nil {
			return err
		}
		_, err := g.UnsetLocalConfig(runKey)
		return err
	}
	if err := g.SetConfig(runKey, "serve"); err != nil {
		return err
	}
	return g.SetConfig(onKey, listen)
}

type event struct {
	V        int            `json:"v"`
	Seq      uint64         `json:"seq"`
	ID       string         `json:"id"`
	Type     string         `json:"type"`
	Session  string         `json:"session"`
	Actor    *string        `json:"actor" kit:"nullable"`
	Dir      string         `json:"dir"`
	Repo     string         `json:"repo"`
	Late     bool           `json:"late" kit:"default"`
	Inferred bool           `json:"inferred" kit:"default"`
	Cause    *string        `json:"cause"`
	Data     jsontext.Value `json:"data" kit:"nullable"`
}

// 有回答能力的事件在宿主返回前处理。底座按顺序补发只听的事件，
// 当前连接丢失时重问，事件 id 不变。要说的话都经 say 送，所以从不直接回答。
func serve(in io.Reader, out io.Writer) error {
	return kit.ServePeer(in, out, func(p *kit.Peer, ask kit.Ask) (any, error) {
		var e event
		if err := kit.Decode(ask.Event, &e); err != nil {
			return nil, err
		}
		if e.V != 1 || e.Seq == 0 || e.Repo != p.Repo {
			return nil, kit.Errorf("protocol", "事件的版本、编号或仓库不对")
		}
		if e.Late {
			return nil, nil
		}
		return nil, handle(p, e)
	})
}
