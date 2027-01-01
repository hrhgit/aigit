// aigit-daemon 按仓库登记，定期叫各插件接着做中断的工作。
package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func main() {
	app := kit.Start(name, "aigit daemon [选项] <命令>", "后台底座：让中断的工作自动接着做")
	defer app.Recover()
	var once bool
	if kit.FirstCommand() == "run" || kit.HelpCommand() == "run" {
		app.Flags.BoolVar(&once, "once", false, "只核对本仓库一次就退出")
	}
	cmd, args := app.RequireCommand(map[string]string{
		"install":   "把本仓库交给底座，底座没在跑就起来，并登记为登录时启动",
		"uninstall": "本仓库不再由底座管，没有别的仓库时底座也撤掉",
		"status":    "底座在不在跑，各仓库上次核对得怎样",
		"settings":  "列出可以设置的项（供 aigit settings 调用）",
		"run":       "常驻运行，由系统服务调用",
	}, []string{"install", "uninstall", "status", "settings", "run"})
	if len(args) > 0 {
		app.Unexpected(cmd, args[0], "")
	}
	if err := run(app, cmd, once); err != nil {
		app.Fail(kit.SystemError(err))
	}
}

func homeDir() (string, error) {
	base := os.Getenv("XDG_STATE_HOME")
	if !filepath.IsAbs(base) {
		home := kit.HomeDir()
		if home == "" {
			return "", kit.Errorf("home", "找不到用户目录")
		}
		base = filepath.Join(home, ".local", "state")
	}
	return filepath.Join(base, "aigit", "daemon"), nil
}

func run(app *kit.App, cmd string, once bool) error {
	home, err := homeDir()
	if err != nil {
		return err
	}
	switch cmd {
	case "settings":
		app.SaySettings(kit.Enabled("daemon", true, "登录时启动后台底座，中断的工作自动接着做"))
		return nil
	case "run":
		if !once {
			if err := serve(home); err != nil {
				return err
			}
			app.Say(map[string]bool{"ok": true}, "底座已经在跑")
			return nil
		}
	case "install":
		if why := unsupported(); why != "" {
			return kit.Errorf("unsupported", "%s", why)
		}
	}
	dir, err := app.Dir()
	if err != nil {
		return err
	}
	git, err := kit.DiscoverWorktree(dir)
	if cmd == "status" {
		return status(app, home, git)
	}
	if err != nil {
		return err
	}
	if cmd == "run" {
		checked, err := tick(git)
		if err != nil {
			return err
		}
		text := "后台工作正在核对"
		if checked {
			text = "已核对后台工作"
		}
		app.Say(map[string]bool{"ok": true}, text)
		return nil
	}
	on := cmd == "install"
	changed, alone, err := setRepo(git.CommonDir, on)
	if err != nil {
		return err
	}
	var serviceChanged bool
	text := "本仓库不再由底座管，别的仓库照旧"
	if on {
		serviceChanged, err = install(home)
		text = "本仓库已交给底座，登录后自动启动，中断的工作一分钟内接着做"
	} else {
		// 最后一个仓库卸载时系统会直接结束常驻进程，先撤销本次登记。
		if pid := loadState(home).PID; pid != nil {
			_, err = updateWake(git.CommonDir, nil, *pid)
		}
		if alone {
			var uninstallErr error
			serviceChanged, uninstallErr = uninstall(home)
			err = errors.Join(err, uninstallErr)
			text = "底座已撤掉"
		}
	}
	if err == nil {
		app.Say(map[string]bool{"ok": true, "changed": changed || serviceChanged}, text)
	}
	return err
}

func status(app *kit.App, home string, git *kit.Git) error {
	running, err := kit.LockBusy(filepath.Join(home, "lock"))
	if err != nil {
		return err
	}
	last := loadState(home)
	known, err := repos()
	if err != nil {
		return err
	}
	listed := git != nil && slices.Contains(known, git.CommonDir)
	installed := listed && installed(home)
	answer := map[string]any{"ok": true, "running": running, "installed": installed, "registration": map[string]bool{"any": listed}, "pid": nil, "started": nil}
	lines := []string{"底座没在跑，用 aigit daemon install 启动"}
	if running {
		answer["pid"], answer["started"] = last.PID, last.Started
		pid := "null"
		if last.PID != nil {
			pid = fmt.Sprint(*last.PID)
		}
		lines[0] = "底座在跑，进程 " + pid
	}
	var rows []map[string]any
	for _, dir := range known {
		said := last.Repos[dir]
		rows = append(rows, map[string]any{"dir": dir, "last": said})
		detail := "还没核对过"
		var row struct {
			At    *int64  `json:"at"`
			Error *string `json:"error"`
		}
		if said != nil && kit.Decode(said, &row) == nil && row.At != nil {
			detail = fmt.Sprintf("%d 秒前核对过，没有问题", time.Now().Unix()-*row.At)
			if row.Error != nil {
				detail = *row.Error
			}
		}
		lines = append(lines, dir+"："+detail)
	}
	answer["repos"] = rows
	if !installed {
		if why := unsupported(); why != "" {
			answer["unsupported"] = why
			lines = append(lines, why)
		}
	}
	app.Say(answer, strings.Join(lines, "\n"))
	return nil
}
