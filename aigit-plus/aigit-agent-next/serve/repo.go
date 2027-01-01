package serve

import (
	"context"
	"encoding/json/v2"
	"errors"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/ask"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// dataName 是各仓库数据目录里属于底座的那一个。
const dataName = "agent-next"

// repo 是一个仓库的事件记录、登记、规则和只听的各家。
type repo struct {
	requests requests
	common   string
	log      *store.Log
	asker    *ask.Asker
	rules    *rules

	mu       sync.Mutex
	base     *ask.Registry                   // 配置里登记的
	extra    map[string]map[string]ask.Entry // 长开的插件临时要听的
	registry *ask.Registry                   // 上面两样加上规则
	serving  map[string]*serving
	cursors  map[string]uint64 // 各组听到哪了
	began    map[string]time.Time
	moved    chan struct{} // 有哪组往前走了就关掉换新的
	follows  map[string]bool

	saving   sync.Mutex // 写游标文件时拿着，不挡上面那些
	cursorAt string
	saved    map[string]uint64 // 其中已经写进文件的
}

var errBadRepo = kit.Errorf("repo", "这个仓库的数据打不开")

func dataDir(common string) string { return filepath.Join(common, "aigit", dataName) }

// open 打开一个仓库。数据坏了只停这一个，每分钟再试。
func (s *Service) open(place session.Place) (*repo, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if r := s.repos[place.Repo]; r != nil {
		return r, nil
	}
	if at, ok := s.badRepos[place.Repo]; ok && time.Since(at) < time.Minute {
		return nil, errBadRepo
	}
	r, err := openRepo(place)
	if err != nil {
		s.badRepos[place.Repo] = time.Now()
		s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{place.Dir}})
		return nil, errors.Join(errBadRepo, err)
	}
	delete(s.badRepos, place.Repo)
	r.rules = newRules(s.scripts, r.common)
	r.asker = &ask.Asker{
		Log:  r.log,
		Link: func(p *ask.Plugin) *ask.Link { return s.link(r, p) },
		Failed: func(e *event.Event, plugin, reason string) {
			s.book.Add(crash.Crash{Kind: crash.Plugin, Plugin: plugin, Event: e.Seq, Error: reason, Dirs: []string{e.Dir}})
		},
		Done: func(p *ask.Plugin, a store.Answer) {
			if p.Rule != nil && r.rules.done(p, a) {
				r.mu.Lock()
				defer r.mu.Unlock()
				r.rebuild()
				s.followAll(r)
			}
		},
	}
	s.repos[place.Repo] = r
	if !slices.Contains(s.run.Dirs, place.Dir) {
		s.run.Dirs = append(s.run.Dirs, place.Dir)
		_ = crash.SaveRun(s.home, s.run)
	}
	return r, nil
}

// locate 说一个目录属于哪个接入 aigit 的仓库。不属于时 ok 是 false。
func locate(cwd string) (place session.Place, ok bool) {
	g, err := kit.DiscoverLocal(cwd)
	if err != nil {
		return place, false
	}
	if info, err := os.Stat(g.DataDir()); err != nil || !info.IsDir() {
		return place, false
	}
	return session.Place{Repo: g.CommonDir, Dir: g.WorkTree, Cwd: cwd}, true
}

// Managed 说一个目录是不是在接入 aigit 的仓库里。
func Managed(cwd string) bool {
	_, ok := locate(cwd)
	return ok
}

func openRepo(place session.Place) (*repo, error) {
	dir := dataDir(place.Repo)
	log, err := store.Open(filepath.Join(dir, "events"))
	if err != nil {
		return nil, err
	}
	r := &repo{
		common: place.Repo, log: log, requests: requests{dir: filepath.Join(dir, "turns")}, extra: map[string]map[string]ask.Entry{}, serving: map[string]*serving{},
		cursors: map[string]uint64{}, began: map[string]time.Time{}, moved: make(chan struct{}), follows: map[string]bool{},
		cursorAt: filepath.Join(dir, "cursors.json"), saved: map[string]uint64{},
	}
	if data, err := os.ReadFile(r.cursorAt); err == nil {
		if err := json.Unmarshal(data, &r.cursors); err != nil {
			log.Close()
			return nil, kit.Errorf("data", "%s 读不出来：%v", r.cursorAt, err)
		}
	}
	return r, nil
}

func checkRepo(place session.Place) error {
	if _, err := os.Stat(dataDir(place.Repo)); err != nil {
		return nil // 仓库没了，没什么可查
	}
	return store.Check(filepath.Join(dataDir(place.Repo), "events"))
}

func (s *Service) closeRepos() {
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, r := range s.repos {
		r.log.Close()
		r.rules.close()
	}
}

// liveRepos 是还没结束的会话所在的仓库，各给一处。
func (s *Service) liveRepos() []session.Place {
	seen := map[string]session.Place{}
	for _, e := range s.entries() {
		if e.st.Phase != session.Ended {
			seen[e.st.Place.Repo] = e.st.Place
		}
	}
	places := make([]session.Place, 0, len(seen))
	for _, place := range seen {
		places = append(places, place)
	}
	return places
}

