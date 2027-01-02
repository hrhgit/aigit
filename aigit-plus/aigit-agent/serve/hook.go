package serve

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/ask"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/match"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/message"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/sample"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// maxTries 是同一次 hook 最多让它陪着底座崩几回。再来就只记录不处理。
const maxTries = 3

// hook 处理一次 hook。底座自己出的问题都不挡 agent，记下来就放行。
func (s *Service) hook(req *wire.Request, h wire.Hook, raw []byte) (any, error) {
	adapter := adapterAt(req.Cwd, h.Host)
	if adapter == nil {
		return nil, kit.Errorf("unknown_host", "没有宿主 %s", h.Host)
	}
	place, ok := locate(req.Cwd)
	if !ok {
		// 已经在管的会话临时换到别处，仍算它原来那里的，不然等着的话就送不到了。
		if place, ok = s.before(adapter, raw, h.Env); !ok {
			return wire.HookReply{}, nil
		}
	}
	f := &flight{since: time.Now(), done: make(chan struct{})}
	s.mu.Lock()
	first := s.flights[req.ID]
	if first == nil {
		s.flights[req.ID] = f
	}
	s.mu.Unlock()
	if first != nil {
		// 连接断过，但前一次还在办。等它的结果，不另办一遍。
		<-first.done
		return first.out, nil
	}
	defer func() {
		s.mu.Lock()
		defer s.mu.Unlock()
		delete(s.flights, req.ID)
		close(f.done)
	}()
	r, err := adapter.Read(raw, h.Env)
	if err != nil {
		kit.LogIn(place.Dir, kit.LevelWarn, "payload", err.Error())
		return wire.HookReply{}, nil
	}
	if r == nil {
		return wire.HookReply{}, nil
	}
	// 子线程的工具可在独立目录运行，hook 进程本身仍从父会话目录启动。
	if r.ActorWorker != "" && r.Cwd != req.Cwd && filepath.IsAbs(r.Cwd) {
		if actual, ok := locate(r.Cwd); ok {
			place = actual
		}
	}
	place.Cwd = r.Cwd
	if h.Nested {
		for _, e := range r.Events {
			if tool := e.Tool(); tool != nil {
				tool.Nested = true
				e.Data = *tool
			}
		}
	}
	t := &turn{
		s: s, f: f, r: r, id: req.ID, at: h.At, name: h.Host + "/" + r.Session,
		place: place,
		late:  h.Tries >= maxTries,
	}
	if !t.late && r.Switch && r.Actor == nil && r.PID > 0 {
		for _, entry := range s.entries() {
			entry.mu.Lock()
			st := entry.st
			if st.Session != t.name && strings.HasPrefix(st.Session, h.Host+"/") && st.PID == r.PID && st.Last <= t.at && st.Phase != session.Ended {
				if err := s.save(st, st.Gone(wire.NewID(), t.at)); err != nil {
					entry.mu.Unlock()
					return nil, err
				}
			}
			entry.mu.Unlock()
		}
	}
	reply, err := t.run()
	defer s.nudge(t.name)
	if h.Tries > 0 {
		s.book.Touch(s.born, crash.Hook{
			ID: req.ID, Name: r.Hook, Session: t.name, LostMS: h.LostMS, Passed: t.late, Skipped: t.skipped,
		})
	}
	if err != nil {
		if !errors.Is(err, errBadRepo) {
			s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{place.Dir}})
		}
		return wire.HookReply{}, nil
	}
	out, err := adapter.Write(r, reply)
	if err != nil {
		return nil, err
	}
	if len(out) > 0 && t.direct != nil {
		if err := t.saveDirect(); err != nil {
			s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{place.Dir}})
		} else {
			t.ack = true
		}
	}
	s.record(adapter, r.Session, raw, h.Env)
	f.out = wire.HookReply{Out: string(out), Ack: t.ack}
	die("hook.answered")
	return f.out, nil
}

