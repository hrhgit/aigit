package serve

import (
	"fmt"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/ask"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/message"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	messagesName = "messages.jsonl"

	checkWait = 2 * time.Second // 送之前等发送者多久
)

// view 是会话此刻的样子，抄出来用，不占着锁。
type view struct {
	tags       map[string]string
	name, host string
	seen       bool
	phase      session.Phase
	place      session.Place
	halted     bool
	full       bool // 连着接着做的次数用完了
	idleAt     time.Time
	last       int64
	actors     []string
	target     host.Target
}

func (e *entry) look() view {
	e.mu.Lock()
	defer e.mu.Unlock()
	st := e.st
	name, id, _ := strings.Cut(st.Session, "/")
	return view{
		tags: maps.Clone(st.Tags), name: st.Session, host: name, seen: st.Started != 0, phase: st.Phase, place: st.Place,
		halted: st.Halted, full: st.Pushed >= session.MaxPushes, idleAt: time.UnixMilli(st.IdleAt), last: st.Last,
		actors: keys(st.Actors),
		target: host.Target{Session: id, PID: st.PID, Dir: st.Place.Dir, Address: st.Address},
	}
}

// known 是见过的会话，没见过的是 nil。
func (s *Service) known(name string) *entry {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.sessions[name]
}

// rested 在会话歇够了以后又收到话时，把连着接着做的次数清掉。
func (s *Service) rested(name string) {
	e := s.known(name)
	if e == nil {
		return
	}
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.st.Rested(time.Now().UnixMilli()) {
		_ = s.saveSession(e.st)
	}
}

// openMail 读出全部的话，接上上次停下的地方。
func (s *Service) openMail() error {
	mail, bad, err := message.Open(s.home.Path(messagesName))
	if err != nil {
		return err
	}
	if bad > 0 {
		s.book.Add(crash.Crash{Kind: crash.Data, Error: fmt.Sprintf("消息记录里有 %d 行读不出来，已跳过，原件另存为 %s.bad", bad, messagesName)})
	}
	s.mail = mail
	mail.Start(s.tell)
	files, _ := os.ReadDir(s.home.Acks())
	for _, file := range files {
		id, ok := strings.CutSuffix(file.Name(), ".ok")
		id = strings.TrimSuffix(id, ".no")
		if err := mail.Ack(id, ok); err != nil {
			return err
		}
		if err := s.finishDirect(id, ok); err != nil {
			s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error()})
			continue // 保留宿主回执，下次还能核对。
		}
		_ = os.Remove(filepath.Join(s.home.Acks(), file.Name()))
	}
	return mail.Interrupted()
}

// tell 把一句话的变化记成事件，收件的仓库和发送的仓库各一份。
func (s *Service) tell(m message.Message) {
	kind := map[message.State]event.Type{
		message.Waiting: event.MessageWaiting, message.Delivered: event.MessageDelivered,
		message.Unsure: event.MessageUnsure, message.Dropped: event.MessageDropped,
	}[m.State]
	if m.Steps == 1 && m.State == message.Waiting {
		kind = event.MessageSent
	}
	if kind == "" {
		return // 正在送，马上就有结果
	}
	s.mu.Lock()
	to := s.places[m.To]
	s.mu.Unlock()
	places := []session.Place{to}
	if m.Origin.Repo != to.Repo {
		places = append(places, session.Place{Repo: m.Origin.Repo, Dir: m.Origin.Dir, Cwd: m.Origin.Dir})
	}
	for _, place := range places {
		if place.Repo == "" {
			continue
		}
		r, err := s.open(place)
		if err != nil {
			continue
		}
		var via *string
		if m.Via != nil {
			via = event.Ptr(string(*m.Via))
		}
		data := event.Said{Message: m.ID, From: m.From, Key: m.Key, Need: string(m.Need), State: string(m.State), Via: via, Reason: m.Reason}
		if kind == event.MessageDelivered && m.Try != nil {
			data.Attempt, data.Offered, data.Recipient = m.Try.ID, m.Try.At, to.Repo
		}
		err = r.log.Append(&event.Event{
			V: event.Version, ID: fmt.Sprintf("%s.%d", m.ID, m.Steps), Type: kind, At: m.Since, Session: m.To, Actor: m.Actor,
			Repo: place.Repo, Dir: place.Dir, Cwd: place.Cwd, Cause: &m.From, Can: []string{},
			Data: data,
		})
		if err != nil {
			s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{place.Dir}})
		}
	}
}

