package main

import (
	"bytes"
	"cmp"
	"maps"
	"os"
	"slices"
	"strconv"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (cs *cards) inbox(me string) map[string]request {
	requests := map[string]request{}
	collect := func(m mail) {
		for key, req := range m.Requests {
			if req.Machine == me {
				requests[key] = req
			}
		}
	}
	for _, id := range slices.Sorted(maps.Keys(cs.mail)) {
		collect(cs.mail[id])
	}
	collect(cs.outgoing.mail)
	return requests
}

// 同一轮先处理换机，后来的停止请求沿交接记录继续转送。
func requestOrder(requests map[string]request) []string {
	keys := slices.Sorted(maps.Keys(requests))
	slices.SortStableFunc(keys, func(a, b string) int {
		x, y := requests[a], requests[b]
		if x.Order != y.Order {
			return cmp.Compare(x.Order, y.Order)
		}
		if x.Operation.Op == "move" && y.Operation.Op != "move" {
			return -1
		}
		if y.Operation.Op == "move" && x.Operation.Op != "move" {
			return 1
		}
		return 0
	})
	return keys
}

func (cs *cards) receiveRequests(me string, h *history) ([]string, bool, error) {
	b := &cs.outgoing
	changed := cs.acknowledge()
	requests := cs.inbox(me)
	answers := map[string]object{}
	reads := recentBatches{}
	var drop []string
	manual := false
	for _, key := range requestOrder(requests) {
		req := requests[key]
		op := req.Operation.Op
		if op != "read" && b.Answers[key] != nil {
			answers[key] = b.Answers[key]
			continue
		}
		c := cs.localCard(req.Card)
		if c == nil {
			continue
		}
		if op == "stop" {
			if done, ok := b.Settled[key]; ok {
				answers[key] = done.Response
				continue
			}
			if on, order, ok := c.stopDestination(req.Generation, req.Order); ok {
				if _, sent := b.Requests[key]; !sent {
					req.Machine = on
					req.Generation = c.Generation
					req.Order = order
					b.Requests[key] = req
					changed = true
				}
				continue
			}
		}
		if reply := c.MoveResults[key]; reply != nil {
			answers[key] = reply
			continue
		}
		if c.Moving != nil && c.Moving.Key == key {
			continue
		}
		answer, err := cs.applyRequest(c, h, me, key, req, reads)
		if err != nil {
			answers[key] = failure(err)
			continue
		}
		if op != "read" {
			changed = true
		}
		if op == "drop" {
			drop = append(drop, c.ID)
		}
		if op == "done" && c.awaiting() {
			manual = true
		}
		if answer != nil {
			answers[key] = answer
		}
	}
	versions := reads.resolve(cs.work, b, answers)
	versionsChanged := !maps.Equal(versions, b.RecentVersions)
	b.RecentVersions = versions
	if manual {
		if err := cs.finishManual(h); err != nil {
			return nil, false, err
		}
	}
	advanced, err := cs.advanceMoves(me)
	if err != nil {
		return nil, false, err
	}
	changed = changed || advanced
	for key, q := range requests {
		if c := cs.localCard(q.Card); c != nil && c.MoveResults[key] != nil {
			answers[key] = c.MoveResults[key]
		}
	}
	if !bytes.Equal(encode(answers), encode(b.Answers)) {
		b.Answers = answers
		changed = true
	}
	for key := range requests {
		req, ok := b.Requests[key]
		if reply := b.Answers[key]; reply != nil && ok {
			delete(b.Requests, key)
			b.Settled[key] = settled{req, reply}
			changed = true
		}
	}
	if changed || versionsChanged {
		err = b.save(cs.root)
	}
	return drop, changed, err
}

func (cs *cards) applyRequest(c *card, h *history, me, key string, q request, reads recentBatches) (object, error) {
	if c.Generation != q.Generation || c.On != nil {
		return nil, kit.Errorf("moved", "执行机器已经更换")
	}
	op := q.Operation
	if op.Op == "read" {
		return h.readDetails(c, op, key, reads)
	}
	if c.State == closed {
		return nil, kit.Errorf("closed", "任务已经结束")
	}
	if c.ordered() != q.Order {
		return nil, kit.Errorf("changed", "卡上已有更新的指令")
	}
	if !equal(q.Seen, op.seen(c)) {
		return nil, kit.Errorf("changed", "任务卡内容或执行轮次已变，请重新查看后再操作")
	}
	if op.Op == "move" {
		if *op.On == me {
			return nil, kit.Errorf("same_machine", "已经在这台机器上")
		}
		if !c.here() {
			return nil, kit.Errorf("not_dispatched", "只能转交还在本机派工的卡")
		}
		if err := cs.requireDrafts(me, *op.On); err != nil {
			return nil, err
		}
		return nil, cs.beginMove(c, key, *op.On, op.Destination)
	}
	next := *c
	note, err := cs.apply(&next, op, nil)
	if err != nil {
		return nil, err
	}
	answer := object{"ok": true, "state": next.label(), "generation": next.Generation}
	if note != "" {
		answer["note"] = note
	}
	next.rememberResult(key, answer)
	if err = next.save(cs.root); err != nil {
		return nil, err
	}
	*c = next
	cs.collected = false
	return answer, nil
}

func (h *history) readDetails(c *card, op operation, key string, reads recentBatches) (object, error) {
	data := object{"ok": true}
	if op.Full {
		row := h.detail(c)
		for _, k := range []string{"requests", "reply", "turns_available", "actual", "title", "goal", "result", "lessons", "left", "plan", "bounds", "files", "tests", "alters", "done_when"} {
			data[k] = row[k]
		}
	}
	if op.Log {
		if c.Log == nil {
			return nil, kit.Errorf("no_log", "尚未生成派工日志")
		}
		content, err := os.ReadFile(*c.Log)
		if err != nil {
			return nil, kit.SystemError(err)
		}
		data["log_text"] = strings.ToValidUTF8(string(content), "�")
	}
	if op.Recent != nil {
		if c.machine != nil || c.away() {
			return nil, kit.Errorf("remote", "会话在别的机器上，这里读不到它的记录")
		}
		host, session, ok := strings.Cut(value(h.worker(c)), "/")
		if !ok || host == "" || strings.TrimSpace(session) == "" {
			return nil, kit.Errorf("no_session", "还不知道是哪个会话在做这张卡")
		}
		if reads != nil {
			reads.add(host, session, *op.Recent, key)
			return data, nil
		}
		reply, err := command(h.work, "agent", "recent", host+"/"+session, "--last", strconv.Itoa(*op.Recent))
		if err != nil {
			return nil, kit.Errorf("recent", "读不到会话记录：%v", err)
		}
		data["recent"] = reply["recent"]
	}
	return data, nil
}

func (cs *cards) details(h *history, w *card, op operation, row object) error {
	if w.unavailable || !op.Log && !op.Full && op.Recent == nil {
		return nil
	}
	var data object
	if machine := first(w.machine, w.On); machine != nil {
		if host, id, ok := strings.Cut(value(w.Agent), "/"); ok && op.Recent != nil {
			reply, err := command(cs.work, "message", "recent", host, id, "--on", *machine, "--last", strconv.Itoa(*op.Recent))
			if _, ok := reply["recent"].([]any); err == nil && ok {
				row["recent"] = reply["recent"]
				row["snapshot_at"] = reply["snapshot_at"]
				op.Recent = nil
			}
		}
		if !op.Log && !op.Full && op.Recent == nil {
			return nil
		}
		lock, err := cs.lock()
		if err != nil {
			return err
		}
		defer lock.Unlock()
		box, err := cs.outbox()
		if err != nil {
			return err
		}
		key, added := box.queue(w, *machine, op)
		if added {
			if err := box.save(cs.root); err != nil {
				return err
			}
		}
		row["details_request"] = key
		data = cs.answer(*machine, key)
		row["details_pending"] = data == nil
		if data == nil {
			fresh, err := cs.load(true)
			if err != nil {
				return err
			}
			h.invalidate()
			if err = h.collect(fresh); err != nil {
				return err
			}
			_, err = fresh.publish()
			return err
		}
		if data["ok"] != true {
			row["details_error"] = data
			return nil
		}
	} else {
		var err error
		data, err = h.readDetails(w, op, "", nil)
		if err != nil {
			return err
		}
	}
	for key, v := range data {
		if key != "ok" {
			row[key] = v
		}
	}
	return nil
}
