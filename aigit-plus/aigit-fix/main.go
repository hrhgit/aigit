package main

import (
	"bytes"
	"encoding/json/v2"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

var guardPoint = kit.ConfigEntry{Key: "aigit-dispatch.guard.fix", Value: "v1"}

type service struct {
	recovery  string
	git       *kit.Git
	root      string
	state     snapshot
	dispatch  bool
	fixer     []string
	main      string
	lock      *kit.FileLock
	persisted []byte
	located   *job // take 已查过的接手目录
}

type reply = map[string]any

func main() {
	app := kit.Start("aigit-fix", "aigit fix <命令>", "找人修，跟到修好")
	defer app.Recover()
	var source, by, base, candidate string
	app.Flags.StringVar(&source, "source", "", "报告来源")
	app.Flags.StringVar(&by, "by", "", "接手方")
	app.Flags.StringVar(&base, "main", "", "判断时的主干")
	app.Flags.StringVar(&candidate, "candidate", "", "落地候选")
	commands := map[string]string{
		"install": "启用跟进", "uninstall": "停用跟进",
		"settings": "列出设置", "status": "查看进度",
		"sync": "报告当前问题", "take": "接手修复", "release": "结束接手",
		"agent-event": "", "guard": "复查一项修复", "_tick": "重试未完成的交付",
	}
	cmd, args := app.RequireCommand(commands, []string{"install", "uninstall", "settings", "status", "sync", "take", "release", "guard", "_tick", "agent-event"}, "_tick", "agent-event")
	if cmd == "settings" {
		app.SaySettings(kit.Enabled("fix", true, "跟进修复"), kit.Setting{Key: "aigit-fix.fixer", Scope: "machine", Type: "text", Group: "修复", Title: "自动修复的宿主，可附模型和思考强度"})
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
	s := service{git: git, root: filepath.Join(git.DataDir(), "fix")}
	switch cmd {
	case "agent-event":
		err = s.checkMessage()
	case "install", "uninstall":
		err = s.register(app, cmd == "install")
	case "status":
		err = s.status(app, source)
	default:
		var result reply
		result, err = s.execute(cmd, args, source, by, base, candidate)
		if err == nil {
			result["ok"] = true
			app.Say(result, "已核对")
		}
	}
	if err != nil {
		app.Fail(kit.SystemError(err))
	}
}

func (s *service) register(app *kit.App, on bool) error {
	r, err := s.git.SetPoints("fix", []kit.Point{kit.Status}, on)
	if err != nil {
		return err
	}
	changed, err := s.git.Daemon("fix", on)
	if err != nil {
		return err
	}
	cfg, err := s.git.Config(guardPoint.Key)
	if err != nil {
		return err
	}
	if on && (cfg == nil || *cfg != "v1") {
		err = s.git.SetConfig(guardPoint.Key, "v1")
		changed = true
	} else if !on && cfg != nil {
		_, err = s.git.UnsetLocalConfig(guardPoint.Key)
		changed = true
	}
	if err != nil {
		return err
	}
	msg := "已启用修复跟进"
	if !on {
		msg = "已停用修复跟进"
	}
	app.Say(reply{"ok": true, "changed": r.Changed || changed, "installed": on}, msg)
	return nil
}

func (s *service) execute(cmd string, args []string, source, by, base, candidate string) (reply, error) {
	if cmd == "guard" && len(args) != 1 {
		return nil, kit.Errorf("usage", "请提供修复编号")
	}
	if cmd == "sync" && source == "" || (cmd == "take" || cmd == "release") && by == "" {
		return nil, kit.Errorf("usage", "缺少来源或接手方")
	}
	var data []byte
	var err error
	if cmd != "guard" && cmd != "_tick" {
		data, err = io.ReadAll(os.Stdin)
		if err != nil {
			return nil, err
		}
	}
	s.lock, err = kit.Lock(filepath.Join(s.root, "state.lock"))
	if err != nil {
		return nil, err
	}
	defer func() {
		if s.lock != nil {
			s.lock.Unlock()
		}
	}()
	if err = s.load(); err != nil {
		return nil, err
	}
	tip, err := s.git.ReadRef("refs/aigit/main")
	if err != nil {
		return nil, err
	}
	if tip != nil {
		s.main = *tip
	}
	if cmd == "_tick" && len(s.state.Jobs) == 0 {
		return reply{}, nil
	}
	dispatch, err := s.git.Config("aigit-card.ready.dispatch")
	if err != nil {
		return nil, err
	}
	s.dispatch = dispatch != nil && *dispatch == "v1"
	cfg, err := s.git.Config("aigit-fix.fixer")
	if err != nil {
		return nil, err
	}
	if cfg != nil {
		s.fixer = strings.Fields(*cfg)
		if len(s.fixer) != 1 && len(s.fixer) != 3 || strings.Contains(s.fixer[0], "/") {
			return nil, kit.Errorf("config", "aigit-fix.fixer 要写宿主，或写宿主、模型和思考强度")
		}
	}
	result := reply{}
	switch cmd {
	case "sync":
		var report report
		if err = kit.Decode(data, &report); err != nil {
			return nil, err
		}
		if report.Version != 1 {
			return nil, kit.Errorf("protocol", "需要 sync v1")
		}
		if last, ok := s.state.Seq[source]; ok && report.Seq <= last {
			return reply{"stale": true}, nil
		}
		if report.Main != s.main {
			return reply{"stale": true}, nil
		}
		s.recovery = report.Recovery
		if err = s.merge(source, report); err != nil {
			return nil, err
		}
	case "guard":
		return s.guard(args[0], base, candidate)
	case "take", "release":
		result, err = s.transfer(cmd, by, data)
		if err != nil {
			return nil, err
		}
	}
	if cmd != "_tick" {
		if err = s.save(); err != nil {
			return nil, err
		}
	}
	if err = s.process(source); err != nil {
		return nil, err
	}
	return result, nil
}

func (s *service) current() bool {
	tip, err := s.git.ReadRef("refs/aigit/main")
	return err == nil && tip != nil && *tip == s.main
}

func invoke(dir string, data []byte, into any, args ...string) error {
	cmd := kit.Command(dir, "", append(args, "--json")...)
	cmd.Stdin = bytes.NewReader(data)
	out, err := cmd.Output()
	if err != nil && len(out) == 0 {
		return err
	}
	if err := kit.Checked(out, into, strings.Join(args[:2], " ")); err != nil {
		return err
	}
	return err
}

func (s *service) load() error {
	data, err := os.ReadFile(filepath.Join(s.root, "state.json"))
	if os.IsNotExist(err) {
		s.state = snapshot{Version: 1, Seq: map[string]uint64{}, Jobs: map[string]*job{}}
		return nil
	}
	if err != nil {
		return err
	}
	s.persisted = data
	s.state = snapshot{}
	if err = kit.Decode(data, &s.state); err != nil {
		return err
	}
	if s.state.Version != 1 {
		return kit.Errorf("format", "不支持的修复状态版本")
	}
	return nil
}

func (s *service) save() error {
	data, err := json.Marshal(s.state, json.Deterministic(true))
	if err != nil {
		return err
	}
	if bytes.Equal(s.persisted, data) {
		return nil
	}
	if err = kit.WritePrivateAtomic(filepath.Join(s.root, "state.json"), data); err != nil {
		return err
	}
	s.persisted = data
	return nil
}

func now() int64 { return time.Now().Unix() }
