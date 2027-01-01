package main

import (
	"maps"
	"reflect"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (r repository) load(remote bool) (*cards, error) {
	local, err := r.local()
	if err != nil {
		return nil, err
	}
	cs := &cards{localCards: local, mail: map[string]mail{}, appendWorkers: map[string]bool{}}
	if remote {
		err = cs.loadFacts()
	}
	return cs, err
}

func (cs *cards) visible(c *card) bool {
	if c.machine == nil || c.To == nil {
		return true
	}
	for _, other := range cs.items {
		if other.ID != c.ID || other.To == nil || equal(other.machine, c.machine) {
			continue
		}
		if c.AssignedBy == nil && other.AssignedBy == nil && c.Generation == 0 && other.Generation == 0 {
			continue
		}
		if other.machine == nil || other.Generation > c.Generation || other.Generation == c.Generation &&
			(other.On == nil &&
				c.On != nil || (other.On == nil) == (c.On == nil) &&
				*other.machine > *c.machine) {
			return false
		}
	}
	return true
}

func (cs *cards) find(id string) (*card, error) {
	for _, bad := range cs.unreadable {
		if strings.HasPrefix(bad, id) {
			return nil, kit.Errorf("format", "无法读取任务卡 %s，请检查文件和格式版本（需要格式 2）", id)
		}
	}
	var found *card
	var candidates []string
	for _, c := range cs.items {
		if strings.HasPrefix(c.ID, id) && cs.visible(c) {
			found = c
			candidates = append(candidates, c.ID)
		}
	}
	if len(candidates) > 1 {
		return nil, kit.Errorf("ambiguous", "卡号不唯一：%s", strings.Join(candidates, "、"))
	}
	if found == nil {
		return nil, kit.Errorf("not_found", "找不到任务卡 %s", id)
	}
	return found, nil
}

func (cs *cards) localCard(id string) *card {
	for _, c := range cs.items {
		if c.machine == nil && c.ID == id {
			return c
		}
	}
	return nil
}

func (cs *cards) worker(c *card) *card {
	var best *card
	for _, w := range cs.items {
		accepted := c.On != nil &&
			equal(w.machine, c.On) &&
			(w.ID == c.ID &&
				w.Generation >= c.Generation &&
				w.AssignedBy != nil || equal(w.Follows, &c.ID) &&
				w.AssignedBy == nil)
		if !accepted && !(w.ID == c.ID && w.Generation > c.Generation) {
			continue
		}
		if best == nil || w.Generation > best.Generation || w.Generation == best.Generation &&
			(w.On == nil &&
				best.On != nil || (w.On == nil) == (best.On == nil) &&
				w.ordered() >= best.ordered()) {
			best = w
		}
	}
	return first(best, c)
}

func (c *card) requireWorker() error {
	if c.unavailable {
		return kit.Errorf("worker_unavailable", "当前执行机的任务卡事实暂缺，等同步后再操作")
	}
	return nil
}

func (c *card) launchView() any {
	if c.Launch != nil {
		return c.Launch
	}
	why := "not_started"
	if c.State == paused || c.State == closed || c.Execution != nil {
		why = "no_report"
	}
	return object{"confirmed": false, "reason": why}
}

func (cs *cards) observe(c *card, row object) {
	if c.State == waiting {
		var after []string
		for _, id := range c.After {
			if cs.prerequisite(id) != "ready" {
				after = append(after, id)
			}
		}
		row["waiting_for"] = after
	}
	if len(c.Parts) > 0 {
		row["parts"] = cs.partRows(c)
	}
	pending := cs.observeOperations(c, row)
	if c.To == nil {
		return
	}
	w := cs.worker(c)
	machine := first(w.On, w.machine)
	row["worker_machine"] = machine
	if machine == nil && !cs.lookedUp {
		cs.lookedUp = true
		if id, err := machineID(cs.git.CommonDir); err == nil {
			cs.localMachine = &id
		}
	}
	row["execution_machine"] = first(machine, cs.localMachine)
	row["worker_id"] = w.ID
	row["launch"] = w.launchView()
	row["model"] = w.Model
	row["effort"] = w.Effort
	row["speed"] = w.Speed
	row["running"] = w.running
	row["worker_available"] = !w.unavailable
	if c.On != nil {
		row["confirmed"] = !pending &&
			!w.unavailable &&
			w.On == nil &&
			!w.claiming() &&
			!w.older(c) &&
			(c.State != closed || c.State == w.State &&
				c.Reason == w.Reason)
		row["on"] = machine
	}
	if w != c {
		row["actual"] = w.actual
		row["actual_total"] = w.actualTotal
		row["pending"] = w.pending
		row["landed"] = w.landed
		row["live_landings"] = w.live
		row["dir"] = w.Dir
		row["log"] = w.Log
		row["agent"] = w.Agent
		row["last"] = w.last
		row["turns_available"] = false
		if !w.older(c) {
			if w.Wait != nil {
				row["wait"] = w.Wait
			} else {
				delete(row, "wait")
			}
		}
	}
}

func (cs *cards) effectiveWait(c *card) *wait {
	if w := cs.worker(c); !w.older(c) {
		return w.Wait
	}
	return c.Wait
}

func (cs *cards) adopt(me string) (bool, error) {
	incoming := map[string]*card{}
	for _, c := range cs.items {
		if c.machine == nil || c.unavailable || value(c.On) != me || cs.worker(c) != c {
			continue
		}
		if c.State != waiting && !c.pausedAtCreation() {
			continue
		}
		if slices.ContainsFunc(cs.items, func(other *card) bool {
			return other.machine == nil && (other.ID == c.ID && other.Generation >= c.Generation || equal(other.Follows, &c.ID))
		}) {
			continue
		}
		if prev := incoming[c.ID]; prev == nil || prev.Generation < c.Generation {
			incoming[c.ID] = c
		}
	}
	changed := false
	for _, id := range slices.Sorted(maps.Keys(incoming)) {
		src := incoming[id]
		old := cs.localCard(id)
		if old != nil && (old.Moving != nil || old.State == closed || old.On == nil && !old.rejected()) {
			continue
		}
		main, err := cs.main()
		if err != nil {
			return false, err
		}
		c := queue(id, src.plan, src.By, main)
		c.State, c.Reason = src.State, src.Reason
		c.On = nil
		c.Published = src.Published
		c.Lessons = src.Lessons
		c.ReplacedBy = src.ReplacedBy
		c.Generation = src.Generation
		c.Revision = src.Revision
		c.ExecutionResults = src.ExecutionResults
		c.AssignedBy = src.machine
		c.Handoff = src.Handoff
		c.PartsDone = src.PartsDone
		c.ManualRecordClean = src.ManualRecordClean
		c.Message = src.Message
		c.Order = src.Order
		c.Auto = src.Auto
		if old != nil {
			c.ByDir = old.ByDir
			c.MoveResults = old.MoveResults
			c.HandoffReceipts = old.HandoffReceipts
			*old = *c
		} else {
			cs.items = append(cs.items, c)
		}
		if err := c.save(cs.root); err != nil {
			return false, err
		}
		changed = true
	}
	return changed, nil
}

func (c *card) follow(w *card) bool {
	if c.State == closed {
		d := c.deliveryFor(w)
		if c.Handoff == nil && reflect.DeepEqual(d, c.Delivery) {
			return false
		}
		c.Delivery = d
		c.Handoff = nil
		return true
	}
	if c == w {
		return false
	}
	clearHandoff := c.Handoff != nil && (w.Generation > c.Generation || w.State != waiting || w.Dir != "")
	if clearHandoff {
		c.Handoff = nil
	}
	same := c.State == w.State &&
		c.Reason == w.Reason &&
		equal(c.Result, w.Result) &&
		reflect.DeepEqual(c.Order, w.Order) &&
		reflect.DeepEqual(c.Wait, w.Wait) &&
		c.Start == w.Start &&
		equal(c.End, w.End) &&
		slices.Equal(c.Lessons, w.Lessons) &&
		slices.Equal(c.Left, w.Left) &&
		equal(c.ReplacedBy, w.ReplacedBy) &&
		reflect.DeepEqual(c.ExecutionResults, w.ExecutionResults) &&
		c.Revision == w.Revision &&
		equal(c.To, w.To) &&
		equal(c.Model, w.Model) &&
		equal(c.Effort, w.Effort) &&
		equal(c.Speed, w.Speed) &&
		reflect.DeepEqual(c.PartsDone, w.PartsDone) &&
		reflect.DeepEqual(c.Launch, w.Launch)
	if w.older(c) || same {
		return clearHandoff
	}
	notify := w.State != c.State || w.Reason != c.Reason || !equal(w.Result, c.Result) || w.ordered() != c.ordered()
	c.Order = w.Order
	c.Wait = w.Wait
	c.State = w.State
	c.Reason = w.Reason
	c.Start = w.Start
	c.End = w.End
	c.Result = w.Result
	c.Lessons = w.Lessons
	c.Left = w.Left
	c.ReplacedBy = w.ReplacedBy
	c.ExecutionResults = w.ExecutionResults
	c.Delivery = w.completeDelivery()
	c.PartsDone = w.PartsDone
	c.plan = w.plan
	c.On = first(w.On, w.machine)
	c.Revision = w.Revision
	c.Launch = w.Launch
	if notify {
		c.markReport()
		// 发卡的会话自己停的、放弃的，不用再告诉它一遍。
		if c.OwnStop && (c.Reason == stopped || c.Reason == blocked || c.Reason == dropped) {
			c.ReportPending = false
		}
	}
	if c.State == paused || c.State == closed {
		c.OwnStop = false
	}
	return true
}

func (cs *cards) follow() (bool, error) {
	changed := false
	for _, c := range cs.items {
		if c.machine == nil && c.On != nil && c.Moving == nil && c.follow(cs.worker(c)) {
			if err := c.save(cs.root); err != nil {
				return false, err
			}
			changed = true
		}
	}
	return changed, nil
}
