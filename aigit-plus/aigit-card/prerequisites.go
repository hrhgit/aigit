package main

import (
	"os"
	"slices"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func clean(dir string) bool {
	var row struct {
		Record struct {
			State string `json:"state"`
		} `json:"record"`
	}
	return kit.Aigit(dir, &row, "status", "--record-only", "--json") == nil && row.Record.State == "clean"
}

// 同一个目录可能有几张等待中的卡。只为这一轮读取共用核对结果。
func (cs *cards) manualRecords() map[string]*bool {
	checked := map[string]*bool{}
	for _, c := range cs.items {
		if !c.awaiting() {
			continue
		}
		recorded, ok := checked[c.Dir]
		if !ok {
			if _, err := os.Stat(c.Dir); !os.IsNotExist(err) {
				recorded = ptr(err == nil && clean(c.Dir))
			}
			checked[c.Dir] = recorded
		}
	}
	return checked
}

func (cs *cards) finishManual(h *history) error {
	if !slices.ContainsFunc(cs.items, (*card).awaiting) {
		return nil
	}
	checked := cs.manualRecords()
	for _, c := range cs.items {
		if !c.awaiting() {
			continue
		}
		recorded := checked[c.Dir]
		if recorded != nil && !equal(recorded, c.ManualRecordClean) {
			c.ManualRecordClean = recorded
			if err := c.save(cs.root); err != nil {
				return err
			}
		}
	}
	h.invalidate()
	cs.trunk = nil
	if err := h.changes(cs, true, nil); err != nil {
		return err
	}
	for _, c := range cs.items {
		if !c.awaiting() || c.localDelivery == nil || len(c.pending) > 0 {
			continue
		}
		if !*first(c.ManualRecordClean, ptr(len(*c.localDelivery) > 0)) {
			continue
		}
		c.finish(done, c.Result, c.Lessons, c.Left)
		c.ClosedAt = h.snap.boundary(c, *c.End)
		c.ManualRecordClean = nil
		if err := c.save(cs.root); err != nil {
			return err
		}
		cs.collected = false
	}
	return nil
}

func (cs *cards) previous(id string) *card {
	for _, c := range cs.items {
		if c.ID == id && cs.visible(c) {
			return c
		}
	}
	return nil
}

func (cs *cards) prepare(h *history) error {
	needed, local := false, false
	for _, c := range cs.items {
		if c.State == waiting {
			for _, id := range c.After {
				id, name := cutAfter(id)
				if prev := cs.previous(id); prev != nil && (prev.Reason == done || name != "") {
					needed = true
					w := cs.worker(prev)
					local = local || w.machine == nil && w.On == nil
				}
			}
		}
	}
	if !needed {
		return nil
	}
	if local && !cs.collected {
		if h == nil {
			h = cs.history()
		}
		if err := h.changes(cs, true, nil); err != nil {
			return err
		}
	}
	if cs.trunk == nil {
		main, err := cs.git.Commit(mainRef)
		if err != nil {
			return err
		}
		cs.trunk, err = cs.readTrunk(main)
		return err
	}
	return nil
}

func (cs *cards) prerequisite(ref string) string {
	id, name := cutAfter(ref)
	p := cs.previous(id)
	if p == nil {
		return "waiting"
	}
	// 没标记的模块等整张卡做完。标记过的只看它自己，卡停了或放弃了也不影响已经落地的。
	if name != "" {
		if status := cs.partStatus(p, name); status != "waiting" {
			return status
		}
	}
	if p.Reason == dropped || p.Reason == replaced {
		return string(p.Reason)
	}
	if p.Reason != done {
		return "waiting"
	}
	d := p.deliveryFor(cs.worker(p))
	if d == nil {
		return "waiting"
	}
	return d.status(cs.repository, cs.trunk)
}

func (cs *cards) ready(c *card) bool {
	return c.State == waiting &&
		!c.rejected() &&
		(c.Wait == nil || c.Wait.CheckAt <= now()) &&
		!slices.ContainsFunc(c.After, func(id string) bool { return cs.prerequisite(id) != "ready" })
}

func (cs *cards) wanted(c *card) bool {
	return c.here() && (c.State == active || cs.ready(c)) && cs.worker(c) == c
}

func (cs *cards) transition(c *card) (bool, string) {
	if c.machine != nil || c.On != nil || c.State != waiting {
		return false, ""
	}
	for _, id := range c.After {
		prefix := "前置任务卡 " + id
		switch cs.prerequisite(id) {
		case "dropped":
			return true, prefix + " 已经放弃，请改用其他前置卡或放弃本卡"
		case "replaced":
			return true, prefix + " 已经被替换，请改用其他前置卡或放弃本卡"
		case "parked":
			return true, prefix + " 的落地已被停放，请等放回后继续、改用其他前置卡或放弃本卡"
		case "reverted":
			return true, prefix + " 的落地已被撤回，请重新落地、改用其他前置卡或放弃本卡"
		}
	}
	return c.To == nil && cs.ready(c), ""
}

func (cs *cards) settle(h *history) (bool, error) {
	if err := cs.prepare(h); err != nil {
		return false, err
	}
	changed := false
	for _, c := range cs.items {
		if yes, reason := cs.transition(c); yes {
			if reason != "" {
				c.pause(blocked, &reason)
			} else {
				c.State = active
				c.Wait = nil
			}
			if err := c.save(cs.root); err != nil {
				return false, err
			}
			changed = true
		}
	}
	return changed, nil
}

func (r repository) checked(h *history, remote bool) (*cards, error) {
	return r.checkCards(h, remote, false)
}

func (r repository) checkCards(h *history, remote, reportRecords bool) (*cards, error) {
	cs, err := r.load(false)
	if err != nil {
		return nil, err
	}
	need := slices.ContainsFunc(cs.items, (*card).awaiting)
	hasDeps := slices.ContainsFunc(cs.items, func(c *card) bool { return c.State == waiting && c.On == nil && len(c.After) > 0 })
	if remote || hasDeps {
		if err := cs.loadFacts(); err != nil {
			return nil, err
		}
	}
	// 还有未落地的版本时，查文件也不能收尾。但列表和详情的 JSON
	// 需要当前 manual_record_clean。核对结果有变化时仍在写锁下复查。
	if need {
		if h == nil {
			h = r.history()
		}
		if err = h.changes(cs, true, nil); err != nil {
			return nil, err
		}
		need = slices.ContainsFunc(cs.items, func(c *card) bool {
			return c.awaiting() && (c.ManualRecordClean == nil || c.localDelivery != nil && len(c.pending) == 0)
		})
		if !need && reportRecords {
			checked := cs.manualRecords()
			need = slices.ContainsFunc(cs.items, func(c *card) bool {
				record := checked[c.Dir]
				return c.awaiting() && record != nil && !equal(record, c.ManualRecordClean)
			})
		}
	}
	if !need && hasDeps {
		if err = cs.prepare(h); err != nil {
			return nil, err
		}
		need = slices.ContainsFunc(cs.items, func(c *card) bool {
			yes, _ := cs.transition(c)
			return yes
		})
	}
	if !need {
		if !remote && hasDeps {
			return r.load(false)
		}
		return cs, nil
	}
	if h == nil {
		h = r.history()
	}
	lock, err := r.lock()
	if err != nil {
		return nil, err
	}
	defer lock.Unlock()
	h.invalidate()
	cs, err = r.load(true)
	if err != nil {
		return nil, err
	}
	if err := cs.finishManual(h); err != nil {
		return nil, err
	}
	if _, err := cs.settle(h); err != nil {
		return nil, err
	}
	return r.load(remote)
}
