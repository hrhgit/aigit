// aigit-site 只读裸 Git 仓库，显示各台机器的工作记录。
package main

import (
	"cmp"
	"fmt"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
)

const defaultListen = "127.0.0.1:7172"

func main() {
	signal.Ignore(syscall.SIGPIPE)
	app := kit.Start("aigit-site", "aigit-site [OPTIONS] <COMMAND>", "只读裸 Git 仓库，显示各台机器的工作记录")
	defer app.Recover()

	cmdName := cmp.Or(kit.HelpCommand(), kit.FirstCommand())
	var listen *string
	if cmdName == "serve" {
		listen = app.Flags.String("listen", defaultListen, "监听的回环`地址`")
	}
	app.UsageTail = "[OPTIONS] <REPOSITORY>"
	cmd, args := app.RequireCommand(
		map[string]string{
			"serve": "在本机前台提供工作记录页",
			"work":  "整理一次工作记录",
		},
		[]string{"serve", "work"},
	)
	if len(args) == 0 {
		app.UsageError("the following required arguments were not provided:\n  <REPOSITORY>", "aigit-site "+cmd+app.OptionsUsed(cmd)+" <REPOSITORY>")
	}
	if len(args) > 1 {
		app.Unexpected(cmd, args[1], "<REPOSITORY>")
	}
	listenRaw := defaultListen
	if listen != nil {
		listenRaw = *listen
	}
	if err := dispatch(app, cmd, args[0], listenRaw); err != nil {
		app.Fail(err)
	}
}

func dispatch(app *kit.App, cmd, repository, listenRaw string) error {
	start, err := app.Dir()
	if err != nil {
		return err
	}
	repoPath := repository
	if !filepath.IsAbs(repoPath) {
		repoPath = filepath.Join(start, repoPath)
	}
	repoPath, err = filepath.Abs(repoPath)
	if err != nil {
		return kit.Errorf("io", "%v", err)
	}

	if cmd == "serve" {
		addr, err := parseListenAddr(listenRaw)
		if err != nil {
			return err
		}
		// 裸仓库没有中心，服务出的错记在仓库自己下面。
		kit.LogBare(repoPath)
		s, err := openSite(repoPath)
		if err != nil {
			return err
		}
		return serveSite(s, addr, app.JSON)
	}

	s, err := openSite(repoPath)
	if err != nil {
		return err
	}
	view, err := s.work()
	if err != nil {
		return err
	}
	if app.JSON {
		kit.Line(webkit.Encode(view))
	} else {
		kit.Line(summary(view))
	}
	return nil
}

func summary(view webkit.Object) string {
	var lines []string
	machines := webkit.Rows(view["machines"])
	sessions := webkit.Rows(view["sessions"])
	for _, machine := range machines {
		id := machine["machine"]
		name, ok := machine["name"].(string)
		if !ok {
			name = webkit.Str(id)
		}
		lines = append(lines, name)
		for _, session := range sessions {
			if session["machine"] != id {
				continue
			}
			title, ok := session["title"].(string)
			if !ok {
				title = webkit.Str(session["session"])
			}
			turns := len(webkit.Rows(session["turns"]))
			changes := len(webkit.Rows(session["changes"]))
			lines = append(lines, fmt.Sprintf("  %s  %d 次请求，%d 个改动", title, turns, changes))
		}
	}
	for _, errRow := range webkit.Rows(view["errors"]) {
		lines = append(lines, fmt.Sprintf("%s：%s", webkit.Encode(errRow["machine"]), webkit.Encode(errRow["message"])))
	}
	if len(lines) == 0 {
		return "还没有工作记录"
	}
	return strings.Join(lines, "\n")
}
