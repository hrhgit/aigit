package kit

import (
	"regexp"
	"slices"
	"strings"
)

// Point 是 aigit 的插件点。配置键和命令选项在这里配对。
type Point string

const (
	PreLand Point = "aigit.preLand"
	OnEvent Point = "aigit.onEvent"
	Status  Point = "aigit.status"
)

func (p Point) flag() string {
	switch p {
	case PreLand:
		return "--pre-land"
	case OnEvent:
		return "--on-event"
	case Status:
		return "--status"
	}
	return ""
}

type Registration struct {
	Complete bool     `json:"complete"`
	Any      bool     `json:"any"`
	Present  []string `json:"present"`
	Missing  []string `json:"missing"`
	Fix      string   `json:"fix"`
}

type PointChange struct {
	OK        bool     `json:"ok"`
	Installed bool     `json:"installed"`
	Changed   bool     `json:"changed"`
	Still     []string `json:"still,omitzero" kit:"optional"`
}

// SetPoints 经 aigit 登记或撤掉插件点。只在登记 on-event 时指定事件种类。
func (g *Git) SetPoints(name string, points []Point, install bool, events ...string) (PointChange, error) {
	var result PointChange
	if len(points) == 0 {
		return result, Errorf("usage", "请指定插件点")
	}
	action := "remove"
	if install {
		action = "add"
	}
	args := []string{"plugin", action, name}
	for _, p := range points {
		if p.flag() == "" {
			return result, Errorf("usage", "未知插件点 %s", p)
		}
		args = append(args, p.flag())
	}
	if install && slices.Contains(points, OnEvent) {
		for _, kind := range events {
			args = append(args, "--events", kind)
		}
	}
	err := Aigit(g.CommonDir, &result, append(args, "--json")...)
	return result, err
}

// CheckPoints 一次读出各层生效配置，按插件声明次序报告。
func (g *Git) CheckPoints(name string, points []Point, fix string, configs ...ConfigEntry) (Registration, error) {
	var keys []string
	for _, p := range points {
		keys = append(keys, regexp.QuoteMeta(strings.ToLower(string(p))))
	}
	for _, c := range configs {
		keys = append(keys, regexp.QuoteMeta(c.Key), regexp.QuoteMeta(strings.ToLower(c.Key)))
	}
	entries, err := g.ConfigRegexp("^("+strings.Join(keys, "|")+")$", false)
	if err != nil {
		if len(configs) == 0 && IsCode(err, "config") {
			return Registration{}, Errorf("git", "%s", err)
		}
		return Registration{}, err
	}
	return checkRegistration(name, points, fix, configs, entries), nil
}

func checkRegistration(name string, points []Point, fix string, configs, entries []ConfigEntry) Registration {
	var present []string
	for _, entry := range entries {
		if strings.TrimSpace(entry.Value) == name {
			present = append(present, entry.Key)
		}
	}
	r := checkPoints(points, fix, present)
	for _, c := range configs {
		i := len(entries) - 1
		for i >= 0 && !strings.EqualFold(entries[i].Key, c.Key) {
			i--
		}
		if i >= 0 && strings.TrimSpace(entries[i].Value) == c.Value {
			r.Present = append(r.Present, c.Key)
		} else {
			r.Missing = append(r.Missing, c.Key)
		}
	}
	r.Any, r.Complete = len(r.Present) > 0, len(r.Missing) == 0
	return r
}

func checkPoints(points []Point, fix string, keys []string) Registration {
	r := Registration{Fix: fix}
	for _, p := range points {
		key := string(p)
		if slices.ContainsFunc(keys, func(k string) bool { return strings.EqualFold(k, key) }) {
			r.Present = append(r.Present, key)
		} else {
			r.Missing = append(r.Missing, key)
		}
	}
	r.Any = len(r.Present) > 0
	r.Complete = len(r.Missing) == 0
	return r
}

func (r Registration) Text() string {
	if r.Complete {
		return "已登记"
	}
	title := "没登记"
	if r.Any {
		title = "登记不全"
	}
	var parts []string
	if len(r.Missing) > 0 {
		parts = append(parts, "缺少 "+strings.Join(r.Missing, "、"))
	}
	if r.Fix != "" {
		fix := "运行 " + r.Fix
		if r.Any {
			fix += " 补齐"
		}
		parts = append(parts, fix)
	}
	if len(parts) == 0 {
		return title
	}
	return title + "（" + strings.Join(parts, "；") + "）"
}
