package main

import (
	"fmt"
	"math"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type rule struct {
	ID        string    `json:"id"`
	Condition condition `json:"condition"`
	Once      bool      `json:"once"`
	Paused    bool      `json:"paused"`
	Plan      plan      `json:"plan"`
	Append    *string   `json:"append"`
	Work      string    `json:"work"`
	By        *string   `json:"by"`
	Count     uint64    `json:"count"`
	LastCard  *string   `json:"last_card"`
	LastAt    *int64    `json:"last_at"`
	Seen      []string  `json:"seen"`
}

func (w *rule) active() bool { return !w.Paused && !(w.Once && w.Count > 0) }
func (w *rule) summary() object {
	row := asObject(w)
	delete(row, "seen")
	row["active"] = w.active()
	return row
}

func (w *rule) record(c *card) {
	o := c.Watch
	w.Count = o.Number
	w.LastCard = &c.ID
	w.LastAt = &o.At
	cond := &w.Condition
	if cond.Kind == "clock" && cond.Every != nil {
		// 保持原来的起始点，只取当前时间之后的第一班。
		step := uint64(*cond.Every)
		delay := int64(step - (uint64(o.At)-uint64(*cond.At))%step)
		if o.At > math.MaxInt64-delay {
			w.Paused = true
		} else {
			cond.At = ptr(o.At + delay)
		}
	} else {
		w.Seen = sortedUnique(append(w.Seen, o.Key))
	}
}

func (r repository) rulesPath() string { return filepath.Join(r.root, "watch", "rules.json") }
func (r repository) rules() ([]*rule, error) {
	var rules []*rule
	err := readJSON(r.rulesPath(), &rules)
	if os.IsNotExist(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	for _, w := range rules {
		if w == nil || !w.Condition.valid() {
			return nil, kit.Errorf("json", "未知或不完整的自动派工条件")
		}
	}
	return rules, nil
}

func (r repository) saveRules(rules []*rule) error {
	return kit.WriteFileAtomic(r.rulesPath(), encode(rules), true)
}

func listRules(app *kit.App, rules []*rule) {
	var lines []string
	var rows []object
	for _, w := range rules {
		status := "监听中"
		if w.Paused {
			status = "暂停"
		} else if !w.active() {
			status = "已结束"
		}
		lines = append(lines, fmt.Sprintf("%s %s %s · %s · 已开 %d 张，最近 %s", w.ID, status, w.Plan.headline(), w.Condition.label(), w.Count, *first(w.LastCard, ptr("无"))))
		rows = append(rows, w.summary())
	}
	if len(lines) == 0 {
		lines = append(lines, "还没有自动派工规则")
	}
	app.Say(object{"ok": true, "rules": rows}, strings.Join(lines, "\n"))
}

func (r repository) buildRule(a *action, rules []*rule) (*rule, error) {
	p := a.plan
	if p.headline() == "" || p.To == nil && a.appendTo == nil {
		return nil, kit.Errorf("usage", "需要 --goal 和派工配置 --to、--model、--effort，或指定 --append")
	}
	cs, err := r.load(true)
	if err != nil {
		return nil, err
	}
	if err = cs.references(&p); err != nil {
		return nil, err
	}
	if a.appendTo != nil {
		probe := p
		if err = cs.prepareAppend(*a.appendTo, &probe); err != nil {
			return nil, err
		}
		if err = r.check(&probe); err != nil {
			return nil, err
		}
		c, err := cs.find(*a.appendTo)
		if err != nil {
			return nil, err
		}
		a.appendTo = &c.ID
	} else if err = r.check(&p); err != nil {
		return nil, err
	}
	cond, err := a.options.resolve(cs)
	if err != nil {
		return nil, err
	}
	id := cs.id()
	for slices.ContainsFunc(rules, func(w *rule) bool { return w.ID == id }) {
		id = cs.id()
	}
	w := &rule{ID: id, Condition: cond, Once: a.options.once || cond.single(), Plan: p, Append: a.appendTo, Work: r.work, By: r.agent()}
	if cond.Kind == "completed" && *cond.Card == "*" {
		for _, c := range cs.items {
			if c.Reason == done && c.Watch == nil {
				w.Seen = append(w.Seen, c.ID)
			}
		}
		w.Seen = sortedUnique(w.Seen)
	}
	return w, nil
}

func (r repository) watch(app *kit.App, a *action) error {
	r.work = r.git.WorkTree
	switch a.name {
	case "watch ls":
		rules, err := r.rules()
		if err != nil {
			return err
		}
		listRules(app, rules)
		return nil
	case "watch check":
		r.work = r.git.CommonDir
		return r.tick(app)
	case "watch new":
		if r.work == "" {
			return kit.Errorf("not_a_worktree", "请在工作目录里设置自动派工")
		}
		if err := r.expand(&a.plan); err != nil {
			return err
		}
		if _, err := a.plan.vet(r.work); err != nil {
			return err
		}
	}
	w, line, err := r.editRule(a)
	if err != nil {
		return err
	}
	answer := object{"ok": true, "rule": w.summary()}
	if w.active() && a.name != "watch drop" && !r.daemonRunning() {
		hint := "要自动检查，请在本仓库运行 aigit daemon install"
		answer["hint"] = hint
		line += "\n" + hint
	}
	app.Say(answer, line)
	return nil
}

func (r repository) editRule(a *action) (*rule, string, error) {
	if err := os.MkdirAll(r.root, 0777); err != nil {
		return nil, "", err
	}
	lock, err := r.lock()
	if err != nil {
		return nil, "", err
	}
	defer lock.Unlock()
	rules, err := r.rules()
	if err != nil {
		return nil, "", err
	}
	var w *rule
	var line string
	if a.name == "watch new" {
		w, err = r.buildRule(a, rules)
		if err != nil {
			return nil, "", err
		}
		rules = append(rules, w)
		mode := "持续监听"
		if w.Once {
			mode = "一次"
		}
		line = w.ID + " 已登记 · " + w.Condition.label() + " · " + mode
	} else {
		i := slices.IndexFunc(rules, func(w *rule) bool { return w.ID == a.id() })
		if i < 0 {
			return nil, "", kit.Errorf("not_found", "找不到这条规则")
		}
		w = rules[i]
		if a.name == "watch drop" {
			rules = slices.Delete(rules, i, i+1)
			line = "已删除规则 " + w.ID
		} else {
			if w.Once && w.Count > 0 {
				return nil, "", kit.Errorf("closed", "这条一次性规则已执行")
			}
			w.Paused = a.name == "watch stop"
			line = "已恢复 " + w.ID
			if w.Paused {
				line = "已暂停 " + w.ID
			}
		}
	}
	return w, line, r.saveRules(rules)
}
