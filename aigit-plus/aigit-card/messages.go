package main

import (
	"slices"
	"strings"
	"sync"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (r repository) requireDispatch(ids, stop []string) error {
	replies, err := r.sendReady(ids, stop)
	if err != nil {
		return err
	}
	for _, reply := range replies {
		if reply["name"] == "dispatch" {
			if reply["ok"] == true {
				return nil
			}
			return replyError(reply, "dispatch", "派工程序没有确认操作")
		}
	}
	return kit.Errorf("no_dispatcher", "派工程序没有接下插话请求")
}

func replyError(row object, code, text string) error {
	if c, ok := row["error"].(string); ok {
		code = c
	}
	if msg, ok := row["message"].(string); ok {
		text = msg
	}
	return kit.Errorf(code, "%s", text)
}

func (r repository) interrupt(observed *card, agent, text string, key *string) (object, error) {
	if strings.TrimSpace(text) == "" {
		return nil, kit.Errorf("usage", "插话内容不能为空")
	}
	if observed.State != active || observed.Moving != nil {
		return nil, kit.Errorf("no_active_turn", "这张卡当前没有可插话的执行轮次")
	}
	vals, err := r.git.ConfigAll("aigit-card.ready.dispatch", true)
	if err != nil {
		return nil, err
	}
	if len(vals) == 0 || vals[len(vals)-1] != "v1" {
		return nil, kit.Errorf("steer_unsupported", "本机没有启用派工，无法停下这个会话")
	}
	id := observed.ID
	var rev string
	err = r.updateCard(id, func(c *card) (bool, error) {
		if err := c.expect(observed.dispatchRevision()); err != nil {
			return false, err
		}
		if err := c.expectExecutor(observed.Execution, observed.Dir, &agent); err != nil {
			return false, err
		}
		c.Agent = &agent
		c.pause(stopped, nil)
		c.ReportPending = false
		rev = c.dispatchRevision()
		return true, nil
	})
	if err != nil {
		return nil, err
	}
	if err = r.requireDispatch(nil, []string{id}); err != nil {
		return nil, err
	}
	if running, err := r.running(observed); err != nil {
		return nil, err
	} else if running {
		return nil, kit.Errorf("still_running", "任务卡 %s 尚未停下，消息未发送", id)
	}
	answer := object{"ok": true, "card": id, "dispatched": true, "interrupted": observed.Execution}
	err = r.updateCard(id, func(c *card) (bool, error) {
		if err := c.expect(rev); err != nil {
			return false, err
		}
		c.ResumeOnly = true
		c.resume(&text)
		if key != nil {
			c.rememberResult("steer:"+*key, answer)
		}
		return true, nil
	})
	if err != nil {
		return nil, err
	}
	return answer, r.requireDispatch([]string{id}, nil)
}

func (cs *cards) say(h *history, id, text string) (object, error) {
	c, err := cs.find(id)
	if err != nil {
		return nil, err
	}
	w := cs.worker(c)
	if err = w.requireWorker(); err != nil {
		return nil, err
	}
	agent := w.Agent
	if w.machine == nil {
		agent = h.worker(w)
	}
	host, session, ok := strings.Cut(value(agent), "/")
	if !ok {
		return nil, kit.Errorf("no_session", "还没有查到做这张卡的会话")
	}
	var response object
	switch {
	case w.machine != nil:
		response, err = command(cs.work, "message", "send", *w.machine, text, "--to-agent", *agent)
	case w.here() && w.State == active:
		response, err = cs.interrupt(w, *agent, text, nil)
	case w.here():
		response, err = command(w.Dir, "agent", "tell", "--to", session, "--text", text, "--todo", "--key", "card-"+w.ID+"-"+randomID(8))
	default:
		response, err = command(w.Dir, "agent", "steer", host, session, "--text", text)
	}
	return object{"ok": true, "card": w.ID, "machine": w.machine, "agent": agent, "delivery": response}, err
}

func (r repository) followUp(agent string, key *string, text string, steer bool, claims []string) (object, error) {
	lock, err := r.lock()
	if err != nil {
		return nil, err
	}
	defer func() {
		if lock != nil {
			lock.Unlock()
		}
	}()
	cs, err := r.load(false)
	if err != nil {
		return nil, err
	}
	resume := strings.Contains(agent, "/")
	empty := object{"ok": true, "card": nil}
	if steer && resume {
		if key != nil {
			for _, c := range cs.items {
				if equal(c.Agent, &agent) && (equal(c.Message, key) || c.MoveResults["steer:"+*key] != nil) {
					return object{"ok": true, "card": c.ID}, nil
				}
			}
		}
		history := sync.OnceValue(r.history)
		for _, c := range cs.items {
			if c.here() && c.State == active && (equal(c.Agent, &agent) || c.Agent == nil && equal(history().worker(c), &agent)) {
				lock.Unlock()
				lock = nil
				return r.interrupt(c, agent, text, key)
			}
		}
		if key == nil {
			return empty, nil
		}
	}
	if key == nil {
		return nil, kit.Errorf("usage", "追加消息需要 --key")
	}
	id := ""
	for _, c := range cs.items {
		if c.Watch != nil && len(claims) > 0 && slices.ContainsFunc(c.Claims, func(k string) bool { return k == *key || slices.Contains(claims, k) }) {
			return object{"ok": true, "card": c.ID, "watched": true}, nil
		}
		recipient := c.To
		if resume {
			recipient = c.Agent
		}
		if equal(c.Message, key) && equal(recipient, &agent) {
			id = c.ID
			break
		}
	}
	if id == "" {
		id = cs.id()
		p := plan{Goal: &text, To: &agent, Claims: claims}
		var c *card
		if resume {
			for _, prev := range cs.items {
				if equal(prev.Agent, &agent) && prev.here() && prev.Reason == done {
					p.To = prev.To
					p.Model = prev.Model
					p.Effort = prev.Effort
					p.Speed = prev.Speed
					p.Bounds = prev.Bounds
					c = queue(id, p, nil, prev.Main)
					c.Agent = prev.Agent
					c.Dir = prev.Dir
					break
				}
			}
			if c == nil {
				return empty, nil
			}
		} else {
			main, err := r.main()
			if err != nil {
				return nil, err
			}
			c = queue(id, p, nil, main)
		}
		c.Message = key
		if err = c.save(r.root); err != nil {
			return nil, err
		}
		cs.items = append(cs.items, c)
	}
	lock.Unlock()
	lock = nil
	_, err = cs.notifyReady(nil)
	return object{"ok": true, "card": id}, err
}
