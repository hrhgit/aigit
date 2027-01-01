package main

import (
	"cmp"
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

type testFailure struct {
	Block      string   `json:"block"`
	State      string   `json:"state"`
	Since      *string  `json:"since_commit" kit:"nullable"`
	TimedOut   bool     `json:"timed_out"`
	Unverified bool     `json:"unverified"`
	Tests      []string `json:"failed_tests"`
	Claimed    bool     `json:"claimed"`
	Keys       []string `json:"keys"`
}

func (r repository) failures() ([]testFailure, error) {
	var reply struct {
		Failures []testFailure `json:"failures"`
	}
	err := kit.Aigit(r.git.CommonDir, &reply, "fix", "status", "--source", "test", "--json")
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

func (cs *cards) failureClaims(failures []testFailure) map[string]bool {
	// 读状态到取得卡锁之间，自动派修或另一条规则可能已经开卡。
	claimed := map[string]bool{}
	if len(failures) > 0 {
		for _, card := range cs.items {
			if card.machine != nil {
				continue
			}
			if card.Message != nil {
				claimed[*card.Message] = true
			}
			for _, key := range card.Claims {
				claimed[key] = true
			}
		}
	}
	return claimed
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
	var failures []testFailure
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
	claimed := cs.failureClaims(failures)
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
			if slices.ContainsFunc(e.claims, func(k string) bool { return claimed[k] }) {
				continue
			}
			p := w.Plan
			p.Claims = e.claims
			p.Watch = &origin{Rule: w.ID, Number: w.Count + 1, Key: e.key, Reason: e.reason, At: at}
			c, _, err := cs.create(nil, &action{plan: p, by: w.By, appendTo: w.Append}, nil, w.Work)
			if err != nil {
				problems = append(problems, fmt.Sprintf("规则 %s：%v", w.ID, err))
				break
			}
			w.record(c)
			for _, key := range e.claims {
				claimed[key] = true
			}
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
