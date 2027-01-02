// aigit-dispatch 通过任务卡的指令和执行号认领、续做和结束派工。
package main

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"unicode/utf8"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const searchKey = "aigit-dispatch.path"

var ready = kit.ConfigEntry{Key: "aigit-card.ready.dispatch", Value: "v1"}

type dispatch struct {
	git  *kit.Git
	cwd  string
	root string
}

func (d *dispatch) file(id, ext string) string { return filepath.Join(d.root, id+"."+ext) }
func (d *dispatch) running(id string) (bool, error) {
	busy, err := kit.LockBusy(d.file(id, "lock"))
	if err != nil || busy {
		return busy, err
	}
	return kit.LockBusy(d.file(id, "host-lock"))
}
func (d *dispatch) openLog(id string) (*os.File, error) {
	return os.OpenFile(d.file(id, "log"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o666)
}

func (d *dispatch) writeLog(id, text string) error {
	f, err := d.openLog(id)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	_, err = fmt.Fprintf(f, "任务卡 %s：%s\n", id, text)
	return err
}

func remove(path string) error {
	err := os.Remove(path)
	if os.IsNotExist(err) {
		return nil
	}
	return err
}

func exists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

func main() {
	app := kit.Start("aigit-dispatch", "aigit dispatch [选项] <命令>", "任务卡派给谁，就请谁来做")
	defer app.Recover()
	var all, fromCard, publish bool
	var on string
	command := kit.FirstCommand()
	if command == "help" {
		command = kit.HelpCommand()
	}
	switch command {
	case "models":
		app.Flags.BoolVar(&all, "all-machines", false, "查看所有机器")
		app.Flags.StringVar(&on, "on", "", "查看指定机器")
		app.Flags.BoolVar(&publish, "publish", false, "更新本机模型清单")
	case "run":
		app.UsageTail = "[OPTIONS] <IDS>..."
	case "status":
		app.Flags.BoolVar(&all, "all-machines", false, "也列出通过多机同步收到的派工卡和最后一次运行状态")
		app.Flags.BoolVar(&fromCard, "from-card", false, "从标准输入读取同一轮的任务卡状态，供汇总显示时复用")
	}
	cmd, args := app.RequireCommand(map[string]string{
		"install":   "在这个仓库里启用。派出去的 agent 不询问权限",
		"uninstall": "在这个仓库里停用派工",
		"settings":  "列出可以设置的项（供 aigit settings 调用）",
		"_tick":     "", "models": "派工机器的模型清单", "status": "在跑的、停着的和中断的卡",
		"cards-ready": "aigit-card 告诉有哪些卡能开工",
		"pre-land":    "复验修复候选",
		"run":         "做一张卡或一批到点的卡，直到 agent 退出",
	}, []string{"install", "uninstall", "settings", "status", "models", "cards-ready", "pre-land", "run"}, "cards-ready", "pre-land", "run", "_tick")
	if cmd == "run" && len(args) == 0 {
		app.UsageError("the following required arguments were not provided:\n  <IDS>...", app.Name+" run"+app.OptionsUsed(cmd)+" <IDS>...")
	}
	if cmd != "run" && cmd != "models" && len(args) > 0 {
		app.Unexpected(cmd, args[0], "")
	}
	if cmd == "settings" {
		app.SaySettings(kit.Enabled("dispatch", true, "任务卡派给谁，就启动谁来做"))
		return
	}
	dir, err := app.Dir()
	if err != nil {
		app.Fail(err)
	}
	git, err := kit.DiscoverWorktree(dir)
	if err != nil {
		app.Fail(err)
	}
	d := dispatch{git, dir, filepath.Join(git.DataDir(), "dispatch")}
	switch cmd {
	case "models":
		err = d.models(app, args, on, publish)
	case "_tick":
		err = d.refreshModels()
	case "install", "uninstall":
		err = d.register(app, cmd == "install")
	case "status":
		err = d.status(app, all, fromCard)
	case "cards-ready":
		err = d.cardsReady(app)
	case "pre-land":
		err = d.preLand(app)
	case "run":
		err = d.cards(args)
	}
	if err != nil {
		app.Fail(kit.SystemError(err))
	}
}

func (d *dispatch) searchPath() (string, error) {
	path := os.Getenv("PATH")
	saved, err := d.git.ConfigAll(searchKey, true)
	if err != nil || len(saved) == 0 {
		return path, err
	}
	dirs := filepath.SplitList(path)
	for _, dir := range filepath.SplitList(saved[len(saved)-1]) {
		if !slices.Contains(dirs, dir) {
			dirs = append(dirs, dir)
		}
	}
	return strings.Join(dirs, string(os.PathListSeparator)), nil
}

func (d *dispatch) agentCommand(dir string, launchEnv map[string]string, args ...string) (*exec.Cmd, error) {
	path, err := d.searchPath()
	if err != nil {
		return nil, err
	}
	// 查询在命令行里执行，宿主由已运行的服务启动，需要把搜索路径随请求传过去。
	if launchEnv != nil {
		launchEnv["PATH"] = path
		env, err := json.Marshal(launchEnv)
		if err != nil {
			return nil, err
		}
		args = append(args, "--env", string(env))
	}
	cmd := kit.Command(dir, "", append([]string{"agent"}, args...)...)
	kit.RemoveEnv(cmd, "AIGIT_AGENT")
	cmd.Env = append(cmd.Env, "PATH="+path)
	return cmd, nil
}

func (d *dispatch) register(app *kit.App, on bool) error {
	points := []kit.Point{kit.Status}
	if !on {
		points = append(points, kit.PreLand)
	}
	result, err := d.git.SetPoints("dispatch", points, on)
	if err != nil {
		return err
	}
	var path string
	if on {
		path, err = d.searchPath()
		if err != nil {
			return err
		}
		if !utf8.ValidString(path) {
			return kit.Errorf("path", "派工搜索路径无法保存为 UTF-8")
		}
	}
	changed, err := d.git.Daemon("card", on)
	if err != nil {
		return err
	}
	tick, err := d.git.Daemon("dispatch", on)
	if err != nil {
		return err
	}
	changed = changed || tick
	if !on {
		fact, err := d.git.ConfigAll(modelFact, true)
		if err != nil {
			return err
		}
		if len(fact) > 0 && fact[len(fact)-1] == "v1:publish" {
			removed, err := d.git.UnsetLocalConfig(modelFact)
			if err != nil {
				return err
			}
			changed = changed || removed
		}
	}
	for _, cfg := range []kit.ConfigEntry{ready, {Key: searchKey, Value: path}} {
		if !on {
			removed, err := d.git.UnsetLocalConfig(cfg.Key)
			if err != nil {
				return err
			}
			changed = changed || removed
			continue
		}
		values, err := d.git.ConfigAll(cfg.Key, true)
		if err != nil {
			return err
		}
		if len(values) == 0 || values[len(values)-1] != cfg.Value {
			if err := d.git.SetConfig(cfg.Key, cfg.Value); err != nil {
				return err
			}
			changed = true
		}
	}
	text := "已停用派工，在跑的会做完"
	if on {
		text = "已启用派工：带 --to 的任务卡发出后自动开工，agent 不询问权限"
	}
	app.Say(map[string]bool{"ok": true, "installed": on, "changed": changed || result.Changed}, text)
	return nil
}

func input(into any) error {
	data, err := io.ReadAll(os.Stdin)
	if err != nil {
		return err
	}
	return kit.Decode(data, into)
}

func (d *dispatch) cardsReady(app *kit.App) error {
	var batch struct {
		Protocol uint32   `json:"protocol"`
		Cards    []string `json:"cards"`
		Stop     []string `json:"stop" kit:"optional"`
	}
	if err := input(&batch); err != nil {
		return err
	}
	if batch.Protocol != 1 {
		return kit.Errorf("protocol", "需要 cards-ready v1")
	}
	exe, err := kit.InvokedExe()
	if err != nil {
		return err
	}
	// 额度复查另起一批，慢查询不耽误普通卡。
	var fresh, due []string
	for _, id := range batch.Cards {
		busy, err := d.running(id)
		if err != nil {
			return err
		}
		if busy {
			continue
		}
		if exists(d.file(id, "quota")) {
			due = append(due, id)
		} else {
			fresh = append(fresh, id)
		}
	}
	for _, ids := range [][]string{fresh, due} {
		if len(ids) == 0 {
			continue
		}
		if _, err := kit.SpawnDetached(exe, append([]string{"run"}, ids...), d.cwd, d.file(ids[0], "log")); err != nil {
			return err
		}
	}
	for _, id := range batch.Stop {
		busy, err := d.running(id)
		if err != nil {
			return err
		}
		if busy {
			if err := d.stop(id); err != nil {
				return err
			}
		}
	}
	app.Say(map[string]any{"ok": true, "protocol": 1, "cards": batch.Cards}, fmt.Sprintf("该做的 %d 张", len(batch.Cards)))
	return nil
}

// command 补上 --json，已由调用方指定位置的照旧。
func command(dir string, into any, args ...string) error {
	if !slices.Contains(args, "--json") {
		args = append(args, "--json")
	}
	if into == nil {
		into = new(jsontext.Value)
	}
	return kit.Aigit(dir, into, args...)
}