// ack 是 hook 程序说写给宿主了没有。
func (s *Service) ack(req *wire.Request) (any, error) {
	var a wire.Ack
	if err := kit.Decode(req.Args, &a); err != nil {
		return nil, err
	}
	die("ack.before")
	to := s.mail.List(func(m message.Message) bool { return m.Try != nil && m.Try.ID == req.ID })
	if err := s.mail.Ack(req.ID, a.OK); err != nil {
		return nil, err
	}
	die("ack.saved")
	if len(to) > 0 {
		if e := s.known(to[0].To); e != nil && !a.OK {
			e.mu.Lock()
			err := s.save(e.st, e.st.Unheard(req.ID, time.Now().UnixMilli()))
			e.mu.Unlock()
			if err != nil {
				return nil, err
			}
		}
		s.nudge(to[0].To)
	}
	if err := s.finishDirect(req.ID, a.OK); err != nil {
		return nil, err
	}
	return struct{}{}, nil
}

// canAsk 确认送之前真的问得到发送者。
func (s *Service) canAsk(from string, origin message.Place) error {
	if origin.Repo == "" {
		return kit.Errorf("no_repo", "这里不是接入 aigit 的仓库，送之前找不到发送者来问")
	}
	_, registry, err := s.at(origin)
	if err != nil {
		return err
	}
	if !registry.CanAsk(from) {
		return kit.Errorf("usage", "送之前要问 %s，可是它没有听 message.check 的规则，也找不到程序 aigit-%s", from, from)
	}
	return nil
}

func (s *Service) at(origin message.Place) (*repo, *ask.Registry, error) {
	place := session.Place{Repo: origin.Repo, Dir: origin.Dir, Cwd: origin.Dir}
	r, err := s.open(place)
	if err != nil {
		return nil, nil, err
	}
	registry, err := s.registry(r, place)
	return r, registry, err
}

// check 送之前同时问各个发送者，留下还要送的。问的时候不占锁。
func (s *Service) check(all []message.Message) []*message.Message {
	var wait sync.WaitGroup
	keep := make([]*message.Message, len(all))
	for i := range all {
		m := &all[i]
		keep[i] = m
		if !m.Check {
			continue
		}
		wait.Go(func() {
			s.guard("check", func() {
				if drop := s.checkOne(m); drop != "" {
					s.mail.Decline(m, drop)
					keep[i] = nil
				}
			})
		})
	}
	wait.Wait()
	return slices.DeleteFunc(keep, func(m *message.Message) bool { return m == nil })
}

func (s *Service) checkOne(m *message.Message) (drop string) {
	const unchecked = "\n（发送时没能核对）"
	r, registry, err := s.at(m.Origin)
	if err != nil {
		m.Text += unchecked
		return ""
	}
	reply, problem := r.asker.Question(s.ctx, registry, m.From, &event.Event{
		V: event.Version, ID: m.ID + ".check", Type: event.MessageCheck, At: time.Now().UnixMilli(), Session: m.To, Actor: m.Actor,
		Repo: m.Origin.Repo, Dir: m.Origin.Dir, Cwd: m.Origin.Dir,
		Can:  []string{event.CanKeep, event.CanDrop, event.CanText},
		Data: event.Checked{Message: m.ID, Key: m.Key, Text: m.Text},
	}, checkWait)
	switch {
	case problem != "":
		kit.LogIn(m.Origin.Dir, kit.LevelWarn, "check", fmt.Sprintf("送之前没能问 %s：%s", m.From, problem))
		m.Text += unchecked
	case reply.Drop != "":
		return reply.Drop
	case reply.Text != "":
		m.Text = reply.Text
	}
	return ""
}

