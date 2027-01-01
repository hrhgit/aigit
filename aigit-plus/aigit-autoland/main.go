// aigit-autoland 根据新底座的事件决定何时记版本、占目录和申请落地。
package main

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"path/filepath"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	onKey  = "aigit-agent.on.autoland"
	runKey = "aigit-agent.run.autoland"
	listen = `{"v":1,"match":{"type":["tool.start","tool.end","task.*","actor.*","turn.end","session.end"]},"answer":true}`
)

func main() {
	app := kit.Start("aigit-autoland", "aigit autoland <install|uninstall|agent-serve>", "按工具、后台任务和回合进度记版本、占目录和落地")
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
		git, err := kit.Discover(dir)
		if err != nil {
			app.Fail(err)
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

type envelope struct {
	Hello *struct {
		V    int    `json:"v"`
		Repo string `json:"repo"`
	} `json:"hello"`
	N       uint64         `json:"n" kit:"default"`
	Event   jsontext.Value `json:"event"`
	Answer  bool           `json:"answer" kit:"default"`
	ID      string         `json:"id" kit:"default"`
	OK      *bool          `json:"ok"`
	Message string         `json:"message" kit:"default"`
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
	Data     jsontext.Value `json:"data" kit:"nullable"`
}

func send(out io.Writer, value any) error {
	data, err := json.Marshal(value)
	if err != nil {
		return err
	}
	_, err = out.Write(append(data, '\n'))
	return err
}

// 有回答能力的事件在宿主返回前处理。底座按顺序补发只听的事件，
// 当前连接丢失时，重问的编号 n 会变，事件 id 不变。
func serve(in io.Reader, out io.Writer) error {
	reader := bufio.NewReader(in)
	var repo string
	saying := map[string]uint64{}
	for {
		line, err := reader.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
		var msg envelope
		if err := kit.Decode(line, &msg); err != nil {
			return err
		}
		if h := msg.Hello; h != nil {
			if h.V != 1 || !filepath.IsAbs(h.Repo) {
				return kit.Errorf("protocol", "长开插件需要 v1 和仓库路径")
			}
			repo = h.Repo
			continue
		}
		if msg.ID != "" {
			answer := map[string]any{"n": saying[msg.ID]}
			if !kit.Says(msg.OK) {
				answer["error"] = "交出冲突失败：" + msg.Message
			}
			if err := send(out, answer); err != nil {
				return err
			}
			delete(saying, msg.ID)
			continue
		}
		var e event
		if err := kit.Decode(msg.Event, &e); err != nil {
			return err
		}
		if e.V != 1 || e.Seq == 0 || repo == "" || e.Repo != repo || msg.N == 0 {
			return kit.Errorf("protocol", "事件的版本、编号或仓库不对")
		}
		answer := map[string]any{"n": msg.N}
		if !e.Late {
			notice, err := handle(e)
			switch {
			case err != nil:
				answer["error"] = err.Error()
			case notice == nil:
			case e.Type == "turn.end" && msg.Answer && e.Session == notice.To:
				answer["reply"] = map[string]string{"continue": notice.Text}
			default:
				saying[e.ID] = msg.N
				answer = map[string]any{"op": "say", "id": e.ID, "cwd": e.Dir, "args": notice}
			}
		}
		if err := send(out, answer); err != nil {
			return err
		}
	}
}