// before 是一个在管的会话上次所在的地方。
func (s *Service) before(adapter host.Host, raw []byte, env map[string]string) (place session.Place, ok bool) {
	r, err := adapter.Read(raw, env)
	if err != nil || r == nil {
		return place, false
	}
	e := s.known(adapter.Name() + "/" + r.Session)
	if e == nil {
		return place, false
	}
	v := e.look()
	return v.place, v.seen && v.phase != session.Ended
}

// turn 是处理一次 hook 要用到的东西。
type turn struct {
	s       *Service
	f       *flight
	r       *host.Report
	id      string
	at      int64
	name    string
	place   session.Place
	late    bool
	skipped []string // 因为是补记的，没问到的插件
	again   bool     // 断开前已经问完，状态也往前走过了
	ack     bool     // 回答里带了要确认送到的话
	direct  *event.Replied
}

// run 先存盘，再去问，问完按结果接着走。
func (t *turn) run() (host.Answer, error) {
	var none host.Answer
	repo, err := t.s.open(t.place)
	if err != nil {
		return none, err
	}
	registry, err := t.s.registry(repo, t.place)
	if err != nil {
		return none, err
	}
	for _, e := range t.r.Events {
		if tool := e.Tool(); tool != nil {
			t.fill(tool, registry.Wraps, e.Type == event.ToolAsk)
			e.Data = *tool
		}
		if t.late {
			t.skipped = append(t.skipped, registry.Waited(e)...)
		}
	}
	heard := t.heard()
	asks, err := t.arrive()
	if err != nil {
		return none, err
	}
	if err := t.s.mail.Confirm(t.name, heard); err != nil {
		return none, err
	}
	if t.late {
		// 这次不会带话了。上次挑中的没有说出去。
		if err := t.s.mail.Ack(t.id, false); err != nil {
			return none, err
		}
	}
	var all host.Answer
	var textTriggers []uint64
	speaks := false
	for _, e := range asks {
		result := t.ask(repo, registry, e)
		// 插件答这一条时刚说的话，也可能正等着这一条。
		if err := t.ripen([]*event.Event{e}); err != nil {
			return none, err
		}
		var tool *event.Tool
		if len(result.Rewrite) > 0 && t.r.Retool != nil {
			changed, input := t.r.Retool(result.Rewrite)
			t.fill(&changed, registry.Wraps, true)
			tool, all.Rewrite = &changed, input
		}
		all.Deny, all.Continue = result.Deny, clip(result.Continue, e)
		if slices.Contains(e.Can, event.CanContinue) {
			if all.Continue != "" {
				t.direct = &event.Replied{Via: string(message.Continue), Triggers: []uint64{e.Seq}}
			}
			text, err := t.offer(message.Continue, all.Continue)
			if err != nil {
				return none, err
			}
			all.Continue = join(all.Continue, text)
		}
		next, err := t.after(repo, e, session.Verdict{
			Denied: result.Deny != "", Continue: all.Continue != "", Tool: tool,
		})
		if err != nil {
			return none, err
		}
		all.Text = join(all.Text, result.Text)
		if result.Text != "" {
			textTriggers = append(textTriggers, e.Seq)
		}
		if next != nil {
			text := t.ask(repo, registry, next).Text
			if text != "" {
				textTriggers = append(textTriggers, next.Seq)
			}
			all.Text, e = join(all.Text, text), next
			if err := t.ripen([]*event.Event{e}); err != nil {
				return none, err
			}
		}
		all.Text = clip(all.Text, e)
		speaks = result.Deny == "" && slices.Contains(e.Can, event.CanText)
	}
	if speaks {
		if all.Continue == "" && all.Text != "" {
			t.direct = &event.Replied{Via: string(message.Text), Triggers: textTriggers}
		}
		text, err := t.offer(message.Text, all.Text)
		if err != nil {
			return none, err
		}
		all.Text = join(all.Text, text)
	}
	return all, nil
}

