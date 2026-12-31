// aigit-web 只经 aigit、插件和 git 读写仓库。只有 _serve 才启动 HTTP 和采集任务。
package main

import (
	"fmt"
	"net"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

var points = []kit.Point{kit.Status}

func main() {
	// 让 kit.Line 收到 EPIPE 并以 141 退出。
	signal.Ignore(syscall.SIGPIPE)
	app := kit.Start("aigit-web", "aigit-web [OPTIONS] <COMMAND>", "网页总览：整个仓库的情况摆在一页上，有变化马上推给页面")
	defer app.Recover()
	nonce := app.Flags.String("nonce", "", "本次启动的标记")
	_ = app.Flags.MarkHidden("nonce")
	app.RequiredCommand = true
	cmd, args := app.Command(map[string]string{
		"install":   "登记到 aigit.status（不自动起服务）",
		"uninstall": "停掉服务（如果在跑）并从 aigit.status 撤掉登记",
		"settings":  "列出可以设置的项（供 aigit settings 调用）",
		"start":     "在后台起服务（每个仓库一个）",
		"stop":      "停掉服务",
		"status":    "服务在不在跑、地址、连着几个页面",
		"_tick":     "核对服务", "_serve": "服务本身",
	}, "_tick", "_serve")
	if cmd == "" {
		app.Misused("缺少子命令")
	}
	if len(args) > 0 {
		app.Unexpected(cmd, args[0], "")
	}
	if cmd != "_serve" && app.Flags.Changed("nonce") {
		app.Unexpected(cmd, "--nonce", "")
	}
	if cmd == "_serve" {
		app.JSON = false
	}
	if cmd == "settings" {
		app.SaySettings(kit.Enabled("web", true, "网页总览，用 aigit web start 打开"))
		return
	}
	if err := dispatch(app, cmd, *nonce); err != nil {
		app.Fail(err)
	}
}

func dispatch(app *kit.App, cmd, nonce string) error {
	dir, err := app.Dir()
	if err != nil {
		return err
	}
	discover := kit.Discover
	if cmd == "_tick" || cmd == "status" {
		discover = kit.DiscoverCommon
	}
	git, err := discover(dir)
	if err != nil {
		return err
	}
	s := service{git: git, dir: filepath.Join(git.DataDir(), "web")}
	switch cmd {
	case "_serve":
		return s.serve(nonce)
	case "_tick":
		busy, err := s.running()
		if err != nil || busy {
			return err
		}
		on, err := git.DaemonRegistered("web")
		if err != nil || !on {
			return err
		}
		_, err = s.start(dir, false)
		return err
	case "install":
		if err := s.requireCard(dir); err != nil {
			return err
		}
		r, err := git.SetPoints("web", points, true)
		if err != nil {
			return err
		}
		text := "已经登记在 aigit.status"
		if r.Changed {
			text = "已登记到 aigit.status（需要看网页总览时运行 aigit web start）"
		}
		app.Say(r, "aigit-web："+text)
	case "uninstall":
		stopped, err := s.stop()
		if err != nil {
			return err
		}
		r, err := git.SetPoints("web", points, false)
		if err != nil {
			return err
		}
		didStop := stopped["stopped"] == true
		r.Changed = r.Changed || didStop
		text := "本来就没有登记在 aigit.status"
		if didStop {
			text = "已停掉服务并从 aigit.status 撤掉登记"
		} else if r.Changed {
			text = "已从 aigit.status 撤掉登记"
		}
		app.Say(struct {
			kit.PointChange
			Stopped bool `json:"stopped"`
		}{r, didStop}, "aigit-web："+text)
	case "start":
		r, err := s.start(dir, true)
		if err != nil {
			return err
		}
		text := "已经在跑，打开 "
		if r["started"] == true {
			text = "起来了，打开 "
		}
		app.Say(r, "aigit-web："+text+str(r["url"]))
	case "stop":
		r, err := s.stop()
		if err != nil {
			return err
		}
		text := "本来就没在跑"
		if r["stopped"] == true {
			text = "停了"
		}
		app.Say(r, "aigit-web："+text)
	case "status":
		out, err := s.status()
		if err != nil {
			return err
		}
		if app.JSON {
			app.Say(out, "")
		} else {
			kit.Line(statusText(out))
		}
	}
	return nil
}

func statusText(r object) string {
	text := "aigit-web：没在跑（aigit web start 起一个）"
	if r["starting"] == true {
		text = fmt.Sprintf("aigit-web：正在启动（进程 %v）", r["pid"])
	} else if r["running"] == true {
		text = fmt.Sprintf("aigit-web：在跑，%s（进程 %v）", r["url"], r["pid"])
		if r["clients"] != nil {
			text += fmt.Sprintf("\n  连着 %v 个页面，推到第 %v 个事件", r["clients"], r["seq"])
		}
	}
	if reg := r["registration"].(kit.Registration); !reg.Complete {
		text += "\n  登记：" + reg.Text()
	}
	for _, alarm := range rows(r["alarms"]) {
		text += "\n  [警报] " + str(alarm["text"])
	}
	return text
}

type config struct {
	listen   string
	refresh  time.Duration
	landings int
}

func loadConfig(git *kit.Git) (config, error) {
	cfg := config{"127.0.0.1:7171", 10 * time.Second, 15}
	entries, err := git.ConfigRegexp(`^aigit-web\.(listen|refresh|landings)$`, false)
	if err != nil {
		return cfg, err
	}
	values := map[string]string{}
	for _, entry := range entries {
		values[entry.Key] = entry.Value
	}
	for key, value := range values {
		if value == "" {
			continue
		}
		if key == "aigit-web.listen" {
			cfg.listen, err = parseListen(value)
			if err != nil {
				return cfg, err
			}
			continue
		}
		n, err := strconv.ParseUint(strings.TrimSpace(value), 10, 63)
		if err != nil {
			return cfg, kit.Errorf("config", "%s 要是一个不小于 0 的整数，现在是 %s", key, value)
		}
		if key == "aigit-web.refresh" {
			cfg.refresh = time.Duration(n) * time.Second
		} else {
			cfg.landings = int(n)
		}
	}
	return cfg, nil
}

func parseListen(raw string) (string, error) {
	addr := strings.TrimSpace(raw)
	if _, err := strconv.ParseUint(addr, 10, 16); err == nil {
		addr = "127.0.0.1:" + addr
	}
	host, port, err := net.SplitHostPort(addr)
	if err != nil || host == "" || port == "" || strings.Trim(port, "0123456789") != "" {
		return "", kit.Errorf("config", "aigit-web.listen 要写成 地址:端口，现在是 %s", raw)
	}
	if strings.EqualFold(host, "localhost") {
		addr = "127.0.0.1:" + port
	}
	a, err := net.ResolveTCPAddr("tcp", addr)
	if err != nil {
		return "", kit.Errorf("config", "aigit-web.listen 要写成 地址:端口，现在是 %s", raw)
	}
	if !a.IP.IsLoopback() {
		return "", kit.Errorf("not_local", "aigit-web.listen 只能是本机的地址（比如 127.0.0.1:7171），现在是 %s；别的机器上看用 ssh -L 转发", raw)
	}
	return a.String(), nil
}
