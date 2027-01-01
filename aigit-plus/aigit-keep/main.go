package main

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const turnKey = "aigit-agent.turnEnd.keep"

func main() {
	if len(os.Args) > 1 && os.Args[1] == "pre-push" {
		if err := prePush(os.Args[2:]); err != nil {
			fmt.Fprintln(os.Stderr, "aigit keep:", err)
			os.Exit(1)
		}
		return
	}
	app := kit.Start("aigit-keep", "aigit keep <命令> [目录] [版本]", "给本机目录单独保存历史")
	defer app.Recover()
	remote := app.Flags.String("sync", "", "声明时打开同步，指定专用私有裸库")
	cmd, args := app.Command(map[string]string{
		"add":            "声明目录并安装忽略与推送检查",
		"save":           "保存本机变化，可指定目录",
		"log":            "列出目录版本",
		"resolve":        "用当前目录解决冲突，指定对方版本",
		"restore":        "把旧版恢复为新的一版",
		"status":         "查看声明和登记",
		"install":        "登记轮末保存",
		"uninstall":      "停止轮末保存，保留历史和推送检查",
		"settings":       "列出设置",
		"agent-turn-end": "",
	}, "agent-turn-end")
	if cmd == "settings" {
		app.SaySettings()
		return
	}
	dir, err := app.Dir()
	if err != nil {
		app.Fail(err)
	}
	g, err := kit.DiscoverWorktree(dir)
	if err != nil {
		app.Fail(err)
	}
	if app.Flags.Changed("sync") && (cmd != "add" || *remote == "") {
		app.Fail(kit.Errorf("usage", "--sync 只用于声明，须指定私有裸库"))
	}
	result, text, err := execute(g, cmd, args, *remote)
	if err != nil {
		app.Fail(err)
	}
	app.Say(result, text)
}

type turn struct {
	Protocol int    `json:"protocol"`
	Agent    string `json:"agent"`
	Session  string `json:"session"`
	Dir      string `json:"dir"`
	At       int64  `json:"at"`
}

func execute(g *kit.Git, cmd string, args []string, remote string) (map[string]any, string, error) {
	result := map[string]any{"ok": true}
	if cmd == "agent-turn-end" {
		data, err := io.ReadAll(os.Stdin)
		if err != nil {
			return nil, "", err
		}
		var event turn
		if err := kit.Decode(data, &event); err != nil {
			return nil, "", err
		}
		if event.Protocol != 1 || event.Dir != g.WorkTree {
			return nil, "", kit.Errorf("protocol", "轮末请求与当前目录不符")
		}
		result["protocol"] = 1
	}
	if cmd == "agent-turn-end" || (cmd == "save" && len(args) == 0) {
		dirs, err := g.KeepDirs()
		if err != nil || len(dirs) == 0 {
			return result, "", err
		}
	}
	if cmd != "status" {
		lock, err := kit.Lock(filepath.Join(g.DataDir(), "keep", "lock"))
		if err != nil {
			return nil, "", err
		}
		defer lock.Unlock()
	}
	dirs, err := g.KeepDirs()
	if err != nil {
		return nil, "", err
	}
	if cmd == "status" || cmd == "install" || cmd == "uninstall" {
		return registration(g, dirs, cmd)
	}
	if (cmd == "restore" || cmd == "resolve") && len(args) != 2 || cmd == "save" && len(args) > 1 ||
		(cmd == "add" || cmd == "log") && len(args) != 1 || cmd == "" {
		return nil, "", kit.Errorf("usage", "请运行 aigit keep --help 查看参数")
	}
	if len(args) > 0 {
		dir, err := kit.KeepDir(args[0])
		if err != nil {
			return nil, "", err
		}
		if cmd == "add" {
			if err := declare(g, dirs, dir, remote); err != nil {
				return nil, "", err
			}
			result["dir"] = dir
			return result, "已声明 " + dir, nil
		}
		if !slices.Contains(dirs, dir) {
			return nil, "", kit.Errorf("config", "该目录尚未声明")
		}
		dirs = []string{dir}
	}
	if cmd == "log" || cmd == "restore" || cmd == "resolve" {
		repo, err := openHistory(g, dirs[0])
		if err != nil {
			return nil, "", err
		}
		if cmd == "log" {
			versions, err := repo.versions()
			result["versions"] = versions
			return result, strings.Join(versions, "\n"), err
		}
		if cmd == "resolve" {
			if err := repo.resolve(args[1]); err != nil {
				return nil, "", err
			}
			return result, "已保存选择并同步", nil
		}
		if err := repo.restore(args[1]); err != nil {
			return nil, "", err
		}
		return result, "已恢复并保存", nil
	}
	saved := 0
	conflicts := []conflict{}
	for _, dir := range dirs {
		repo, err := openHistory(g, dir)
		if err != nil {
			return nil, "", err
		}
		if repo.root != g.WorkTree && len(args) == 0 {
			continue
		}
		changed, err := repo.save()
		if err != nil {
			return nil, "", err
		}
		if changed {
			saved++
		}
		pending, err := repo.sync()
		if err != nil {
			return nil, "", err
		}
		if pending != nil {
			conflicts = append(conflicts, *pending)
		}
	}
	result["saved"] = saved
	result["conflicts"] = conflicts
	message := conflictMessage(conflicts)
	if cmd == "agent-turn-end" {
		if message != "" {
			result["text"] = message
		}
		return result, message, nil
	}
	return result, fmt.Sprintf("保存了 %d 个目录", saved) + message, nil
}

func registration(g *kit.Git, dirs []string, cmd string) (map[string]any, string, error) {
	value, err := g.Config(turnKey)
	if err != nil {
		return nil, "", err
	}
	registered := value != nil && *value == "v1"
	changed := false
	if cmd == "install" && len(dirs) > 0 && !registered {
		if err := g.SetConfig(turnKey, "v1"); err != nil {
			return nil, "", err
		}
		registered, changed = true, true
	}
	if cmd == "uninstall" && registered {
		changed, err = g.UnsetLocalConfig(turnKey)
		if err != nil {
			return nil, "", err
		}
		registered = false
	}
	installed := cmd != "uninstall" && (registered || len(dirs) == 0)
	result := map[string]any{"ok": true, "installed": installed, "changed": changed, "dirs": dirs, "automatic": registered}
	if cmd == "status" {
		histories := []map[string]any{}
		conflicts := []conflict{}
		for _, dir := range dirs {
			repo, err := openHistory(g, dir)
			if err != nil {
				return nil, "", err
			}
			state, err := repo.state()
			if err != nil {
				return nil, "", err
			}
			histories = append(histories, map[string]any{"dir": dir, "store": repo.store, "root": repo.root, "sync": state.enabled})
			if state.diverged() {
				conflicts = append(conflicts, state.conflict)
			}
		}
		result["histories"], result["conflicts"] = histories, conflicts
		return result, strings.Join(dirs, "\n") + conflictMessage(conflicts), nil
	}
	return result, strings.Join(dirs, "\n"), nil
}