// clip 让一次附的话不超过宿主的上限。
func clip(text string, e *event.Event) string {
	return message.Clip(text, message.MaxText, fmt.Sprintf("aigit agent why %d", e.Seq))
}

func join(texts ...string) string {
	return strings.Join(slices.DeleteFunc(texts, func(x string) bool { return x == "" }), "\n\n")
}

// arrive 把这次 hook 记下，看哪些话到了时候，给出接下来要问的。
func (t *turn) arrive() ([]*event.Event, error) {
	made, asks, err := t.record()
	if err != nil {
		return nil, err
	}
	return asks, t.ripen(made)
}

// record 把这次 hook 记进会话和事件。重试的不重算，照记下的给。
func (t *turn) record() (made, asks []*event.Event, err error) {
	entry := t.s.session(t.name)
	entry.mu.Lock()
	defer entry.mu.Unlock()
	if entry.st.Seen(t.id) == nil {
		// 服务亲自启动的会话以进程组为准，通知可能来自组内的另一个进程。
		if entry.child != nil {
			t.r.PID = entry.child.group.PID()
		}
		if err := t.s.save(entry.st, entry.st.Hook(t.id, t.at, t.place, t.r, t.late)); err != nil {
			return nil, nil, err
		}
	}
	done := entry.st.Seen(t.id)
	t.again = done.Finished && len(done.Asks) > 0
	for _, ref := range done.Made {
		repo, err := t.s.open(session.Place{Repo: ref.Repo, Dir: t.place.Dir})
		if err != nil {
			return nil, nil, err
		}
		if e := repo.log.Find(ref.ID); e != nil {
			whole := *e
			whole.Big = t.r.Big
			made = append(made, &whole)
			if slices.Contains(done.Asks, ref) {
				asks = append(asks, &whole)
			}
		}
	}
	return made, asks, nil
}

func (t *turn) ask(repo *repo, registry *ask.Registry, e *event.Event) store.Reply {
	if e.Late || len(registry.Waited(e)) == 0 && len(repo.log.Answers(e.Seq)) == 0 {
		return store.Reply{}
	}
	t.f.set(true)
	defer t.f.set(false)
	repo.behind(t.s.ctx, registry, e)
	return repo.asker.All(t.s.ctx, registry, e).Reply
}

// after 按问完的结果往前走。工具放行了就给出 tool.start，还要再问一次。
func (t *turn) after(repo *repo, asked *event.Event, v session.Verdict) (*event.Event, error) {
	events, err := t.settle(repo, asked, v)
	if err != nil {
		return nil, err
	}
	if err := t.ripen(events); err != nil {
		return nil, err
	}
	if len(events) > 0 && events[0].Type == event.ToolStart {
		return events[0], nil
	}
	return nil, nil
}

func (t *turn) settle(repo *repo, asked *event.Event, v session.Verdict) (events []*event.Event, err error) {
	entry := t.s.session(t.name)
	entry.mu.Lock()
	defer entry.mu.Unlock()
	if done := entry.st.Seen(t.id); done == nil || done.Finished {
		for e := repo.log.Find(t.id + ".after.0"); e != nil; e = repo.log.Find(fmt.Sprintf("%s.after.%d", t.id, len(events))) {
			events = append(events, e)
		}
		return events, nil
	}
	events = entry.st.After(t.id, time.Now().UnixMilli(), asked, v)
	return events, t.s.save(entry.st, events)
}

// save 先存事件，再存会话。反过来的话，中间崩了会丢事件。
func (s *Service) save(st *session.State, events []*event.Event) error {
	for len(events) > 0 {
		n := 1
		for n < len(events) && events[n].Repo == events[0].Repo {
			n++
		}
		repo, err := s.open(session.Place{Repo: events[0].Repo, Dir: events[0].Dir})
		if err != nil {
			return err
		}
		if err := repo.requests.record(events[:n]); err != nil {
			return err
		}
		if err := repo.log.Append(events[:n]...); err != nil {
			return err
		}
		events = events[n:]
	}
	return s.saveSession(st)
}

