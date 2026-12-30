package kit

import (
	"strings"
)

// Machine 是 aigit multi machines 里的一台。只读到用得上的几样。
type Machine struct {
	ID              *string            `json:"machine"`
	Name            *string            `json:"name"`
	Self            *bool              `json:"self"`
	Forgotten       *bool              `json:"forgotten"`
	Stale           *bool              `json:"stale"`
	MissingOnRemote *bool              `json:"missing_on_remote"`
	FactOIDs        map[string]*string `json:"fact_oids"`
}

// Says 看一个可能没写的开关是不是明确写了真。
func Says(flag *bool) bool { return flag != nil && *flag }

// FindMachine 按机器名、完整机器号、至少四位的前缀或 self 找一台机器。完整匹配优先，
// 已经退出的不算。找到的机器号一定有。
func FindMachine(machines []Machine, query string) (*Machine, error) {
	query = strings.TrimSpace(query)
	find := func(match func(*Machine) bool) (found []*Machine) {
		for i := range machines {
			m := &machines[i]
			if !Says(m.Forgotten) && m.ID != nil && *m.ID != "" && match(m) {
				found = append(found, m)
			}
		}
		return found
	}
	found := find(func(m *Machine) bool {
		return query != "" && (*m.ID == query || m.Name != nil && *m.Name == query || query == "self" && Says(m.Self))
	})
	if len(found) == 0 && len(query) >= 4 {
		found = find(func(m *Machine) bool { return strings.HasPrefix(*m.ID, query) })
	}
	switch len(found) {
	case 1:
		return found[0], nil
	case 0:
		return nil, Errorf("target_not_found", "没有找到机器 %s，可用 aigit multi status 查看", query)
	default:
		var ids []string
		for _, m := range found {
			ids = append(ids, *m.ID)
		}
		return nil, Errorf("ambiguous_target", "有多台机器符合 %s，请指定机器号：%s", query, strings.Join(ids, "、"))
	}
}

// Setting 是插件报出的一项设置，见 docs/plus/settings.md。值仍各自按 git 配置读。
type Setting struct {
	Key     string  `json:"key"`
	Scope   string  `json:"scope"` // repo 或 machine
	Type    string  `json:"type"`  // switch、number、choice、text、list、machine
	Default *string `json:"default"`
	Min     uint64  `json:"min"`
	On      *string `json:"on,omitzero"` // 开关打开、关上时配置里各写什么
	Off     *string `json:"off,omitzero"`
	Group   string  `json:"group"`
	Title   string  `json:"title"`
}

// SharedFact 是一项共享开关：打开时这个插件的事实在各机之间收发。
func SharedFact(name string, on bool, title string) Setting {
	value := "false"
	if on {
		value = "true"
	}
	return Setting{
		Key: "aigit-multi.fact." + name, Scope: "repo", Type: "switch", Default: &value,
		On: new("v1:both"), Off: new("off"), Group: "共享", Title: title,
	}
}

// SharedRefresh 配合 SharedFact：后台隔多少秒重新整理一次要发出去的内容。
func SharedRefresh(name, seconds, title string) Setting {
	return Setting{
		Key: "aigit-multi.factRefresh." + name, Scope: "repo", Type: "number",
		Default: &seconds, Group: "共享", Title: title,
	}
}

// SaySettings 回答 settings --json。
func (a *App) SaySettings(settings ...Setting) {
	var lines []string
	for _, s := range settings {
		lines = append(lines, s.Key+"  "+s.Title)
	}
	a.Say(map[string]any{"ok": true, "protocol": 1, "settings": settings}, strings.Join(lines, "\n"))
}
