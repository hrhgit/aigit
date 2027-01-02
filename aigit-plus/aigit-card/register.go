package main

import (
	"fmt"
	"slices"
	"strings"
	"sync"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const aliasKey = "aigit-card.modelAlias"

type alias struct {
	Name   string `json:"name"`
	To     string `json:"to"`
	Model  string `json:"model"`
	Effort string `json:"effort"`
}

func (r repository) aliases() ([]alias, error) {
	vals, err := r.git.ConfigAll(aliasKey, false)
	if err != nil {
		return nil, err
	}
	var aliases []alias
	seen := map[string]bool{}
	for _, v := range vals {
		f := strings.Fields(v)
		if len(f) != 4 {
			return nil, kit.Errorf("config", "%s 要写成「快捷词 宿主 完整模型名 强度」，收到 %q", aliasKey, v)
		}
		if seen[f[0]] {
			return nil, kit.Errorf("config", "%s 重复定义了快捷词 %s", aliasKey, f[0])
		}
		seen[f[0]] = true
		aliases = append(aliases, alias{f[0], f[1], f[2], f[3]})
	}
	return aliases, nil
}

func (r repository) expand(p *plan) error {
	if p.To != nil || p.Model == nil {
		return nil
	}
	aliases, err := r.aliases()
	if err != nil {
		return err
	}
	for _, a := range aliases {
		if a.Name == *p.Model {
			p.To = &a.To
			p.Model = &a.Model
			p.Effort = first(p.Effort, &a.Effort)
			return nil
		}
	}
	return kit.Errorf("usage", "没有约定模型快捷词 %s。用 aigit card aliases 查看，或加 --to 指定宿主", *p.Model)
}

func (r repository) listAliases(app *kit.App) error {
	aliases, err := r.aliases()
	if err != nil {
		return err
	}
	var lines []string
	for _, a := range aliases {
		lines = append(lines, fmt.Sprintf("%s → %s / %s / %s", a.Name, a.To, a.Model, a.Effort))
	}
	if len(lines) == 0 {
		lines = append(lines, "还没有模型快捷词。用 aigit settings set "+aliasKey+" '快捷词 宿主 完整模型名 强度' 设置")
	}
	app.Say(object{"ok": true, "aliases": aliases}, strings.Join(lines, "\n"))
	return nil
}

func declared(app *kit.App) {
	app.SaySettings(
		kit.Enabled("card", true, "开工前写任务卡，看别人在做什么"),
		kit.Setting{Scope: "repo", Type: "list", Key: aliasKey, Group: "任务卡", Title: "派卡快捷词，每条写「快捷词 宿主 完整模型名 强度」"},
		kit.SharedFact("card", true, "任务卡"),
		kit.SharedRefresh("card", "60", "隔多少秒整理一次任务卡"),
	)
}

func (r repository) keys(all bool) ([]kit.ConfigEntry, error) {
	keys := []kit.ConfigEntry{
		{Key: "aigit-agent.on.card", Value: `{"v":1,"match":{"type":["turn.start","tool.start","autoland.recorded"]},"answer":true}`},
		{Key: "aigit-agent.origin.card", Value: "v1"},
		{Key: "aigit-multi.fact.card", Value: "v1:both"},
		{Key: "aigit-multi.factRefresh.card", Value: "60"},
	}
	if !all {
		managed, err := r.git.Managed()
		if err != nil {
			return nil, err
		}
		if managed {
			keys = keys[:2]
		}
	}
	return keys, nil
}

func (r repository) register(app *kit.App, on bool) error {
	res, err := r.git.SetPoints("card", []kit.Point{kit.Status}, on)
	if err != nil {
		return err
	}
	keys, err := r.keys(!on)
	if err != nil {
		return err
	}
	for _, k := range keys {
		if on {
			vals, err := r.git.ConfigAll(k.Key, true)
			if err != nil {
				return err
			}
			if len(vals) == 0 || vals[len(vals)-1] != k.Value {
				if err = r.git.SetConfig(k.Key, k.Value); err != nil {
					return err
				}
				res.Changed = true
			}
		} else {
			changed, err := r.git.UnsetLocalConfig(k.Key)
			if err != nil {
				return err
			}
			res.Changed = res.Changed || changed
		}
	}
	text := "已登记任务卡"
	if !on {
		text = "已撤掉任务卡登记"
	}
	app.Say(object{"ok": true, "installed": on, "changed": res.Changed}, text)
	return nil
}

func (r repository) daemonRunning() bool {
	var status struct {
		Running bool `json:"running"`
		Repos   []struct {
			Dir string `json:"dir"`
		} `json:"repos"`
	}
	if kit.Aigit(r.git.CommonDir, &status, "daemon", "status", "--json") == nil && status.Running {
		for _, repo := range status.Repos {
			if repo.Dir == r.git.CommonDir {
				return true
			}
		}
	}
	return false
}

func (r repository) waitHint(c *card, row object, daemon func() bool) {
	if c.here() && c.State == waiting && c.Wait != nil && !daemon() {
		row["wait_hint"] = "要到点自动续做，请在本仓库运行 aigit daemon install"
	}
}

func (r repository) status(app *kit.App, all bool) error {
	// 插件登记只用于显示，与卡和前置交付的核对独立。
	registration := sync.OnceValues(func() (kit.Registration, error) {
		keys, err := r.keys(false)
		if err != nil {
			return kit.Registration{}, err
		}
		return r.git.CheckPoints("card", []kit.Point{kit.Status}, "aigit card install", keys...)
	})
	go func() { _, _ = registration() }()
	defer func() { _, _ = registration() }()
	cs, err := r.checked(nil, all)
	if err != nil {
		return err
	}
	if !all && slices.ContainsFunc(cs.items, func(c *card) bool { return c.On != nil || len(c.After) > 0 }) {
		if err = cs.loadFacts(); err != nil {
			return err
		}
	}
	if err = cs.prepare(nil); err != nil {
		return err
	}
	reg, err := registration()
	if err != nil {
		return err
	}
	counts := map[state]int{}
	var sent []object
	daemon := sync.OnceValue(r.daemonRunning)
	at := now()
	for _, c := range cs.items {
		if c.machine == nil {
			counts[c.State]++
		}
		if (c.machine == nil || all && cs.visible(c)) && c.To != nil && (c.End == nil || *c.End > at-86400) {
			row := c.public()
			row["machine"] = c.machine
			cs.observe(c, row)
			r.waitHint(c, row, daemon)
			sent = append(sent, row)
		}
	}
	text := fmt.Sprintf("%s，正在做 %d 张，暂停 %d 张", reg.Text(), counts[active], counts[paused])
	if counts[waiting] > 0 {
		text += fmt.Sprintf("，排着 %d 张", counts[waiting])
	}
	app.Say(object{
		"ok":           true,
		"paused":       counts[paused],
		"sent":         sent,
		"installed":    reg.Complete,
		"registration": reg,
		"open":         counts[active],
		"queued":       counts[waiting],
		"overdue":      []any{},
		"errors":       cs.problems,
		"alarms":       []any{},
		"held":         []any{},
	}, text)
	return nil
}
