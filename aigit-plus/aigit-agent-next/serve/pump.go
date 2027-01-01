package serve

import (
	"context"
	"slices"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/message"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	callWait = 5 * time.Second // 调宿主一次最多多久
	// 宿主要等停下的 hook 退出才真的闲下来，太早叫它会被拒绝。
	settleWait = 300 * time.Millisecond
	// 送出去多久没有回音算查不清。hook 程序要等插件答完才写，给得长些。
	silentOut  = 5 * time.Second
	silentHook = 15 * time.Second
	// 查不清的，会话没动静时隔这么久再查一次。
	retrace = time.Minute
)

// refusedWait 是宿主没收下以后隔多久再试，用完了每次都等最后那么久。
var refusedWait = []time.Duration{300 * time.Millisecond, time.Second, 3 * time.Second, 10 * time.Second, 30 * time.Second, 5 * time.Minute}

// pump 管往一个会话里从外面送话，同一时间只有一个在送。
type pump struct {
	running, again bool
	refused        int   // 连着被拒绝了几次
	last           int64 // 上次看时会话的动静，又动过就重新数
	timer          *time.Timer
	traced         time.Time // 上次查会话记录的时候
}

// nudge 让一个会话名下的话往前走一步，不等它走完。
func (s *Service) nudge(name string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	p := s.pumps[name]
	if p == nil {
		p = &pump{}
		s.pumps[name] = p
	}
	if p.running {
		p.again = true
		return
	}
	p.running = true
	go s.pump(name, p)
}

func (s *Service) pump(name string, p *pump) {
	for {
		var wait time.Duration
		s.guard("pump", func() { wait = s.push(name, p) })
		s.mu.Lock()
		if p.again && s.ctx.Err() == nil {
			p.again = false
			s.mu.Unlock()
			continue
		}
		p.running = false
		if p.timer != nil {
			p.timer.Stop()
			p.timer = nil
		}
		if wait > 0 {
			p.timer = time.AfterFunc(wait, func() { s.nudge(name) })
		}
		s.mu.Unlock()
		return
	}
}

// push 走一步：核对没有回音的，再从外面送该送的。给出过多久再来，0 是等下一件事。
func (s *Service) push(name string, p *pump) time.Duration {
	e := s.known(name)
	if e == nil || !s.mail.Live(name) {
		return 0
	}
	v := e.look()
	if v.last != p.last {
		p.last, p.refused = v.last, 0
	}
	wait := s.verify(v, p)
	if err := s.mail.End(name, func(m message.Message) bool {
		return v.phase == session.Ended || m.Actor != nil && !slices.Contains(v.actors, *m.Actor)
	}); err != nil {
		s.failed(v, err)
		return retrace
	}
	if v.phase == session.Ended || wait > 0 {
		return wait // 上一次还没有结果，不接着送
	}
	if err := s.mail.Ripen(name, message.Moment{Idle: v.phase == session.Idle}); err != nil {
		s.failed(v, err)
		return retrace
	}
	slot := message.Slot{Session: name, Way: message.Interrupt}
	if v.phase == session.Idle {
		slot.Way = message.Wake
		if wait := settleWait - time.Since(v.idleAt); wait > 0 {
			return wait
		}
		if err := s.mail.Calm(name); err != nil {
			s.failed(v, err)
			return retrace
		}
		if reason := v.resting(); reason != "" {
			s.hold(slot, reason)
			return 0
		}
	}
	return s.send(v, slot, p)
}

// resting 是此刻不该从外面叫醒它的原因。
func (v view) resting() string {
	switch {
	case v.halted:
		return message.Halted
	case v.full:
		return message.Streak
	}
	return ""
}

func (s *Service) hold(slot message.Slot, reason string) {
	taken := s.mail.Take(slot)
	var ids []string
	all := make([]*message.Message, len(taken))
	for i := range taken {
		all[i], ids = &taken[i], append(ids, taken[i].ID)
	}
	s.mail.Note(ids, reason, "")
	s.mail.Release(all)
}

