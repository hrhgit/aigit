package main

import (
	"fmt"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"os"
	"path/filepath"
	"slices"
	"strings"
)

var listener = kit.PeerPlugin[kit.PeerEvent]{Name: "who", About: "记录文件写入者", Listen: `{"v":1,"match":{"type":"autoland.recorded"}}`, Handle: func(_ *kit.Peer, e *kit.PeerEvent) (any, error) {
	g, err := kit.Discover(e.Dir)
	if err != nil {
		return nil, err
	}
	return nil, refresh(g, filepath.Join(g.DataDir(), "agent", "who"))
}}

func main() {
	if len(os.Args) > 1 && slices.Contains([]string{"agent-serve", "install", "uninstall", "settings", "status"}, os.Args[1]) {
		listener.Main()
		return
	}

	app := kit.Start("aigit-who", "aigit who <文件> [--json]", "查看文件写入者和对应版本")
	defer app.Recover()
	args := app.Parse()
	if len(args) != 1 {
		app.Misused("要指定一个文件")
	}
	dir, err := app.Dir()
	if err != nil {
		app.Fail(err)
	}
	g, err := kit.Discover(dir)
	if err != nil {
		app.Fail(err)
	}
	name := args[0]
	if !filepath.IsAbs(name) {
		name = filepath.Join(dir, name)
	}
	rel, err := filepath.Rel(g.WorkTree, name)
	if err != nil || g.WorkTree == "" || !filepath.IsLocal(rel) {
		app.Fail(kit.Errorf("path", "%s 不在工作目录里", args[0]))
	}
	path := filepath.ToSlash(rel)
	root := filepath.Join(g.DataDir(), "agent", "who")
	if err := refresh(g, root); err != nil {
		app.Fail(err)
	}
	rows, err := lookup(root, path)
	if err != nil {
		app.Fail(err)
	}
	var text strings.Builder
	for _, r := range rows {
		fmt.Fprintf(&text, "%.0f %s/%s %s %s %v\n", r["at"], r["host"], r["session"], r["workdir"], r["tool"], r["after_version"])
	}
	if len(rows) == 0 {
		text.WriteString("没有写入记录")
	}
	app.Say(map[string]any{"ok": true, "path": path, "entries": rows}, strings.TrimSpace(text.String()))
}