// fill 补上宿主不知道的：路径换成相对工作目录的，命令拆开，看文件在不在。
func (t *turn) fill(tool *event.Tool, wraps []match.Wrap, before bool) {
	if tool.Command != nil {
		tool.Commands = match.Split(*tool.Command, wraps)
	}
	for i := range tool.Reads {
		tool.Reads[i].Path = relative(t.place.Dir, tool.Reads[i].Path)
	}
	if tool.Writes == nil {
		return
	}
	for i, path := range *tool.Writes {
		if before && slices.Contains(tool.Kind, event.KindOverwrite) {
			if _, err := os.Stat(path); os.IsNotExist(err) {
				tool.Kind = []string{event.KindWrite}
			}
		}
		(*tool.Writes)[i] = relative(t.place.Dir, path)
	}
}

// relative 给出相对工作目录的路径，不在里面的照原样。
func relative(root, path string) string {
	inside := func(path string) (string, bool) {
		rel, err := filepath.Rel(root, path)
		return filepath.ToSlash(rel), err == nil && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator))
	}
	if rel, ok := inside(path); ok {
		return rel
	}
	// 目录可能经过符号链接，文件本身也许还不存在。
	if dir, err := filepath.EvalSymlinks(filepath.Dir(path)); err == nil {
		if rel, ok := inside(filepath.Join(dir, filepath.Base(path))); ok {
			return rel
		}
	}
	return filepath.ToSlash(path)
}

// recoverMissed 补记没连上服务时 hook 程序留下的原文。
func (s *Service) recoverMissed() {
	files, _ := os.ReadDir(s.home.Missed())
	for _, file := range files {
		path := filepath.Join(s.home.Missed(), file.Name())
		if data, err := os.ReadFile(path); err == nil && !strings.HasSuffix(file.Name(), ".tmp") {
			// 先挪开再处理。处理它时崩了，下次也不会再碰它。
			if os.Rename(path, path+".tmp") == nil {
				s.guard("missed", func() { s.missed(data) })
			}
		}
		_ = os.Remove(path + ".tmp")
	}
}

func (s *Service) missed(data []byte) {
	head, raw, _ := bytes.Cut(data, []byte("\n"))
	var req wire.Request
	var h wire.Hook
	if json.Unmarshal(head, &req) != nil || json.Unmarshal(req.Args, &h) != nil {
		return
	}
	adapter := adapterAt(req.Cwd, h.Host)
	if adapter == nil {
		return
	}
	r, err := adapter.Read(raw, h.Env)
	if err != nil || r == nil {
		return
	}
	place, ok := locate(req.Cwd)
	if !ok {
		return
	}
	place.Cwd = r.Cwd
	if h.Nested {
		for _, e := range r.Events {
			if tool := e.Tool(); tool != nil {
				tool.Nested = true
				e.Data = *tool
			}
		}
	}
	t := &turn{
		s: s, f: &flight{}, r: r, id: req.ID, at: h.At, name: h.Host + "/" + r.Session, late: true, place: place,
	}
	_, _ = t.run()
	s.book.Touch(h.Crash, crash.Hook{ID: req.ID, Name: r.Hook, Session: t.name, Passed: true, Skipped: t.skipped})
}

// record 在录样例时存下这一次。
func (s *Service) record(adapter host.Host, session string, raw []byte, env map[string]string) {
	dir, err := os.ReadFile(s.home.Path("recording"))
	if err != nil {
		return
	}
	if err := sample.Record(adapter, string(dir), session, raw, env); err != nil {
		kit.LogIn(string(s.home), kit.LevelWarn, "record", err.Error())
	}
}
