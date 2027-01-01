// aigit-notice 只回答等得到结果的事件。写之前取证，写完才附话。
package main

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"path/filepath"
	"slices"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	onKey  = "aigit-agent.on.notice"
	runKey = "aigit-agent.run.notice"
	listen = `{"v":1,"match":{"type":["session.start","turn.start","tool.start","tool.end","turn.step","turn.end","actor.end"]},"answer":true,"want":["output"]}`
)

func main() {
	app := kit.Start("aigit-notice", "aigit notice <install|uninstall|agent-serve>", "把核对过的事实附在这次操作的结果里")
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
	case "install", "uninstall":
		dir, err := app.Dir()
		if err != nil {
			app.Fail(err)
		}
		g, err := kit.Discover(dir)
		if err != nil {
			app.Fail(err)
		}
		install := args[0] == "install"
		if err := register(g, install); err != nil {
			app.Fail(err)
		}
		app.Say(fields{"ok": true, "installed": install}, "notice "+args[0])
	default:
		app.Misused("没有这个命令 %s", args[0])
	}
}
func register(g *kit.Git, install bool) error {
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

type fields = map[string]any
type envelope struct {
	Hello *struct {
		V    int    `json:"v"`
		Repo string `json:"repo"`
	} `json:"hello"`
	N      uint64 `json:"n" kit:"default"`
	Answer bool   `json:"answer" kit:"default"`
	Event  *event `json:"event"`
}
type event struct {
	V        int            `json:"v"`
	ID       string         `json:"id"`
	At       int64          `json:"at"`
	Seq      uint64         `json:"seq"`
	Type     string         `json:"type"`
	Session  string         `json:"session"`
	Actor    *string        `json:"actor" kit:"nullable"`
	Dir      string         `json:"dir"`
	Repo     string         `json:"repo"`
	Cwd      string         `json:"cwd"`
	Can      []string       `json:"can"`
	Late     bool           `json:"late" kit:"default"`
	Inferred bool           `json:"inferred" kit:"default"`
	Data     jsontext.Value `json:"data" kit:"nullable"`
	With     *struct {
		Output *string `json:"output"`
	} `json:"with"`
}
type tool struct {
	Call       *string   `json:"call" kit:"nullable"`
	Command    *string   `json:"command" kit:"nullable"`
	Kind       []string  `json:"kind"`
	Reads      []read    `json:"reads"`
	Writes     *[]string `json:"writes" kit:"nullable"`
	OK         *bool     `json:"ok"`
	Background *bool     `json:"background"`
}
type read struct {
	Path   string `json:"path"`
	From   int    `json:"from" kit:"default"`
	To     int    `json:"to" kit:"default"`
	Search bool   `json:"search" kit:"default"`
}

func (e *event) has(can string) bool { return slices.Contains(e.Can, can) }
func serve(in io.Reader, out io.Writer) error {
	reader := bufio.NewReader(in)
	var repo string
	for {
		line, err := reader.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
		var msg envelope
		if err = kit.Decode(line, &msg); err != nil {
			return err
		}
		if h := msg.Hello; h != nil {
			if h.V != 1 || !filepath.IsAbs(h.Repo) {
				return kit.Errorf("protocol", "需要 v1 和仓库路径")
			}
			repo = h.Repo
			continue
		}
		e := msg.Event
		if e == nil || e.V != 1 || e.Seq == 0 || e.ID == "" || repo == "" || e.Repo != repo || msg.N == 0 {
			return kit.Errorf("protocol", "事件的版本、编号或仓库不对")
		}
		response := fields{"n": msg.N}
		if !e.Late && !e.Inferred {
			reply, err := handle(e)
			if err != nil {
				response["error"] = err.Error()
			} else if msg.Answer && reply != nil {
				response["reply"] = reply
			}
		}
		data, err := json.Marshal(response)
		if err != nil {
			return err
		}
		if _, err = out.Write(append(data, '\n')); err != nil {
			return err
		}
	}
}