// prepare 挑出能走这条路的，问过发送者，记成正在送。给出要说的整段话，空的是没有可说的。
func (s *Service) prepare(slot message.Slot, try string, room int) (text string, ids []string, err error) {
	taken := s.mail.Take(slot)
	if len(taken) == 0 {
		return "", nil, nil
	}
	all := make([]*message.Message, len(taken))
	for i := range taken {
		all[i] = &taken[i]
	}
	defer s.mail.Release(all)
	_, used, _ := message.Compose(s.check(slices.Clone(taken)), room)
	if len(used) == 0 {
		return "", nil, nil
	}
	if used, err = s.mail.Send(used, slot.Way, try); err != nil {
		return "", nil, err
	}
	text, used, _ = message.Compose(used, room)
	for _, m := range used {
		ids = append(ids, m.ID)
	}
	return text, ids, nil
}

// heard 认出这次报来的内容里有哪些是底座送进去的，不当成用户说的。
func (t *turn) heard() []string {
	ids := message.Marks(t.r.Incoming())
	if len(ids) == 0 {
		return nil
	}
	ours := t.s.mail.List(func(m message.Message) bool {
		return m.To == t.name && slices.Contains(ids, m.ID) && m.Via != nil && m.Via.Outside()
	})
	for _, e := range t.r.Events {
		d, ok := e.Data.(event.Asked)
		if !ok || len(ours) == 0 || d.By == event.ByTask || d.By == event.ByUser && t.r.Heard != "" {
			continue
		}
		e.Data, t.r.Big.Prompt = event.Asked{By: event.BySay}, nil
		e.Cause = &ours[0].From
	}
	confirmed := make([]string, 0, len(ours))
	for _, m := range ours {
		confirmed = append(confirmed, m.ID)
	}
	return confirmed
}

// ripen 看刚发生的事让哪些话到了时候。
func (t *turn) ripen(events []*event.Event) error {
	if !t.s.mail.Live(t.name) {
		return nil
	}
	return t.s.mail.Ripen(t.name, message.Moment{Events: events, Idle: t.s.session(t.name).look().phase == session.Idle})
}

// offer 在这次回答里带上该送的话。used 是别家已经说了的。
func (t *turn) offer(way message.Way, used string) (string, error) {
	if t.late || !t.s.mail.Live(t.name) {
		return "", nil
	}
	room := message.MaxText - utf8.RuneCountInString(used) - 2
	// 断开重问的，照上次那样再说一遍，不另外挑。
	if tried := t.s.mail.Tried(t.id, way); len(tried) > 0 {
		all := make([]*message.Message, len(tried))
		for i := range tried {
			all[i] = &tried[i]
		}
		text, _, rest := message.Compose(all, room)
		var back []string
		for _, m := range rest {
			back = append(back, m.ID)
		}
		t.ack = true
		return text, t.s.mail.Refuse(t.id, back, "这次放不下")
	}
	if t.again && way == message.Continue {
		return "", nil // 上次已经让它停下了
	}
	t.f.set(true)
	defer t.f.set(false)
	busy := t.r.Actor != nil || t.s.session(t.name).look().phase != session.Idle
	die("hook.before")
	text, ids, err := t.s.prepare(message.Slot{Session: t.name, Actor: t.r.Actor, Way: way, Busy: busy}, t.id, room)
	if len(ids) > 0 {
		t.ack = true
		die("hook.sending")
	}
	return text, err
}

// dieAt 让测试在写明的地方杀掉底座。平时不设。
var dieAt = os.Getenv("AIGIT_AGENT_DIE")

func die(where string) {
	if dieAt == "" {
		return
	}
	if at, err := os.ReadFile(dieAt); err != nil || string(at) != where || os.Remove(dieAt) != nil {
		return
	}
	if self, err := os.FindProcess(os.Getpid()); err == nil {
		_ = self.Kill()
	}
	select {}
}

// checkMail 读一遍消息记录，读不了就报错。
func checkMail(home wire.Home) ([]message.Message, error) {
	return message.Peek(home.Path(messagesName))
}
