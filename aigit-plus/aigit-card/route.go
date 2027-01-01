package main

import (
	"fmt"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (r repository) prepareMove(w *card, op *operation) (string, error) {
	if err := w.requireWorker(); err != nil {
		return "", err
	}
	if w.State == closed || w.To == nil {
		return "", kit.Errorf("not_dispatched", "只能交接未关闭的派工卡")
	}
	p := w.plan
	value(op.Destination).apply(&p)
	p.On = op.On
	note, err := p.vet(r.work)
	if err != nil {
		return "", err
	}
	me, err := machineID(r.work)
	if err != nil {
		return "", err
	}
	to, err := machine(r.work, *p.On)
	if err != nil {
		return "", err
	}
	op.On = first(to, &me)
	from := *first(w.On, w.machine, &me)
	if from == *op.On {
		return "", kit.Errorf("same_machine", "已经在这台机器上，交接请选择另一台机器")
	}
	return note, r.requireDrafts(from, *op.On)
}

type target struct {
	card    *card
	machine string
}

func (cs *cards) route(app *kit.App, a *action, h *history, by *caller, note string, unlock func()) (bool, error) {
	var targets []target
	var local []*card
	for _, id := range append([]string{a.id()}, a.also...) {
		c, err := cs.find(id)
		if err != nil {
			return false, err
		}
		w := cs.worker(c)
		on := first(w.On, w.machine)
		// 转发会带上接手机的执行号，先核对报告者自己的执行号。本机 done 由 apply 核对。
		report := a.name == "stop" && a.op.Blocked != nil || a.name == "done" && on != nil
		if report && by.execution != nil && w.To != nil {
			if err = w.expectExecutor(by.execution, by.dir, by.agent); err != nil {
				return false, err
			}
		}
		if err = w.requireWorker(); err != nil {
			return false, err
		}
		if w.State == closed || c.State == closed {
			return false, kit.Errorf("closed", "任务卡已关闭")
		}
		if on != nil {
			targets = append(targets, target{c, *on})
		} else {
			local = append(local, c)
		}
	}
	moving := a.name == "move"
	batch := len(a.also) > 0
	if !moving && len(targets) == 0 && !batch {
		return false, nil
	}
	if a.op.Plan != nil {
		if err := cs.references(a.op.Plan); err != nil {
			return false, err
		}
	}
	localMove := moving && len(local) > 0 && cs.worker(local[0]).here()
	if moving && len(local) > 0 {
		me, err := machineID(cs.work)
		if err != nil {
			return false, err
		}
		targets = append(targets, target{local[0], me})
		local = nil
	}
	for _, t := range targets {
		own := (a.name == "stop" || a.name == "drop") && t.card.By != nil && equal(t.card.By, cs.agent())
		if t.card.machine == nil && t.card.On != nil && t.card.OwnStop != own {
			t.card.OwnStop = own
			if err := t.card.save(cs.root); err != nil {
				return false, err
			}
		}
	}
	if err := h.collect(cs); err != nil {
		return false, err
	}
	replies, err := cs.forward(targets, local, a.op)
	if err != nil {
		return false, err
	}
	if localMove {
		if _, _, err = cs.receiveRequests(targets[0].machine, h); err != nil {
			return false, err
		}
		c, err := cs.find(a.id())
		if err != nil {
			return false, err
		}
		reply := replies[0]
		reply["card"] = c.public()
		response := cs.outgoing.Settled[reply["request"].(string)].Response
		reply["pending"] = response == nil
		reply["response"] = nullable(response)
	}
	if batch {
		if _, err = cs.settle(h); err != nil {
			return false, err
		}
	}
	if _, err = cs.publish(); err != nil {
		return false, err
	}
	unlock()
	if localMove || batch {
		if _, err = cs.notify(nil); err != nil {
			return false, err
		}
	}
	return true, a.reportRoute(app, replies, note)
}

func (cs *cards) forward(targets []target, local []*card, op operation) ([]object, error) {
	var replies []object
	dirty := false
	for _, t := range targets {
		key, added := cs.outgoing.queue(cs.worker(t.card), t.machine, op)
		dirty = dirty || added
		response := cs.answer(t.machine, key)
		replies = append(replies, object{"ok": true, "card": t.card.public(), "machine": t.machine, "request": key, "pending": response == nil, "response": nullable(response)})
	}
	if dirty {
		if err := cs.outgoing.save(cs.root); err != nil {
			return nil, err
		}
	}
	for _, c := range local {
		next := *c
		note, err := cs.apply(&next, op, nil)
		if err != nil {
			row := failure(err)
			row["card"] = next.public()
			replies = append(replies, row)
			continue
		}
		if err = next.save(cs.root); err != nil {
			return nil, err
		}
		*c = next
		var hint *string
		if note != "" {
			hint = &note
		}
		replies = append(replies, object{"ok": true, "card": next.public(), "pending": false, "note": hint})
	}
	return replies, nil
}

func (a *action) reportRoute(app *kit.App, replies []object, note string) error {
	if len(a.also) > 0 {
		pending, failed := 0, 0
		for _, row := range replies {
			if row["pending"] == true {
				pending++
			}
			if row["ok"] == false {
				failed++
			}
		}
		app.Say(object{"ok": failed == 0, "operations": replies}, fmt.Sprintf("共 %d 张卡，%d 张已转发、尚未生效，%d 张失败", len(replies), pending, failed))
		return nil
	}
	row := replies[0]
	if note != "" {
		row["note"] = note
	}
	text := "任务卡 " + a.id() + " 已处理"
	if row["pending"] == true {
		text = fmt.Sprintf("任务卡 %s 的请求已发往 %s，尚未生效，等对方答复后用 aigit card show %s 查看", row["card"].(object)["id"], short(row["machine"].(string)), a.id())
	} else if response, ok := row["response"].(object); ok && response["ok"] == false {
		return replyError(response, "handoff", "操作失败")
	}
	app.Say(row, text)
	return nil
}