func (s *Service) send(v view, slot message.Slot, p *pump) time.Duration {
	die("wake.before")
	try := wire.NewID()
	text, ids, err := s.prepare(slot, try, message.MaxText)
	if err != nil {
		s.failed(v, err)
		return retrace
	}
	if len(ids) == 0 {
		return 0
	}
	die("wake.sending")
	ctx, cancel := context.WithTimeout(s.ctx, callWait)
	defer cancel()
	got := host.Refuse("这家宿主做不到")
	if waker, ok := Hosts[v.host].(host.Waker); ok && slot.Way == message.Wake {
		got = waker.Wake(ctx, v.target, text)
	} else if stopper, ok := Hosts[v.host].(host.Interrupter); ok && slot.Way == message.Interrupt {
		got = stopper.Interrupt(ctx, v.target, text)
	}
	die("wake.called")
	wait := time.Duration(0)
	switch got.Got {
	case host.Took:
		p.refused = 0
		err = s.mail.Confirm(v.name, ids)
	case host.Refused:
		err = s.mail.Refuse(try, ids, got.Why)
		wait = refusedWait[min(p.refused, len(refusedWait)-1)]
		p.refused++
	case host.Silent:
		p.refused = 0
		wait = time.Second
	}
	if err != nil {
		s.failed(v, err)
	}
	die("wake.saved")
	return wait
}

func (s *Service) failed(v view, err error) {
	s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{v.place.Dir}})
}

// verify 去会话记录里查没有回音的那几次。给出还要等多久再查，0 是没有要等的。
func (s *Service) verify(v view, p *pump) (wait time.Duration) {
	tries := map[string][]message.Message{}
	for _, m := range s.mail.List(func(m message.Message) bool {
		return m.To == v.name && (m.State == message.Sending || m.State == message.Unsure)
	}) {
		tries[m.Try.ID] = append(tries[m.Try.ID], m)
	}
	ended := v.phase == session.Ended
	due := time.Since(p.traced) > retrace || v.last > p.traced.UnixMilli()
	for _, all := range tries {
		sent := host.Sent{At: time.UnixMilli(all[0].Try.At), Outside: all[0].Via.Outside()}
		first, limit := silentHook, silentHook
		if sent.Outside {
			first, limit = time.Second, silentOut
		}
		age := time.Since(sent.At)
		sure := all[0].State == message.Unsure
		if !sure && age < first {
			wait = sooner(wait, first-age)
			continue
		}
		if sure && !due && age > limit+time.Second {
			continue // 刚送的多查几次，以后有动静再查
		}
		p.traced = time.Now()
		if !s.trace(v, sent, all, ended, age >= limit) && age < limit {
			wait = sooner(wait, min(2*time.Second, limit-age+50*time.Millisecond))
		}
	}
	return wait
}

func sooner(a, b time.Duration) time.Duration {
	if a == 0 {
		return b
	}
	return min(a, b)
}

// trace 查一次。说得清时 settled 是真的。giveUp 时还说不清就记成查不清。
func (s *Service) trace(v view, sent host.Sent, all []message.Message, ended, giveUp bool) (settled bool) {
	var marks, found, missing []string
	for i := range all {
		marks = append(marks, all[i].Mark())
	}
	var t host.Trace
	err := error(kit.Errorf("no_history", "这家宿主的会话记录读不了"))
	if recorder, ok := Hosts[v.host].(host.Recorder); ok {
		t, err = recorder.Trace(v.target, sent, marks)
	}
	for i := range all {
		if slices.Contains(t.Found, marks[i]) {
			found = append(found, all[i].ID)
		} else {
			missing = append(missing, all[i].ID)
		}
	}
	try := all[0].Try.ID
	problem := s.mail.Confirm(v.name, found)
	switch {
	case problem != nil || len(missing) == 0:
	case err == nil && (t.Settled || ended):
		problem = s.mail.Refuse(try, missing, "会话记录里没有这句话")
	case all[0].State == message.Unsure && v.last > all[0].Since:
		// 会话又有了动静，仍然说不清它收到没有。
		problem = s.mail.Retry(try, missing)
	case giveUp && err != nil:
		problem = s.mail.Doubt(try, missing, err.Error())
	case giveUp:
		problem = s.mail.Doubt(try, missing, "会话记录里还没有，也不能证明没收到")
	default:
		return false
	}
	if problem != nil {
		s.failed(v, problem)
	}
	return true
}

// sweepMail 定时看一遍：过期的、没有回音的、叫不醒的。
func (s *Service) sweepMail() {
	if err := s.mail.Tidy(); err != nil {
		s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error()})
	}
	names := map[string]bool{}
	for _, m := range s.mail.List(func(m message.Message) bool { return !m.State.Over() }) {
		names[m.To] = true
	}
	for name := range names {
		s.mu.Lock()
		p := s.pumps[name]
		waiting := p != nil && p.timer != nil
		s.mu.Unlock()
		if !waiting { // 已经定了什么时候再试的，不提前
			s.nudge(name)
		}
	}
}
