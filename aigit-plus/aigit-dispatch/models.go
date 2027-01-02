package main

import (
	"encoding/json/v2"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	"runtime"
	"strings"
)

type catalog = map[string]any

const modelFact = "aigit-multi.fact.agent"

func (d *dispatch) refreshModels() error {
	remote, err := d.git.Config("aigit-multi.remote")
	if err != nil || remote == nil {
		return err
	}
	paused, err := d.git.ConfigBool("aigit-multi.paused", false)
	if err != nil || paused {
		return err
	}
	versions, err := d.git.ConfigBool("aigit-multi.versions", true)
	if err != nil || !versions {
		return err
	}
	fact, err := d.git.Config(modelFact)
	if err != nil || fact != nil && *fact == "off" {
		return err
	}
	_, _, err = d.publishModels()
	return err
}

func (d *dispatch) publishModels() (catalog, []byte, error) {
	here := true
	report, err := d.catalog(kit.Machine{Self: &here})
	if err != nil {
		return nil, nil, err
	}
	raw, err := json.Marshal(report, json.Deterministic(true))
	if err != nil {
		return nil, nil, err
	}
	oid, err := d.git.Run(raw, "hash-object", "-w", "--stdin")
	if err != nil {
		return nil, nil, err
	}
	if _, err = d.git.Run(nil, "update-ref", "refs/aigit/facts/agent", strings.TrimSpace(string(oid))); err != nil {
		return nil, nil, err
	}
	fact, err := d.git.ConfigAll(modelFact, true)
	if err != nil {
		return nil, nil, err
	}
	if len(fact) == 0 || fact[len(fact)-1] != "v1:publish" {
		err = d.git.SetConfig(modelFact, "v1:publish")
	}
	return report, raw, err
}

// 多机派工只读指定机器自己发布的模型清单。
func (d *dispatch) models(app *kit.App, args []string, on string, publish bool) error {
	var status struct {
		Machines []kit.Machine `json:"machines"`
	}
	remote, err := d.git.Config("aigit-multi.remote")
	if err != nil {
		return err
	}
	if remote != nil && !publish {
		if err := command(d.cwd, &status, "multi", "machines"); err != nil {
			return err
		}
	}
	var main struct {
		Machine string `json:"machine"`
	}
	if err := kit.Request(d.cwd, catalog{"op": "main"}, &main); err != nil {
		return err
	}
	machines := status.Machines
	here := true
	local := kit.Machine{ID: &main.Machine, Self: &here}
	if publish {
		report, raw, err := d.publishModels()
		if err != nil {
			return err
		}
		app.Say(report, string(raw))
		return nil
	}
	found := false
	for _, m := range machines {
		if kit.Says(m.Self) {
			found = true
		}
	}
	if !found {
		machines = append(machines, local)
	}
	if on != "" {
		m, err := kit.FindMachine(machines, on)
		if err != nil {
			return err
		}
		machines = []kit.Machine{*m}
	}
	reports := []catalog{}
	for _, m := range machines {
		if kit.Says(m.Forgotten) {
			continue
		}
		row, err := d.catalog(m)
		if err != nil {
			if on != "" {
				return err
			}
			row = catalog{"ok": false, "message": err.Error()}
		}
		if len(args) > 0 {
			hosts, _ := row["hosts"].([]any)
			if on == "" {
				row["hosts"] = []any{}
			} else {
				delete(row, "hosts")
				row["ok"] = false
				row["error"] = "host_unavailable"
			}
			for _, h := range hosts {
				if host, ok := h.(catalog); ok && host["agent"] == args[0] {
					if on == "" {
						row["hosts"] = []any{host}
					} else {
						delete(row, "error")
						for k, v := range host {
							row[k] = v
						}
					}
					break
				}
			}
		}
		row["machine"], row["name"], row["self"], row["stale"], row["missing_on_remote"] = m.ID, m.Name, m.Self, m.Stale, m.MissingOnRemote
		reports = append(reports, row)
	}
	result := catalog{"ok": true, "machines": reports}
	if on != "" {
		result = reports[0]
	}
	raw, err := json.Marshal(result)
	if err != nil {
		return err
	}
	app.Say(result, string(raw))
	return nil
}

func (d *dispatch) catalog(m kit.Machine) (catalog, error) {
	var result catalog
	if !kit.Says(m.Self) {
		oid := m.FactOIDs["agent"]
		if oid == nil {
			return nil, kit.Errorf("not_reported", "这台机器尚未上报模型清单")
		}
		data, err := d.git.Run(nil, "cat-file", "blob", *oid)
		if err != nil {
			return nil, err
		}
		if err := kit.Decode(data, &result); err != nil {
			return nil, err
		}
		if result["format"] != float64(1) {
			return nil, kit.Errorf("format", "模型清单格式不符")
		}
		return result, nil
	}
	if err := command(d.cwd, &result, "agent", "models"); err != nil {
		return nil, err
	}
	sessions, err := kit.AgentSessions(d.cwd)
	if err != nil {
		return nil, err
	}
	busy := 0
	for _, s := range sessions {
		if s.Phase != "idle" {
			busy++
		}
	}
	ready, err := d.git.Config("aigit-card.ready.dispatch")
	if err != nil {
		return nil, err
	}
	result["busy"], result["dispatch"], result["format"], result["system"], result["arch"] = busy, ready != nil && *ready == "v1", 1, runtime.GOOS, runtime.GOARCH
	return result, nil
}