// wake 在服务重新起来时打开仓库，让只听的插件从上次的地方接着听。
func (s *Service) wake(place session.Place) {
	if r, err := s.open(place); err == nil {
		_, _ = s.registry(r, place)
	}
}

// registry 重读登记和规则，都没变过就还是原来的。
func (s *Service) registry(r *repo, place session.Place) (*ask.Registry, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	g := &kit.Git{CommonDir: place.Repo, GitDir: place.Repo, WorkTree: place.Dir}
	base, err := ask.Load(g, r.base)
	if err != nil {
		return r.registry, err
	}
	if changed := r.rules.refresh(g, base); changed || base != r.base {
		r.base = base
		r.rebuild()
		s.followAll(r)
	}
	return r.registry, nil
}

// rebuild 把几处来的合成一份。拿着 mu 时调。
func (r *repo) rebuild() {
	extra := map[string][]ask.Entry{}
	for name, entries := range r.extra {
		for _, id := range slices.Sorted(maps.Keys(entries)) {
			extra[name] = append(extra[name], entries[id])
		}
	}
	r.registry = r.base.With(r.rules.plugins(r.base), extra)
}

// followAll 让还没有在听的各组听起来，新来的从现在开始。拿着 mu 时调。
func (s *Service) followAll(r *repo) {
	for _, group := range r.registry.Groups() {
		if r.follows[group] {
			continue
		}
		if _, ok := r.cursors[group]; !ok {
			r.cursors[group] = r.log.Last()
		}
		r.follows[group] = true
		go s.follow(r, group)
	}
}

// saveCursors 把各组听到哪了写进文件。不能拿着 mu 调。
func (r *repo) saveCursors() {
	r.saving.Lock()
	defer r.saving.Unlock()
	r.mu.Lock()
	now := maps.Clone(r.cursors)
	r.mu.Unlock()
	if data, err := json.Marshal(now, json.Deterministic(true)); err == nil {
		_ = kit.WriteAtomic(r.cursorAt, data)
	}
	r.mu.Lock()
	r.saved = now
	r.mu.Unlock()
}

// follow 把事件一条条告诉一组，听完一条才记下，所以重启后不漏。这一组没了就停。
func (s *Service) follow(r *repo, group string) {
	r.mu.Lock()
	at := r.cursors[group]
	r.mu.Unlock()
	r.saveCursors()
	for s.ctx.Err() == nil {
		events, changed, err := r.log.Since(at, 100)
		if err != nil {
			s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: s.dirs()})
			return
		}
		for _, e := range events {
			registry := r.group(group)
			if registry == nil {
				return
			}
			heard := registry.Listeners(group, e)
			if len(heard) > 0 {
				r.mu.Lock()
				r.began[group] = time.Now()
				r.mu.Unlock()
			}
			for _, p := range heard {
				if p.Flow != nil {
					if err := s.trigger(r, p, e); err != nil {
						s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{e.Dir}})
						return
					}
				} else {
					s.guard("follow", func() { r.asker.Tell(s.ctx, registry, p, e) })
				}
				if s.ctx.Err() != nil {
					return
				}
			}
			at = e.Seq
			r.advance(group, at, len(heard) > 0)
		}
		if len(events) == 0 {
			select {
			case <-changed:
			case <-s.ctx.Done():
			}
		}
	}
}

// group 看这一组还在不在，在就给出现在的登记。没有了就把它忘掉。
func (r *repo) group(name string) *ask.Registry {
	r.mu.Lock()
	registry := r.registry
	gone := !slices.Contains(registry.Groups(), name)
	if gone {
		delete(r.follows, name)
		delete(r.cursors, name)
		r.step()
	}
	r.mu.Unlock()
	if gone {
		r.saveCursors()
		return nil
	}
	return registry
}

// step 叫醒等着哪组往前走的。拿着 mu 时调。
func (r *repo) step() {
	close(r.moved)
	r.moved = make(chan struct{})
}

// advance 记下听到哪了。和它无关的事件攒够一批再写。
func (r *repo) advance(group string, at uint64, heard bool) {
	r.mu.Lock()
	r.cursors[group] = at
	delete(r.began, group)
	save := heard || at-r.saved[group] >= 100
	r.step()
	r.mu.Unlock()
	if save {
		r.saveCursors()
	}
}

// behindWait 是问之前最多等多久，让它先听完前面的。
const behindWait = time.Second

// behind 等要问的各组听完 e 之前的事件，规则才看得到刚刚发生的。哪组听一件事就听了很久，不等它。
func (r *repo) behind(ctx context.Context, registry *ask.Registry, e *event.Event) {
	started := time.Now()
	for _, group := range registry.Ordered(e) {
		for {
			r.mu.Lock()
			at, here := r.cursors[group]
			since, moved := started, r.moved
			if began, ok := r.began[group]; ok && began.Before(since) {
				since = began
			}
			r.mu.Unlock()
			left := behindWait - time.Since(since)
			if !here || at+1 >= e.Seq || left <= 0 {
				break
			}
			select {
			case <-moved:
			case <-time.After(left):
			case <-ctx.Done():
				return
			}
		}
	}
}
