package main

import (
	"fmt"
	"io"
	"net"
	"net/http"
	"sync"
	"time"
)

// 只有 refresh 写采集缓存。锁只管交给页面的结果与订阅，跑命令时不持锁。
type hub struct {
	src                       source
	mu                        sync.Mutex
	seq, rev                  int64
	state, work               string
	turns                     []object
	clients                   map[*viewer]bool
	dirty, demand, refreshing bool
	refreshed                 time.Time
	wake, viewing             chan struct{}
}

type viewer struct {
	pending []string
	wake    chan struct{}
}

func notify(ch chan struct{}) {
	select {
	case ch <- struct{}{}:
	default:
	}
}

func newHub(src source, seq int64) *hub {
	loading := encode(object{"ok": true, "loading": true, "seq": seq, "repo": src.dir})
	return &hub{
		src: src, seq: seq, state: loading, work: loading,
		clients: make(map[*viewer]bool), demand: true, refreshed: time.Now(),
		wake: make(chan struct{}, 1), viewing: make(chan struct{}, 1),
	}
}

func (h *hub) health() (int64, int) {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.seq, len(h.clients)
}

func (h *hub) poke() {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.dirty = true
	if len(h.clients) > 0 {
		notify(h.wake)
	}
}

func (h *hub) requestRefresh() {
	if h.dirty || !h.refreshing && len(h.clients) == 0 && time.Since(h.refreshed) >= time.Second {
		h.demand = true
		notify(h.wake)
	}
}

func (h *hub) current(work bool) string {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.requestRefresh()
	if work {
		return h.work
	}
	return h.state
}

func (h *hub) turn(agent, session string, start int64) object {
	h.mu.Lock()
	turns := h.turns
	h.mu.Unlock()
	for _, t := range turns {
		if n, ok := integer(t["start"]); ok && n == start && t["agent"] == agent && t["session"] == session {
			return t
		}
	}
	return nil
}

func (h *hub) broadcast(frame string) {
	for v := range h.clients {
		v.pending = append(v.pending, frame)
		notify(v.wake)
	}
}

func (h *hub) watch() {
	var at int64
	for h.src.ctx.Err() == nil {
		seq, n := h.health()
		if n == 0 {
			select {
			case <-h.viewing:
				continue
			case <-h.src.ctx.Done():
				return
			}
		}
		at = max(at, seq)
		r, err := h.src.run(h.src.ctx, []string{"events", "--since", decimal(at), "--wait", "30"}, "")
		next, ok := integer(r.value["next"])
		if err != nil || !r.ok || !ok {
			select {
			case <-time.After(time.Second):
				continue
			case <-h.src.ctx.Done():
				return
			}
		}
		if next > at {
			at = next
			if seq, _ := h.health(); next > seq {
				h.poke()
			}
		}
	}
}

// 空闲时只有读取缓存或重新连上页面才唤醒。事件连着到达时合在一轮取。
func (h *hub) nextRound(pollAt time.Time) (full, run bool) {
	var settle time.Time
	for h.src.ctx.Err() == nil {
		h.mu.Lock()
		var timer <-chan time.Time
		viewers := len(h.clients) > 0
		due := h.src.cfg.refresh - time.Since(h.refreshed)
		if h.demand || viewers && h.src.cfg.refresh > 0 && due <= 0 || !settle.IsZero() && time.Until(settle) <= 0 {
			h.demand, h.dirty, h.refreshing = false, false, true
			h.mu.Unlock()
			return true, true
		}
		if viewers && h.dirty {
			if settle.IsZero() {
				settle = time.Now().Add(150 * time.Millisecond)
			}
			timer = time.After(time.Until(settle))
		} else if viewers && h.src.cfg.refresh > 0 {
			timer = time.After(min(due, time.Until(pollAt)))
		}
		h.mu.Unlock()
		select {
		case <-h.src.ctx.Done():
			return false, false
		case <-h.wake:
		case <-timer:
			h.mu.Lock()
			poll := len(h.clients) > 0 && !h.demand && !h.dirty && time.Since(h.refreshed) < h.src.cfg.refresh
			if poll {
				h.refreshing = true
			}
			h.mu.Unlock()
			if poll {
				return false, true
			}
		}
	}
	return false, false
}

