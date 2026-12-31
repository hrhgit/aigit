package serve

import (
	"bytes"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/ask"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/match"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/sample"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// maxTries 是同一次 hook 最多让它陪着底座崩几回。再来就只记录不处理。
const maxTries = 3

// hook 处理一次 hook。底座自己出的问题都不挡 agent，记下来就放行。
func (s *Service) hook(req *wire.Request, h wire.Hook, raw []byte) (any, error) {
	adapter := Hosts[h.Host]
	if adapter == nil {
		return nil, kit.Errorf("unknown_host", "没有宿主 %s", h.Host)
	}
	place, ok := locate(req.Cwd)
	if !ok {
		return wire.HookReply{}, nil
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
		return wire.HookReply{Out: first.out}, nil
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
	place.Cwd = r.Cwd
	t := &turn{
		s: s, f: f, r: r, id: req.ID, at: h.At, name: h.Host + "/" + r.Session,
		place: place,
		late:  h.Tries >= maxTries,
	}
	reply, err := t.run()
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
	s.record(adapter, r.Session, raw, h.Env)
	f.out = string(out)
	return wire.HookReply{Out: f.out}, nil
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
	asks, err := t.arrive()
	if err != nil {
		return none, err
	}
	var all host.Answer
	for _, e := range asks {
		result := t.ask(repo, registry, e)
		var tool *event.Tool
		if len(result.Rewrite) > 0 && t.r.Retool != nil {
			changed, input := t.r.Retool(result.Rewrite)
			t.fill(&changed, registry.Wraps, true)
			tool, all.Rewrite = &changed, input
		}
		all.Deny, all.Continue = result.Deny, result.Continue
		next, err := t.after(repo, e, session.Verdict{
			Denied: result.Deny != "", Continue: result.Continue != "", Tool: tool,
		})
		if err != nil {
			return none, err
		}
		texts := []string{all.Text, result.Text}
		if next != nil {
			texts = append(texts, t.ask(repo, registry, next).Text)
		}
		all.Text = strings.Join(slices.DeleteFunc(texts, func(x string) bool { return x == "" }), "\n\n")
	}
	return all, nil
}

// arrive 把这次 hook 记进会话和事件，给出接下来要问的。重试的不重算。
func (t *turn) arrive() ([]*event.Event, error) {
	entry := t.s.session(t.name)
	entry.mu.Lock()
	defer entry.mu.Unlock()
	if entry.st.Seen(t.id) == nil {
		if err := t.s.save(entry.st, entry.st.Hook(t.id, t.at, t.place, t.r, t.late)); err != nil {
			return nil, err
		}
	}
	var asks []*event.Event
	for _, ref := range entry.st.Seen(t.id).Asks {
		repo, err := t.s.open(session.Place{Repo: ref.Repo, Dir: t.place.Dir})
		if err != nil {
			return nil, err
		}
		if e := repo.log.Find(ref.ID); e != nil {
			whole := *e
			whole.Big = t.r.Big
			asks = append(asks, &whole)
		}
	}
	return asks, nil
}

func (t *turn) ask(repo *repo, registry *ask.Registry, e *event.Event) store.Reply {
	if e.Late || len(registry.Waited(e)) == 0 && len(repo.log.Answers(e.Seq)) == 0 {
		return store.Reply{}
	}
	t.f.set(true)
	defer t.f.set(false)
	return repo.asker.All(t.s.ctx, registry, e).Reply
}

// after 按问完的结果往前走。工具放行了就给出 tool.start，还要再问一次。
func (t *turn) after(repo *repo, asked *event.Event, v session.Verdict) (*event.Event, error) {
	entry := t.s.session(t.name)
	entry.mu.Lock()
	defer entry.mu.Unlock()
	if done := entry.st.Seen(t.id); done == nil || done.Finished {
		if started := repo.log.Find(t.id + ".after.0"); started != nil && started.Type == event.ToolStart {
			return started, nil
		}
		return nil, nil
	}
	events := entry.st.After(t.id, time.Now().UnixMilli(), asked, v)
	if err := t.s.save(entry.st, events); err != nil {
		return nil, err
	}
	if len(events) > 0 && events[0].Type == event.ToolStart {
		return events[0], nil
	}
	return nil, nil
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
	if json.Unmarshal(head, &req) != nil || json.Unmarshal(req.Args, &h) != nil || Hosts[h.Host] == nil {
		return
	}
	r, err := Hosts[h.Host].Read(raw, h.Env)
	if err != nil || r == nil {
		return
	}
	place, ok := locate(req.Cwd)
	if !ok {
		return
	}
	place.Cwd = r.Cwd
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
