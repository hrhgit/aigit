package kit

import (
	"encoding/json/jsontext"
	"io"
	"os"
	"slices"
	"strings"
)

// PeerEvent 是长开插件共用的事件字段。插件嵌入它，再声明自己还要读的字段。
type PeerEvent struct {
	V        int            `json:"v"`
	ID       string         `json:"id"`
	Seq      uint64         `json:"seq"`
	Type     string         `json:"type"`
	Session  string         `json:"session"`
	Actor    *string        `json:"actor" kit:"nullable"`
	Worker   string         `json:"worker,omitzero" kit:"default"`
	Dir      string         `json:"dir"`
	Repo     string         `json:"repo"`
	Late     bool           `json:"late" kit:"default"`
	Inferred bool           `json:"inferred" kit:"default"`
	Data     jsontext.Value `json:"data" kit:"nullable"`
}

func (e PeerEvent) checkPeer(repo string) error {
	if e.V != 1 || e.Seq == 0 || e.Repo != repo {
		return Errorf("protocol", "事件的版本、编号或仓库不对")
	}
	return nil
}

// PeerPlugin 管长开插件的命令和登记。事件类型 E 嵌入 PeerEvent，
// Handle 自己决定怎样处理迟到和推断的事件。提供 Status 时也登记状态查询。
type PeerPlugin[E interface{ checkPeer(string) error }] struct {
	Name      string
	About     string
	Listen    string // aigit-agent.on.<名字> 的 JSON
	Handle    func(*Peer, *E) (any, error)
	Status    func(*App, *Git) error
	BeforeRun func(*App, io.Reader) error // 同时订阅命令排队、开始和结束

}

func (plugin PeerPlugin[E]) Main() {
	commands := []string{"install", "uninstall", "status", "settings"}
	if plugin.BeforeRun != nil {
		commands = append(commands, "before-run")
	}
	commands = append(commands, "agent-serve")
	usage := "aigit " + plugin.Name + " <" + strings.Join(commands, "|") + ">"
	app := Start("aigit-"+plugin.Name, usage, plugin.About)
	defer app.Recover()
	args := app.Parse()
	if len(args) != 1 {
		app.Misused("需要一个子命令")
	}
	cmd := args[0]
	if !slices.Contains(commands, cmd) {
		app.Misused("没有这个命令 %s", cmd)
	}
	if cmd == "before-run" {
		if err := plugin.BeforeRun(app, os.Stdin); err != nil {
			app.Fail(err)
		}
		return
	}
	if cmd == "settings" {
		app.SaySettings(Enabled(plugin.Name, true, plugin.About))
		return
	}
	if cmd == "agent-serve" {
		if err := plugin.Serve(os.Stdin, os.Stdout); err != nil {
			app.Fail(err)
		}
		return
	}
	dir, err := app.Dir()
	if err != nil {
		app.Fail(err)
	}
	g, err := Discover(dir)
	if err != nil {
		app.Fail(err)
	}
	if cmd == "status" {
		if plugin.Status == nil {
			r, err := plugin.Registration(g)
			if err != nil {
				app.Fail(err)
			}
			app.Say(map[string]any{"ok": true, "installed": r.Complete, "registration": r}, plugin.About)
			return
		}
		if err := plugin.Status(app, g); err != nil {
			app.Fail(err)
		}
		return
	}
	install := cmd == "install"
	if err := plugin.register(g, install); err != nil {
		app.Fail(err)
	}
	app.Say(map[string]any{"ok": true, "installed": install}, plugin.Name+" "+cmd)
}

func (plugin PeerPlugin[E]) register(g *Git, install bool) error {
	if plugin.Status != nil {
		if _, err := g.SetPoints(plugin.Name, []Point{Status}, install); err != nil {
			return err
		}
	}
	if plugin.BeforeRun != nil {
		key := "aigit-run.before." + plugin.Name
		if install {
			if err := g.SetConfig(key, "v1"); err != nil {
				return err
			}
		} else if _, err := g.UnsetLocalConfig(key); err != nil {
			return err
		}
	}
	onKey := "aigit-agent.on." + plugin.Name
	runKey := "aigit-agent.run." + plugin.Name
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
	return g.SetConfig(onKey, plugin.Listen)
}

// Serve 一次读出公共字段和插件要的字段。单条事件出错由 ServePeer 按编号回报。
func (plugin PeerPlugin[E]) Serve(in io.Reader, out io.Writer) error {
	return ServePeer(in, out, func(p *Peer, ask Ask) (any, error) {
		var e E
		if err := Decode(ask.Event, &e); err != nil {
			return nil, err
		}
		if err := e.checkPeer(p.Repo); err != nil {
			return nil, err
		}
		return plugin.Handle(p, &e)
	})
}

func (plugin PeerPlugin[E]) Registration(g *Git) (Registration, error) {
	var points []Point
	if plugin.Status != nil {
		points = []Point{Status}
	}
	configs := []ConfigEntry{{Key: "aigit-agent.on." + plugin.Name, Value: plugin.Listen}, {Key: "aigit-agent.run." + plugin.Name, Value: "serve"}}
	if plugin.BeforeRun != nil {
		configs = append(configs, ConfigEntry{Key: "aigit-run.before." + plugin.Name, Value: "v1"})
	}
	return g.CheckPoints(plugin.Name, points, "aigit "+plugin.Name+" install", configs...)
}
