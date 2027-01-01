package main

import (
	"fmt"
	"slices"
	"strings"
	"unicode/utf8"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func goalHint(p plan, by *string) string {
	goal := strings.TrimSpace(value(p.Goal))
	if by == nil && (strings.Contains(goal, "\n") || utf8.RuneCountInString(goal) > 120) {
		return "目标只写一行就够，列表和提醒里只显示 --title，没写就显示目标的第一行。步骤和背景放 --plan，怎样算做完放 --done-when，可以用 aigit card edit 挪过去"
	}
	return ""
}

func (cs *cards) create(h *history, a *action, agent *string, dir string) (*card, string, error) {
	p := a.plan
	if p.Goal == nil {
		return nil, "", kit.Errorf("usage", "需要 --goal")
	}
	if err := cs.references(&p); err != nil {
		return nil, "", err
	}
	if a.appendTo != nil {
		if err := cs.prepareAppend(*a.appendTo, &p); err != nil {
			return nil, "", err
		}
	}
	if a.paused && p.To == nil {
		return nil, "", kit.Errorf("usage", "--paused 需要指定派工目标或用 --append 追加到派工卡")
	}
	r := cs.repository
	r.work = dir
	if err := r.check(&p); err != nil {
		return nil, "", err
	}
	var old *card
	var err error
	if a.replaces != nil {
		old, err = cs.find(*a.replaces)
		if err != nil {
			return nil, "", err
		}
		w := cs.worker(old)
		if err = w.requireWorker(); err != nil {
			return nil, "", err
		}
		if w.State == closed || old.State == closed {
			return nil, "", kit.Errorf("closed", "任务卡 %s 已经结束，接着它做请用 --follows", old.ID)
		}
	}
	id := cs.id()
	at := now()
	var main string
	var snap *snapshot
	if h == nil && p.To != nil {
		main, err = cs.main()
	} else {
		if h == nil {
			h = &history{repository: r}
		}
		snap, err = h.snapshot()
		if err == nil {
			main = value(snap.Main)
		}
	}
	if err != nil {
		return nil, "", err
	}
	var c *card
	if p.To != nil {
		c = queue(id, p, first(a.by, agent), main)
		c.ByDir = &dir
		if a.paused {
			c.State, c.Reason = paused, stopped
		}
	} else {
		c = newCard(id, p, agent, dir, main, at)
		c.OpenedAt = snap.boundary(c, at)
		if len(p.After) > 0 {
			c.State = waiting
		}
		if prev := cs.current(agent, dir); prev != nil && prev != old && !prev.awaiting() && !prev.unclaimedRun() {
			prev.finish(replaced, nil, nil, nil)
			prev.End = &at
			prev.ClosedAt = snap.boundary(prev, at)
			prev.ReplacedBy = &id
			if err = prev.save(cs.root); err != nil {
				return nil, "", err
			}
		}
	}
	if err = c.save(cs.root); err != nil {
		return nil, "", err
	}
	cs.items = slices.Insert(cs.items, 0, c)
	cs.collected = false
	if old == nil {
		return c, "", nil
	}
	op := operation{Op: "drop", ReplacedBy: &id}
	w := cs.worker(old)
	if machine := first(w.On, w.machine); machine != nil {
		cs.outgoing.queue(w, *machine, op)
		err = cs.outgoing.save(cs.root)
		return c, fmt.Sprintf("关闭旧卡 %s 的请求已发往 %s，尚未生效，用 aigit card show %s 查看", old.ID, short(*machine), old.ID), err
	}
	prev := cs.localCard(old.ID)
	if prev == nil {
		return nil, "", kit.Errorf("not_found", "本机没有任务卡 %s", old.ID)
	}
	if _, err = cs.apply(prev, op, &caller{agent: agent, dir: dir, explicit: true}); err != nil {
		return nil, "", err
	}
	if snap != nil && prev.End != nil {
		prev.ClosedAt = snap.boundary(prev, *prev.End)
	}
	return c, fmt.Sprintf("旧卡 %s 已关闭，由这张接替", old.ID), prev.save(cs.root)
}
