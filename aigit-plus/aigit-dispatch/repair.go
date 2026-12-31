package main

import (
	"encoding/json/v2"
	"os"
	"path/filepath"
	"slices"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type repair struct {
	State    string  `json:"state"`
	Deadline *int64  `json:"deadline"`
	Model    *string `json:"model"`
	Effort   *string `json:"effort"`
	Handoff  *struct {
		Text    string            `json:"text"`
		Joined  []string          `json:"joined"`
		Waiting []string          `json:"waiting"`
		Checked map[string]string `json:"checked" kit:"optional"`
	} `json:"handoff"`
}

func checkDeadline(deadline *int64) error {
	if deadline != nil && time.Now().Unix() >= *deadline {
		return kit.Errorf("repair_timeout", "自动修复超过 10 分钟")
	}
	return nil
}

func (d *dispatch) verify(id string, args ...string) (*repair, error) {
	var answer repair
	err := command(d.git.CommonDir, &answer, append([]string{"test", "repair-check", id}, args...)...)
	return &answer, err
}

func (d *dispatch) startRepair(id string) (*repair, error) {
	r, err := d.verify(id)
	if err != nil {
		return nil, err
	}
	switch r.State {
	case "fixed":
		return nil, nil
	case "abandoned":
		return nil, kit.Errorf("repair_abandoned", "已经放弃交回这项修复")
	case "verifying":
		return nil, kit.Errorf("busy", "修复版本正在复验")
	case "moved":
		return nil, kit.Errorf("busy", "等待新主干的修复检查")
	case "expired":
		return nil, kit.Errorf("repair_timeout", "自动修复超过 10 分钟")
	case "broken":
		if r.Deadline == nil {
			return nil, kit.Errorf("json", "缺少字段 deadline")
		}
		if err := checkDeadline(r.Deadline); err != nil {
			return nil, err
		}
		// 普通派工无需拦截落地，第一次修复启动前才登记。
		plugins, err := d.git.ConfigAll(string(kit.PreLand), true)
		if err != nil {
			return nil, err
		}
		if !slices.Contains(plugins, "dispatch") {
			_, err = d.git.SetPoints("dispatch", []kit.Point{kit.PreLand}, true)
		}
		return r, err
	default:
		return nil, kit.Errorf("repair_unverified", "没有核实原失败仍在主干")
	}
}

type guard struct {
	Dir string `json:"dir"`
	ID  string `json:"id"`
}

func (d *dispatch) marker(dir string) string {
	return filepath.Join(d.root, "repairs", filepath.Base(dir))
}

func (d *dispatch) mark(dir, id string) error {
	data, err := json.Marshal(guard{dir, id})
	if err != nil {
		return err
	}
	return kit.WritePrivateAtomic(d.marker(dir), data)
}

func (d *dispatch) guards() ([]guard, error) {
	root := filepath.Join(d.root, "repairs")
	entries, err := os.ReadDir(root)
	if os.IsNotExist(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	var guards []guard
	for _, entry := range entries {
		data, err := os.ReadFile(filepath.Join(root, entry.Name()))
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return nil, err
		}
		var g guard
		if err := kit.Decode(data, &g); err != nil {
			return nil, err
		}
		guards = append(guards, g)
	}
	return guards, nil
}

type candidate struct {
	Kind   string `json:"kind"`
	Change *struct {
		ID *string `json:"id"`
	} `json:"change"`
	Main   *string `json:"main"`
	Commit *string `json:"candidate"`
}

func (d *dispatch) preLand(app *kit.App) error {
	var entry candidate
	if err := input(&entry); err != nil {
		return err
	}
	answer := map[string]string{"decision": "allow"}
	if entry.Kind == "land" {
		reason, err := d.checkCandidate(entry)
		if err != nil {
			return err
		}
		if reason != "" {
			answer = map[string]string{"decision": "deny", "reason": reason}
		}
	}
	app.JSON = true
	app.Say(answer, "")
	return nil
}

func (d *dispatch) checkCandidate(entry candidate) (string, error) {
	guards, err := d.guards()
	if err != nil || len(guards) == 0 {
		return "", err
	}
	if entry.Change == nil || entry.Change.ID == nil {
		return "", kit.Errorf("repair_protocol", "候选缺少改动号")
	}
	var answer struct {
		Changes []struct {
			Dir *struct {
				Path *string `json:"path"`
			} `json:"dir"`
		} `json:"changes"`
	}
	request := map[string]any{"op": "changes", "ids": []string{*entry.Change.ID}, "with": []string{"dir"}}
	if err := kit.Request(d.git.CommonDir, request, &answer); err != nil {
		return "", err
	}
	if len(answer.Changes) == 0 || answer.Changes[0].Dir == nil || answer.Changes[0].Dir.Path == nil {
		return "", nil
	}
	dir := kit.DirKey(*answer.Changes[0].Dir.Path)
	for _, g := range guards {
		if kit.DirKey(g.Dir) != dir {
			continue
		}
		if entry.Main == nil || entry.Commit == nil {
			return "", kit.Errorf("repair_protocol", "候选缺少主干或提交号")
		}
		r, err := d.verify(g.ID, "--main", *entry.Main, "--candidate", *entry.Commit)
		if err != nil {
			return "", err
		}
		switch r.State {
		case "ready":
			return "", nil
		case "fixed":
			return "主干已经修好，结束这项修复", nil
		case "expired":
			return "自动修复超过 10 分钟", nil
		case "moved":
			return "主干已经前进，须核对当前候选", nil
		case "handed_off":
			return "修复已经交接。运行 aigit test repair-check 查看如何交回修复", nil
		default:
			return "候选还未通过原失败的复验", nil
		}
	}
	return "", nil
}

// 只等本轮实际交出的版本。版本事件可能在 agent 退出后才送到复验方。
func (w *worker) finishRepair() (bool, error) {
	var submitted struct {
		Version *string `json:"carried_version"`
	}
	for {
		if err := w.checkStop(); err != nil {
			return false, err
		}
		r, err := w.verify(w.repairID)
		if err != nil {
			return false, err
		}
		h := r.Handoff
		switch {
		case r.State == "fixed" && h != nil:
			return true, remove(w.marker(w.dir))
		case r.State == "abandoned":
			if err := remove(w.marker(w.dir)); err != nil {
				return false, err
			}
			return false, kit.Errorf("repair_abandoned", "已经放弃交回这项修复")
		case r.State == "verifying":
		case r.State == "broken" && h != nil:
			if !slices.Contains(h.Joined, w.dir) || len(h.Waiting) > 0 {
				return false, nil
			}
			if submitted.Version == nil {
				if err := command(w.dir, &submitted, "publish"); err != nil {
					return false, err
				}
			}
			if submitted.Version == nil || h.Checked[w.dir] == *submitted.Version {
				return false, nil
			}
		default:
			return false, nil
		}
		time.Sleep(time.Second)
	}
}
