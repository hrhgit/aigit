// aigit-versions 从本机中心取快照、导入已收下的版本，远端操作由 aigit-multi 完成。
package main

import (
	"fmt"
	"io"
	"maps"
	"os"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

const drafts = "aigit-multi.drafts"

func main() {
	app := kit.Start("aigit-versions", "aigit versions <命令>", "共享各台机器正在做的版本，交给本机中心发现冲突")
	defer app.Recover()
	first := kit.FirstCommand()
	if first == "help" {
		first = kit.HelpCommand()
	}
	app.StreamCommand = first == "multi-facts"
	var dry bool
	switch first {
	case "install", "uninstall":
		app.Flags.BoolVarP(&dry, "dry-run", "n", false, "预览")
	case "join":
		app.UsageTail = "[OPTIONS] <改动号>"
	}
	cmd, args := app.RequireCommand(map[string]string{
		"join":        "在当前工作目录接续本机已收到的外机草稿",
		"install":     "启用草稿收发",
		"uninstall":   "停用草稿收发",
		"settings":    "列出可以设置的项",
		"multi-facts": "草稿收发",
	}, []string{"join", "install", "uninstall", "settings", "multi-facts"}, "multi-facts")
	if cmd == "join" {
		if len(args) == 0 {
			app.Required(cmd, []string{"<改动号>"}, []string{strings.TrimSpace(app.OptionsUsed(cmd) + " <改动号>")})
		}
		if len(args) > 1 {
			app.Unexpected(cmd, args[1], "<改动号>")
		}
	} else if len(args) > 0 {
		app.Unexpected(cmd, args[0], "")
	}
	if err := dispatch(app, cmd, args, dry); err != nil {
		app.Fail(err)
	}
}

func dispatch(app *kit.App, cmd string, args []string, dry bool) error {
	if cmd == "settings" {
		app.SaySettings(kit.Setting{
			Key: drafts, Scope: "repo", Type: "switch", Group: "共享", Title: "还没落地的改动",
			Default: new("true"), On: new("v1:versions"), Off: new("off"),
		})
		return nil
	}
	dir, err := app.Dir()
	if err != nil {
		return err
	}
	g, err := kit.DiscoverWorktree(dir)
	if err != nil {
		return err
	}
	switch cmd {
	case "join":
		result, err := join(g, args[0])
		if err != nil {
			return err
		}
		app.Say(result, fmt.Sprintf("已接续 %s 的版本 %s，本机版本 %s", result.Source.Change, result.Source.Version, result.Version))
	case "multi-facts":
		raw, err := io.ReadAll(os.Stdin)
		if err != nil {
			return err
		}
		result, err := exchange(g, raw)
		if err != nil {
			return err
		}
		app.JSON = true
		app.Say(result, "")
	default:
		return install(app, g, dir, cmd == "install", dry)
	}
	return nil
}

func install(app *kit.App, g *kit.Git, dir string, enable, dry bool) error {
	current, err := g.Config(drafts)
	if err != nil {
		return err
	}
	wanted, action := "off", "停用"
	if enable {
		enabled, err := g.ConfigBool("aigit-multi.versions", true)
		if err != nil {
			return err
		}
		if !enabled {
			return kit.Errorf("config", "当前仓库只共用主干，请先在专用远端启用现状单")
		}
		wanted, action = "v1:versions", "启用"
	}
	if current == nil {
		current = new("v1:versions")
	}
	changed := *current != wanted
	if changed && !dry {
		managed, err := g.Turn(dir, drafts, enable)
		if err != nil {
			return err
		}
		if !managed {
			if err = g.SetConfig(drafts, wanted); err != nil {
				return err
			}
		}
	}
	when := "已"
	if dry {
		when = "将"
	}
	app.Say(map[string]any{"ok": true, "changed": changed, "enabled": enable, "dry_run": dry}, "aigit-versions："+when+action+"草稿同步，下一轮生效")
	return nil
}

type request struct {
	Protocol uint32 `json:"protocol"`
	Op       string `json:"op"`
	Machine  string `json:"machine"`
	Main     string `json:"main"`
}

type receiveInput struct {
	Remote  string            `json:"remote"`
	Sources map[string]string `json:"sources"`
	Targets [][2]string       `json:"targets"`
}

func exchange(g *kit.Git, raw []byte) (map[string]any, error) {
	var req request
	if err := kit.Decode(raw, &req); err != nil {
		return nil, err
	}
	var q multi.LandedQuery
	var peers receiveInput
	switch req.Op {
	case "offer":
		if err := kit.Decode(raw, &q); err != nil {
			return nil, err
		}
	case "receive":
		if err := kit.Decode(raw, &peers); err != nil {
			return nil, err
		}
	default:
		return nil, kit.Errorf("json", "unknown variant `%s`, expected `offer` or `receive`", req.Op)
	}
	if req.Protocol != 1 {
		return nil, kit.Errorf("protocol", "版本收发需要 multi-facts v1")
	}
	center := &kit.Stream{Dir: g.CommonDir}
	defer center.Close()
	open, err := multi.OpenChanges(center)
	if err != nil {
		return nil, err
	}
	var result any
	if req.Op == "offer" {
		result, err = offer(g, center, open, req, q)
	} else {
		result, err = receive(g, center, open, req, peers)
	}
	if err != nil {
		return nil, err
	}
	return map[string]any{"ok": true, "protocol": 1, "op": req.Op, "result": result}, nil
}

func openEntries(open map[string]multi.Change, machine string) map[string]multi.ChangeEntry {
	entries := map[string]multi.ChangeEntry{}
	for id, c := range open {
		if c.Dir.Owner(machine) != machine || c.Latest == nil {
			continue
		}
		if c.Dir != nil && c.Dir.Attached != nil && !*c.Dir.Attached {
			continue
		}
		entries[id] = c.Entry()
	}
	return entries
}

func offer(g *kit.Git, center *kit.Stream, open map[string]multi.Change, req request, q multi.LandedQuery) (*multi.Offer, error) {
	landed, err := q.Landed(g, center, req.Machine, req.Main)
	if err != nil {
		return nil, err
	}
	refs, err := g.ListRefs(multi.DraftPins)
	if err != nil {
		return nil, err
	}
	return &multi.Offer{Changes: openEntries(open, req.Machine), Landed: landed, Pins: slices.Compact(slices.Sorted(maps.Values(refs)))}, nil
}
