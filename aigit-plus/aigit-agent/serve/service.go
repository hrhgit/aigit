// Package serve 是常驻服务：收 hook，存事件，问插件，把回答交回去。
package serve

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"net"
	"os"
	"runtime/debug"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/agy"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/claude"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/codex"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/dsh"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/message"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Hosts 是自带的适配器。
var Hosts = map[string]host.Host{
	"agy":    agy.Host{},
	"claude": claude.Host{},
	"codex":  codex.Host{},
	"dsh":    dsh.Host{},
}

// Service 是一个在跑的服务。
type Service struct {
	home  wire.Home
	book  crash.Book
	born  string // 上次崩溃的编号，这次是因它而起的
	run   crash.Run
	idle  time.Duration
	ctx   context.Context // 服务停下时取消
	stop  context.CancelFunc
	conns sync.WaitGroup

	table *store.Table // 会话状态
	mail  *message.Book

	scripts *scripts
	jobs    flowBook
	slots   map[string]chan struct{}
	alarms  alarms

	mu       sync.Mutex
	active   time.Time
	repos    map[string]*repo
	badRepos map[string]time.Time
	sessions map[string]*entry
	flights  map[string]*flight
	places   map[string]session.Place // 各会话此刻在哪，发消息的事件用
	pumps    map[string]*pump
}

// entry 是一个会话。处理它的事件时拿着 mu，问插件时不拿。
type entry struct {
	opening sync.Mutex
	child   *running
	slot    chan struct{}
	mu      sync.Mutex
	st      *session.State
}

// flight 是正在处理的一次 hook。
type flight struct {
	done   chan struct{}  // 办完时关掉
	out    wire.HookReply // 办完后写给宿主的
	mu     sync.Mutex
	asking bool
	since  time.Time
}

func (f *flight) set(asking bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.asking, f.since = asking, time.Now()
}

// Run 运行服务，直到闲够了、换了新版本或被要求停下。已经有一个在跑时马上返回。
func Run(home wire.Home, idle time.Duration) error {
	if err := os.MkdirAll(string(home), 0o700); err != nil {
		return err
	}
	lock, err := kit.TryLock(home.Lock())
	if err != nil || lock == nil {
		return err
	}
	defer lock.Unlock()
	kit.SetLogFallback(string(home))
	s := &Service{
		home: home, book: crash.Open(home), idle: idle, active: time.Now(),
		repos: map[string]*repo{}, badRepos: map[string]time.Time{}, sessions: map[string]*entry{}, flights: map[string]*flight{},
		places: map[string]session.Place{}, pumps: map[string]*pump{},
	}
	s.ctx, s.stop = context.WithCancel(context.Background())
	if last := crash.Running(home); last != nil {
		s.born = s.book.Add(crash.Left(home, *last)).ID
	}
	s.run = crash.Run{PID: os.Getpid(), Version: kit.Version, Started: time.Now().UnixMilli(), LogAt: fileSize(home.Log())}
	if err := crash.SaveRun(home, s.run); err != nil {
		return err
	}
	s.scripts = s.newScripts()
	if err := s.loadSessions(); err != nil {
		return err
	}
	if err := s.openMail(); err != nil {
		return err
	}
	if err := s.openSchedules(); err != nil {
		return err
	}
	defer s.jobs.table.Close()
	defer s.alarms.table.Close()
	_ = os.Remove(home.Socket())
	listener, err := net.Listen("unix", home.Socket())
	if err != nil {
		return kit.Errorf("listen", "开不了连接地址：%v", err)
	}
	_ = os.Chmod(home.Socket(), 0o600)
	for _, dir := range s.liveRepos() {
		s.wake(dir)
	}
	s.resumeSchedules()
	s.recoverMissed()
	s.sweepMail()
	go s.watch(listener)
	for {
		c, err := listener.Accept()
		if err != nil {
			if s.ctx.Err() == nil {
				return kit.Errorf("listen", "收不了连接：%v", err)
			}
			break
		}
		s.conns.Go(func() { s.serve(wire.Wrap(c)) })
	}
	s.closeLinks()
	s.closeRepos()
	s.mail.Close()
	s.table.Close()
	if err := os.Remove(home.Path("run.json")); !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return nil
}

func fileSize(path string) int64 {
	if info, err := os.Stat(path); err == nil {
		return info.Size()
	}
	return 0
}

