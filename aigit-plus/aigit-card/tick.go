package main

import (
	"cmp"
	"errors"
	"fmt"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (r repository) tick(app *kit.App) error {
	cs, err := r.checked(nil, true)
	if err != nil {
		return err
	}
	created, checked := cs.checkRules()
	if err = cs.prepare(nil); err != nil {
		return err
	}
	told, err := cs.notify(nil)
	if err != nil {
		return err
	}
	if checked != nil {
		return checked
	}
	if app != nil {
		app.Say(object{"ok": true, "created": created, "told": told}, fmt.Sprintf("已开 %d 张卡 %s", len(created), strings.Join(created, "、")))
	} else if slices.ContainsFunc(told, func(v object) bool { return v["ok"] != true }) {
		return kit.Errorf("dispatch", "派工失败：%s", encode(told))
	}
	return nil
}

func (r repository) failures() ([]object, error) {
	var reply struct {
		Failures []object `json:"failures"`
	}
	err := kit.Aigit(r.git.CommonDir, &reply, "test", "status", "--json")
	var missing *kit.MissingField
	if errors.As(err, &missing) {
		return nil, kit.Errorf("protocol", "测试状态缺少 failures")
	}
	return reply.Failures, err
}

// 卡先落盘，规则随后写。中途退出时从卡上的触发编号补齐规则进度。
func (cs *cards) recoverRules(rules []*rule) bool {
	index := map[string]*rule{}
	for _, w := range rules {
		index[w.ID] = w
	}
	var missing []*card
	for _, c := range cs.items {
		if c.machine == nil && c.Watch != nil {
			if w := index[c.Watch.Rule]; w != nil && w.Count < c.Watch.Number {
				missing = append(missing, c)
			}
		}
	}
	slices.SortFunc(missing, func(a, b *card) int { return cmp.Compare(a.Watch.Number, b.Watch.Number) })
	for _, c := range missing {
		index[c.Watch.Rule].record(c)
	}
	return len(missing) > 0
}

func (cs *cards) checkRules() ([]string, error) {
	before, err := cs.rules()
	if err != nil {
		return nil, err
	}
	if !slices.ContainsFunc(before, (*rule).active) {
		return nil, nil
	}
	tests := map[string]*rule{}
	for _, w := range before {
		if w.active() && w.Condition.Kind == "test_failed" {
			tests[w.ID] = w
		}
	}
	var failures []object
	var testErr error
	if len(tests) > 0 {
		failures, testErr = cs.failures()
	}
	lock, err := cs.lock()
	if err != nil {
		return nil, err
	}
	defer lock.Unlock()
	rules, err := cs.rules()
	if err != nil {
		return nil, err
	}
	fresh, err := cs.load(true)
	if err != nil {
		return nil, err
	}
	*cs = *fresh
	at := now()
	dirty := cs.recoverRules(rules)
	var created, problems []string
	for _, w := range rules {
		if !w.active() {
			continue
		}
		if w.Condition.Kind == "test_failed" {
			prev := tests[w.ID]
			if prev == nil || testErr != nil || prev.Count != w.Count || !slices.Equal(prev.Seen, w.Seen) {
				continue
			}
		}
		size := len(w.Seen)
		events := w.events(cs, failures, at)
		dirty = dirty || size != len(w.Seen)
		for _, e := range events {
			p := w.Plan
			p.Watch = &origin{Rule: w.ID, Number: w.Count + 1, Key: e.key, Reason: e.reason, At: at}
			c, _, err := cs.create(nil, &action{plan: p, by: w.By, appendTo: w.Append}, nil, w.Work)
			if err != nil {
				problems = append(problems, fmt.Sprintf("规则 %s：%v", w.ID, err))
				break
			}
			w.record(c)
			created = append(created, c.ID)
			dirty = true
			if w.Once {
				break
			}
		}
	}
	if dirty {
		r := cs.repository
		r.work = r.git.CommonDir
		h := r.history()
		defer h.invalidate()
		if _, err = cs.settle(h); err != nil {
			return nil, err
		}
		if err = h.collect(cs); err != nil {
			return nil, err
		}
		if _, err = cs.publish(); err != nil {
			return nil, err
		}
		if err = cs.saveRules(rules); err != nil {
			return nil, err
		}
	}
	if testErr != nil {
		return nil, testErr
	}
	if len(problems) > 0 {
		return nil, kit.Errorf("watch", "%s", strings.Join(problems, "\n"))
	}
	return created, nil
}
