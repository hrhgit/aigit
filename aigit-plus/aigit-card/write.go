package main

import (
	"fmt"
	"os"
	"strings"
	"sync"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 询问目标机和宿主可能会等待外部命令。先在锁外核对，再用派工版本确认续做对象。
func (r repository) preflight(a *action) (note, revision string, err error) {
	if a.name == "new" && a.plan.assigns() {
		if err = r.expand(&a.plan); err != nil {
			return
		}
		note, err = a.plan.vet(r.work)
		return
	}
	if a.name != "move" && a.op.Settings == nil {
		return
	}
	cs, err := r.load(true)
	if err != nil {
		return "", "", err
	}
	c, err := cs.find(a.id())
	if err != nil {
		return "", "", err
	}
	w := cs.worker(c)
	if a.name == "move" {
		note, err = r.prepareMove(w, &a.op)
	} else if w.here() {
		note, err = a.op.Settings.prepare(w)
		revision = w.dispatchRevision()
	}
	return
}

func (r repository) write(app *kit.App, a *action, h *history) error {
	by := &caller{execution: agentEnv("AIGIT_CARD_EXECUTION"), dir: r.work, agent: r.agent(), explicit: len(a.ids) > 0}
	vetted, revision, err := r.preflight(a)
	if err != nil {
		return err
	}
	if err = os.MkdirAll(r.root, 0777); err != nil {
		return err
	}
	lock, err := r.lock()
	if err != nil {
		return err
	}
	unlock := sync.OnceFunc(lock.Unlock)
	defer unlock()
	cs, err := r.load(false)
	if err != nil {
		return err
	}
	if err = cs.finishManual(h); err != nil {
		return err
	}
	if err = cs.loadFacts(); err != nil {
		return err
	}
	if by.explicit && a.op.Op != "" {
		if a.name == "stop" && a.op.Blocked != nil && by.execution != nil {
			c, err := cs.find(a.id())
			if err != nil {
				return err
			}
			if c.To != nil {
				if err = c.expectExecutor(by.execution, r.work, by.agent); err != nil {
					return err
				}
			}
		}
		if routed, err := cs.route(app, a, h, vetted, unlock); routed || err != nil {
			return err
		}
	}
	answer := cs.answerBase(h)
	c, note, err := cs.change(a, h, by, revision)
	if err != nil {
		return err
	}
	if a.name == "done" {
		if err = cs.finishManual(h); err != nil {
			return err
		}
	}
	if _, err = cs.settle(h); err != nil {
		return err
	}
	if (a.name == "end" || a.name == "retry") && c.Agent == nil {
		if agent := h.worker(c); agent != nil {
			c.Agent = agent
			if err = c.save(r.root); err != nil {
				return err
			}
		}
	}
	cs.updateFacts(h)
	unlock()
	if note == "" {
		note = vetted
	}
	return cs.reportChange(app, a, h, c, answer, note)
}

func (cs *cards) beforeStart(c *card, h *history) (bool, error) {
	received := false
	if c.claiming() {
		me, err := machineID(cs.work)
		if err != nil {
			return false, err
		}
		for _, m := range cs.mail {
			for _, q := range m.Requests {
				if q.Machine == me && q.Card == c.ID && q.Operation.Op == "stop" {
					if _, _, err = cs.receiveRequests(me, h); err != nil {
						return false, err
					}
					received = true
					break
				}
			}
			if received {
				break
			}
		}
	}
	return received, cs.prepare(h)
}

func (cs *cards) change(a *action, h *history, by *caller, revision string) (*card, string, error) {
	if a.name == "new" {
		return cs.create(h, a.plan, a.by, a.replaces, a.appendTo, by.agent, cs.work)
	}
	if a.name == "edit" {
		if err := h.collect(cs); err != nil {
			return nil, "", err
		}
	}
	var c *card
	if by.explicit {
		var err error
		c, err = cs.find(a.id())
		if err != nil {
			return nil, "", err
		}
	} else {
		c = cs.current(by.agent, by.dir)
		if c == nil {
			return nil, "", kit.Errorf("not_found", "当前没有开着的任务卡")
		}
	}
	incoming, received := a.name == "start" && c.claiming(), false
	if a.name == "start" {
		var err error
		received, err = cs.beforeStart(c, h)
		if err != nil {
			return nil, "", err
		}
	}
	if a.op.Settings != nil {
		if revision == "" {
			return nil, "", kit.Errorf("changed", "执行机已变化，请重新核对续做配置")
		}
		if cs.worker(c) != c {
			return nil, "", kit.Errorf("changed", "任务卡执行机已经更换")
		}
		if err := c.expect(revision); err != nil {
			return nil, "", err
		}
		if c.Moving != nil {
			return nil, "", kit.Errorf("changed", "任务卡正在交接，请等执行机确认")
		}
	}
	note, err := cs.writeOne(h, a, c, by)
	if err != nil && incoming && (received || kit.AsError(err).Code != "handoff_waiting") {
		saved, e := cs.load(true)
		if e != nil {
			return nil, "", e
		}
		if e = h.collect(saved); e != nil {
			return nil, "", e
		}
		if _, e = saved.publish(); e != nil {
			return nil, "", e
		}
	}
	return c, note, err
}

func (cs *cards) writeOne(h *history, a *action, c *card, by *caller) (string, error) {
	if c.machine != nil {
		return "", kit.Errorf("remote", "任务卡在 %s 上，只能在来源机器修改", *c.machine)
	}
	switch a.name {
	case "start", "end", "retry", "done":
		if c.To != nil && cs.worker(c) != c {
			return "", kit.Errorf("changed", "任务卡已交给更新的执行轮次")
		}
	}
	if a.expect != nil {
		if err := c.expect(*a.expect); err != nil {
			return "", err
		}
	}
	if a.name == "start" && (!c.here() || !(cs.ready(c) || c.State == active && a.expect != nil)) {
		return "", kit.Errorf("not_queued", "任务卡 %s 还不能在本机开工", c.ID)
	}
	if a.name != "end" {
		if c.State == closed {
			return "", kit.Errorf("closed", "任务卡已经结束，要接着改就发一张带 --follows 的新卡")
		}
		if c.away() {
			return "", kit.Errorf("remote", "任务卡正在别的机器上做，只能在那边修改")
		}
	}
	var note string
	var err error
	switch a.name {
	case "retry":
		err = c.retry(a.wait, a.checkAt, a.orderAt)
	case "start":
		err = cs.start(c, *a.at, a.log, a.fresh, a.syncDir, a.expect != nil)
		if err != nil && c.rejected() {
			if saveErr := c.save(cs.root); saveErr != nil {
				return "", saveErr
			}
		}
	case "end":
		c.end(a.problem, a.drop, a.op.Blocked)
	default:
		next := *c
		note, err = cs.apply(&next, a.op, by)
		if err == nil {
			*c = next
		}
	}
	if err != nil {
		return "", err
	}
	if c.End != nil && c.ClosedAt == nil {
		snap, err := h.snapshot()
		if err != nil {
			return "", err
		}
		c.ClosedAt = snap.boundary(c, *c.End)
	}
	cs.collected = false
	return note, c.save(cs.root)
}

func (cs *cards) reportChange(app *kit.App, a *action, h *history, c *card, answer object, note string) error {
	var drop []string
	if a.name == "drop" {
		drop = []string{c.ID}
	} else if a.name == "new" {
		for _, old := range cs.items {
			if old.machine == nil && old.To != nil && equal(old.ReplacedBy, &c.ID) {
				drop = []string{old.ID}
				break
			}
		}
	}
	told, err := cs.notify(drop)
	if err != nil {
		return err
	}
	lines := []string{fmt.Sprintf("%s %s %s%s%s", c.ID, c.label(), c.headline(), cs.effectiveWait(c).tag(now()), cs.partsTag(c)+c.leftTag())}
	row := h.detail(c)
	answer["card"] = row
	answer["told"] = told
	if a.name == "start" && c.EditPending {
		row["include_updated_plan"] = true
	}
	cs.observe(c, row)
	addNote := func(s string) {
		answer["note"] = s
		lines = append(lines, s)
	}
	if a.name == "stop" || a.name == "drop" {
		for _, t := range told {
			if message, ok := t["message"].(string); ok {
				addNote(message)
				break
			}
		}
	}
	if _, ok := c.reportTarget(); ok && a.name == "new" {
		hint := "暂停或结束时会自动回报，无需另开后台等待。主动取结果用 aigit card show " + c.ID + " --ack。"
		answer["auto_report"] = true
		answer["report_hint"] = hint
		lines = append(lines, hint)
	}
	if hint := goalHint(a.plan, a.by); hint != "" {
		note = strings.TrimPrefix(note+"\n"+hint, "\n")
	}
	if note != "" {
		addNote(note)
	}
	if c.State == active && c.Result != nil {
		addNote("结果已记下。改动落到主干后，这张卡自动结束，不用再处理")
	}
	if a.name == "new" {
		lines = cs.describe(c, false, answer, lines)
	}
	app.Say(answer, strings.Join(lines, "\n"))
	return nil
}