// watch 管自己什么时候该退出，顺带看会话的进程还在不在。
func (s *Service) watch(listener net.Listener) {
	// 先记住入口再算摘要。程序换掉以后，系统说的自身路径会跟着旧文件走，算摘要又要一会儿。
	path, _ := kit.InvokedExe()
	exe := kit.WatchExe()
	refused := false
	tick := time.NewTicker(min(10*time.Second, s.idle/3))
	defer tick.Stop()
	for {
		select {
		case <-s.ctx.Done():
			_ = listener.Close()
			return
		case <-tick.C:
		}
		s.guard("watch", func() {
			// 清理临时仓库时服务目录也会被删。旧锁已经失效，不能继续写。
			if _, err := os.Stat(string(s.home)); errors.Is(err, os.ErrNotExist) {
				s.stop()
				return
			}
			s.sweep()
			s.sweepMail()
			if !refused && exe.Changed() {
				if refused = !s.selfCheck(path); !refused {
					s.stop()
				}
			}
			if s.quiet() {
				s.stop()
			}
		})
	}
}

// selfCheck 让换上来的程序先读一遍现有数据。读不了就不换。
func (s *Service) selfCheck(path string) bool {
	out, err := kit.Command(string(s.home), path, "serve", "--check").CombinedOutput()
	if err == nil {
		return true
	}
	s.book.Add(crash.Crash{
		Kind: crash.Upgrade, Error: fmt.Sprintf("%v：%s", err, strings.TrimSpace(string(out))), Dirs: s.dirs(),
	})
	return false
}

// Check 读一遍全部会话和它们所在仓库的数据，读不了就报错。
func Check(home wire.Home) error {
	rows, _, err := store.ReadTable(home.Path(sessionsName))
	if err != nil {
		return err
	}
	if _, err := checkMail(home); err != nil {
		return err
	}
	if err := checkSchedules(home); err != nil {
		return err
	}
	s := &Service{}
	if s.sessions, err = decodeSessions(rows); err != nil {
		return err
	}
	for _, place := range s.liveRepos() {
		if err := checkRepo(place); err != nil {
			return err
		}
	}
	return nil
}

func (s *Service) quiet() bool {
	s.mu.Lock()
	sending := func(m message.Message) bool { return m.State == message.Sending }
	busy := len(s.flights) > 0 || time.Since(s.active) < s.idle
	s.mu.Unlock()
	// 先拿会话的锁再拿服务的锁，别处都是这个顺序，所以这里不能反着来。
	return !busy && !s.scheduled() && len(s.mail.List(sending)) == 0 && !slices.ContainsFunc(s.entries(), (*entry).live)
}

func (s *Service) dirs() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.run.Dirs
}

// guard 接住处理中的意外：记成一次崩溃，服务接着跑。
func (s *Service) guard(what string, do func()) {
	defer func() {
		cause := recover()
		if cause == nil {
			return
		}
		stack := string(debug.Stack())
		s.book.Add(crash.Crash{
			Kind: crash.Handler, Error: fmt.Sprint(cause), Where: what, Detail: stack[:min(len(stack), 4000)], Dirs: s.dirs(),
		})
	}()
	do()
}

func (s *Service) serve(c *wire.Conn) {
	defer func() { _ = c.Close() }()
	_ = c.SetReadDeadline(time.Now().Add(10 * time.Second))
	var req wire.Request
	if err := c.Receive(&req); err != nil {
		return
	}
	raw, err := c.Raw(req.Size)
	_ = c.SetReadDeadline(time.Time{})
	if err != nil {
		return
	}
	s.mu.Lock()
	s.active = time.Now()
	s.mu.Unlock()
	reply := wire.Reply{Error: "crashed", Message: "处理时出错，已记下"}
	s.guard(req.Op, func() {
		var data any
		if req.V != wire.Version {
			err = kit.Errorf("version", "底座的协议版本是 %d，来的是 %d", wire.Version, req.V)
		} else {
			data, err = s.do(c, &req, raw)
		}
		reply = answer(data, err)
	})
	_ = c.Send(reply, nil)
}

func answer(data any, err error) wire.Reply {
	var line []byte
	if err == nil {
		line, err = json.Marshal(data)
	}
	if err != nil {
		e := kit.AsError(err)
		return wire.Reply{Error: e.Code, Message: e.Message}
	}
	return wire.Reply{OK: true, Data: jsontext.Value(line)}
}

