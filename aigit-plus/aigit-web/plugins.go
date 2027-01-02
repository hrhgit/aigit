package main

import (
	"bytes"
	"maps"
	"os"
	"path/filepath"
	"reflect"
	"sync"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type plugin struct {
	exe        string
	inspection kit.SnapshotInspection
	result
}

type plugins map[string]plugin

func (s source) pluginNames(cache plugins, full bool) map[string]bool {
	names := map[string]bool{}
	if full {
		for _, name := range []string{"agent", "test", "bigfile", "crosscheck", "mergedriver"} {
			names[name] = true
		}
		listed := s.query("", "plugin", "ls")
		for _, p := range rows(listed.value["plugins"]) {
			if name := str(p["name"]); p["point"] == "status" && name != "web" && name != "" {
				names[name] = true
			}
		}
	} else {
		for name, old := range cache {
			if name == "agent" || name == "card" {
				continue
			}
			if old.inspection.Signature != "" {
				names[name] = true
				continue
			}
			if info, err := os.Stat(filepath.Join(s.git.DataDir(), name, "status-snapshot.json")); err == nil && info.Mode().IsRegular() {
				names[name] = true
			}
		}
	}
	return names
}

func (s source) pluginCommand(name string, cards func() result) result {
	switch name {
	case "agent":
		return s.agentStatus()
	case "bigfile":
		return s.query("", name, "status", "--summary")
	case "card":
		return cards()
	case "dispatch":
		if cards != nil {
			r := cards()
			if _, ok := r.value["sent"].([]any); ok && r.value["installed"] != false {
				return s.query(encode(r.value), name, "status", "--from-card")
			}
		}
	}
	return s.query("", name, "status")
}

func pluginState(r result) result {
	if r.value["installed"] == false && len(rows(r.value["alarms"])) == 0 && len(rows(r.value["held"])) == 0 {
		return result{}
	}
	return r
}

func (s source) refreshPlugins(cache plugins, full bool) bool {
	names := s.pluginNames(cache, full)
	before := len(cache)
	if full {
		maps.DeleteFunc(cache, func(name string, _ plugin) bool { return !names[name] })
	}
	changed := before != len(cache)
	if len(names) == 0 {
		return changed
	}
	locator := s.git.Plugins()
	var cards func() result
	if names["card"] && locator.Find("card") != "" {
		cards = sync.OnceValue(func() result { return s.query("", "card", "status", "--all-machines") })
	}
	var group sync.WaitGroup
	pending := map[string]*plugin{}
	for name := range names {
		p := &plugin{exe: locator.Find(name)}
		if name != "agent" && name != "card" {
			p.inspection = s.git.InspectSnapshot(name, p.exe)
		}
		old := cache[name]
		if !full && p.exe == old.exe && p.inspection.Signature == old.inspection.Signature && bytes.Equal(p.inspection.Answer, old.inspection.Answer) {
			continue
		}
		pending[name] = p
		if p.exe == "" {
			continue
		}
		if p.inspection.Answer != nil {
			v, _ := decodeObject(p.inspection.Answer)
			p.result = pluginState(reply{value: v, ok: v != nil && v["ok"] != false}.checked([]string{name, "status"}))
		} else {
			group.Go(func() { p.result = pluginState(s.pluginCommand(name, cards)) })
		}
	}
	group.Wait()
	for name, p := range pending {
		if old, known := cache[name]; !known || !reflect.DeepEqual(old.result, p.result) {
			changed = true
		}
		cache[name] = *p
	}
	return changed
}