func (h *hub) refresh(machine *string) {
	cache := newCache(machine)
	var pollAt time.Time
	for {
		full, run := h.nextRound(pollAt)
		if !run {
			return
		}
		// 每轮开始时排下一次快照核对，整理工作记录的时间也算在这一秒里。
		pollAt = time.Now().Add(time.Second)
		if full || h.src.refreshPlugins(cache.plugins, false) {
			h.round(cache, full)
		}
		h.mu.Lock()
		h.refreshing = false
		if full {
			h.refreshed = time.Now()
		}
		h.mu.Unlock()
	}
}

func (h *hub) round(cache *fetchCache, full bool) {
	from, _ := h.health()
	var events []object
	err := h.src.visitEvents(from, nil, func(e object) {
		events = append(events, e)
		seq := number(e["seq"])
		frame := eventFrame(seq, e)
		h.mu.Lock()
		h.seq = seq
		h.broadcast(frame)
		h.mu.Unlock()
	})
	raw := h.src.fetch(cache, full)
	now := time.Now().Unix()
	state := raw.view(now)
	state["seq"], _ = h.health()
	state["repo"] = h.src.dir
	if err != nil {
		state["errors"] = append(rows(state["errors"]), failure("events", err))
	}
	h.publish(state, &cache.lastState, nil, false)
	work := h.src.workSnapshot(&cache.work, raw, state, now, from, events)
	h.publish(work, &cache.lastWork, cache.work.turns.value, true)
}

func (h *hub) publish(value object, previous *string, turns []object, work bool) {
	now := value["time"]
	delete(value, "time")
	comparable := encode(value)
	value["time"] = now
	changed := comparable != *previous
	var text string
	if changed {
		*previous = comparable
		text = encode(value)
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if work {
		h.turns = turns
	}
	if !changed {
		return
	}
	if work {
		h.work = text
		h.rev++
		h.broadcast(workFrame(h.rev))
	} else {
		h.state = text
		h.broadcast(stateFrame(text))
	}
}

func eventFrame(seq int64, e object) string {
	return fmt.Sprintf("id: %d\nevent: aigit\ndata: %s\n\n", seq, encode(e))
}

func stateFrame(text string) string { return "event: state\ndata: " + text + "\n\n" }

func workFrame(rev int64) string { return fmt.Sprintf("event: work\ndata: {\"rev\":%d}\n\n", rev) }

func (h *hub) stream(conn net.Conn, req *http.Request) {
	// 取序号和登记放在同一把锁里，补历史期间来的事件已经排进 pending。
	client := &viewer{wake: make(chan struct{}, 1)}
	h.mu.Lock()
	h.requestRefresh()
	seq, state, rev := h.seq, h.state, h.rev
	h.clients[client] = true
	if len(h.clients) == 1 {
		notify(h.viewing)
		notify(h.wake)
	}
	h.mu.Unlock()
	defer func() { h.mu.Lock(); delete(h.clients, client); h.mu.Unlock() }()
	closed := make(chan struct{})
	go func() { _, _ = io.Copy(io.Discard, conn); close(closed) }()
	send := func(frame string) bool {
		_ = conn.SetWriteDeadline(time.Now().Add(time.Minute))
		_, err := io.WriteString(conn, frame)
		return err == nil
	}
	if !send("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-store\r\nX-Accel-Buffering: no\r\nConnection: keep-alive\r\n\r\nretry: 2000\n\n") {
		return
	}
	since, err := parseInt(req.Header.Get("Last-Event-ID"))
	if err != nil {
		since, err = parseInt(req.URL.Query().Get("since"))
	}
	sent := seq
	if err == nil && since < seq {
		sent = since
		err = h.src.visitEvents(since, &seq, func(e object) { sent = number(e["seq"]); send(eventFrame(sent, e)) })
		if err != nil {
			send("event: gap\ndata: " + encode(object{"since": sent, "message": err.Error()}) + "\n\n")
		}
	}
	if !send(fmt.Sprintf("id: %d\nevent: hello\ndata: {\"seq\":%d}\n\n", sent, sent) + stateFrame(state) + workFrame(rev)) {
		return
	}
	for {
		select {
		case <-closed:
			return
		case <-h.src.ctx.Done():
			return
		case <-time.After(15 * time.Second):
			if !send(": ping\n\n") {
				return
			}
		case <-client.wake:
			h.mu.Lock()
			batch := client.pending
			client.pending = nil
			h.mu.Unlock()
			for _, frame := range batch {
				if !send(frame) {
					return
				}
			}
		}
	}
}