func (s *Service) do(c *wire.Conn, req *wire.Request, raw []byte) (any, error) {
	switch req.Op {
	case "hook":
		var h wire.Hook
		if err := kit.Decode(req.Args, &h); err != nil {
			return nil, err
		}
		return s.hook(req, h, raw)
	case "ack":
		return s.ack(req)
	case "ping":
		return s.ping(req.ID), nil
	}
	op := Find(req.Op)
	if op == nil || op.Run == nil {
		return nil, kit.Errorf("unknown_op", "没有操作 %s", req.Op)
	}
	call := &Call{s: s, conn: c, req: req}
	if err := json.Unmarshal(req.Args, &call.Args); err != nil {
		return nil, kit.Errorf("usage", "参数读不出来：%v", err)
	}
	return op.Run(call)
}

func (s *Service) ping(id string) wire.Pong {
	s.mu.Lock()
	f := s.flights[id]
	s.mu.Unlock()
	if f == nil {
		return wire.Pong{}
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	return wire.Pong{Asking: f.asking, MS: time.Since(f.since).Milliseconds()}
}

const sessionsName = "sessions.jsonl"

func (s *Service) loadSessions() error {
	table, bad, err := store.OpenTable(s.home.Path(sessionsName))
	if err != nil {
		return err
	}
	if bad > 0 {
		// 断电会留下乱的内容。会话再来时当作中途才看到。
		s.book.Add(crash.Crash{Kind: crash.Data, Error: fmt.Sprintf("会话记录里有 %d 行读不出来，已跳过，原件另存为 %s.bad", bad, sessionsName)})
	}
	s.table = table
	s.sessions, err = decodeSessions(table.Rows())
	for name, e := range s.sessions {
		s.places[name] = e.st.Place
		if e.st.StartedBy != "" && e.st.Phase != session.Ended && e.st.PID != 0 && kit.ProcessAlive(e.st.PID) {
			e.slot = s.startSlots(e.st.StartRepo)
			select {
			case e.slot <- struct{}{}:
			default:
				return kit.Errorf("data", "仓库 %s 已启动的会话超过限制", e.st.StartRepo)
			}
		} else {
			e.st.StartedBy = ""
			e.st.StartRepo = ""
		}
	}
	return err
}

func decodeSessions(rows map[string]jsontext.Value) (map[string]*entry, error) {
	all := map[string]*entry{}
	for name, data := range rows {
		st := &session.State{}
		if err := json.Unmarshal(data, st); err != nil {
			return nil, kit.Errorf("data", "会话 %s 的记录读不出来：%v", name, err)
		}
		all[name] = &entry{st: st}
	}
	return all, nil
}

func (s *Service) saveSession(st *session.State) error {
	s.mu.Lock()
	s.places[st.Session] = st.Place
	s.mu.Unlock()
	return s.table.Put(st.Session, st)
}

func (s *Service) session(name string) *entry {
	s.mu.Lock()
	defer s.mu.Unlock()
	e := s.sessions[name]
	if e == nil {
		e = &entry{st: session.New(name)}
		s.sessions[name] = e
	}
	return e
}

func (s *Service) entries() []*entry {
	s.mu.Lock()
	defer s.mu.Unlock()
	all := make([]*entry, 0, len(s.sessions))
	for _, e := range s.sessions {
		all = append(all, e)
	}
	return all
}

const (
	forgetEnded = 24 * time.Hour
	// 不知道进程号的会话，这么久没动静就不再为它留着服务。
	silent = 12 * time.Hour
)

func (e *entry) live() bool {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.st.Phase == session.Ended {
		return false
	}
	return e.st.PID != 0 || time.Since(time.UnixMilli(e.st.Last)) < silent
}

// sweep 给进程没了的会话补上结束，忘掉早就结束的。
func (s *Service) sweep() {
	for _, e := range s.entries() {
		s.sweepOne(e)
	}
}

func (s *Service) sweepOne(e *entry) {
	e.mu.Lock()
	defer e.mu.Unlock()
	st := e.st
	if e.child == nil && e.slot != nil && (st.Phase == session.Ended || !kit.ProcessAlive(st.PID)) {
		e.releaseSlot()
	}
	switch {
	case e.child != nil:
		return
	case st.Phase != session.Ended && st.PID != 0 && !kit.ProcessAlive(st.PID):
		now := time.Now().UnixMilli()
		events := st.Gone(wire.NewID(), now)
		if err := s.save(st, events); err != nil && !errors.Is(err, errBadRepo) {
			s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{st.Place.Dir}})
		}
	case st.Phase == session.Ended && time.Since(time.UnixMilli(st.Last)) > forgetEnded:
		s.mu.Lock()
		delete(s.sessions, st.Session)
		delete(s.places, st.Session)
		delete(s.pumps, st.Session)
		s.mu.Unlock()
		_ = s.table.Put(st.Session, nil)
	}
}
