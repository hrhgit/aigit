package main

import (
	"fmt"
	"os"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

var points = []kit.Point{kit.Status}

func (r *repo) register(install bool) error {
	text := "已登记目录线状态"
	if !install {
		all, err := r.experiments()
		if err != nil {
			return err
		}
		var active []string
		for _, e := range all {
			if e.Outcome == nil {
				active = append(active, e.ID+"  "+e.first().Dir)
			}
		}
		if len(active) > 0 {
			return failure("experiment_active", "仍有进行中的实验", active)
		}
		text = "已撤掉目录线状态登记"
	}
	result, err := r.SetPoints("line", points, install)
	if err != nil {
		return err
	}
	r.app.Say(result, text)
	return nil
}
func (r *repo) held(dir, key string) (bool, error) {
	if info, err := os.Stat(dir); err != nil || !info.IsDir() {
		return false, nil
	}
	var reply struct {
		Holds []struct {
			Key string `json:"key"`
		} `json:"holds"`
	}
	if err := kit.Aigit(dir, &reply, "hold", "--list", "--json"); err != nil {
		return false, err
	}
	for _, hold := range reply.Holds {
		if hold.Key == key {
			return true, nil
		}
	}
	return false, nil
}
func (r *repo) warn(e *experiment, v version, kind string) (bool, error) {
	old := e.warned[kind]
	if old == v.Commit {
		return false, nil
	}
	if old == "" {
		old = strings.Repeat("0", len(v.Commit))
	}
	ref := e.ref(kind)
	_, err := r.Run(nil, "update-ref", ref, v.Commit, old)
	if err == nil {
		return true, nil
	}
	current, readErr := r.ReadRef(ref)
	if readErr != nil {
		return false, readErr
	}
	if value(current) == v.Commit {
		return false, nil
	}
	return false, err
}
func (r *repo) status() error {
	reg, err := r.CheckPoints("line", points, "")
	if err != nil {
		return err
	}
	all, err := r.experiments()
	if err != nil {
		return err
	}
	now := time.Now().Unix()
	var alarms, active []map[string]any
	var text []string
	for _, e := range all {
		if e.Outcome != nil {
			continue
		}
		first, latest := e.first(), e.last()
		held, err := r.held(first.Dir, e.hold())
		if err != nil {
			return err
		}
		const staleAfter = 3 * 24 * 60 * 60
		stale := now-latest.Time >= staleAfter
		active = append(active, map[string]any{"kind": "experiment_active", "id": e.ID, "dir": first.Dir, "latest": latest.Number, "held": held, "stale": stale})
		text = append(text, fmt.Sprintf("%s 进行中  %s  第 %d 版", e.ID, first.Dir, latest.Number))
		if !held {
			warn, err := r.warn(e, first, "warn-missing")
			if err != nil {
				return err
			}
			if warn {
				message := fmt.Sprintf("实验 %s 的占位已消失。用 aigit hold %s --for 31536000 继续，或用 aigit line try end --none 结束", e.ID, e.hold())
				alarms = append(alarms, map[string]any{"kind": "experiment_hold_missing", "dir": first.Dir, "text": message, "since": now})
				text = append(text, message)
			}
		}
		if stale {
			warn, err := r.warn(e, latest, "warn-stale")
			if err != nil {
				return err
			}
			if warn {
				message := fmt.Sprintf("实验 %s 已 3 天没有新版本。用 aigit line try save 继续，或用 aigit line try end <版号> 选择一版，或用 aigit line try end --none 放弃", e.ID)
				alarms = append(alarms, map[string]any{"kind": "experiment_stale", "dir": first.Dir, "text": message, "since": latest.Time + staleAfter})
				text = append(text, message)
			}
		}
	}
	if len(text) == 0 {
		text = append(text, "没有进行中的实验")
	}
	r.app.Say(map[string]any{"ok": true, "installed": reg.Complete, "alarms": alarms, "notifications": active}, strings.Join(text, "\n"))
	return nil
}
