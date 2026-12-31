package serve

import (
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

// repo 是一个仓库的事件记录、登记和只听的插件。
type repo struct {
	log   *store.Log
	asker *ask.Asker

	mu       sync.Mutex
	registry *ask.Registry
	cursors  map[string]uint64 // 各插件听到哪了
	cursorAt string
	saved    map[string]uint64 // 其中已经写进文件的
	follows  map[string]bool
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
	r.asker = &ask.Asker{Log: r.log, Failed: func(e *event.Event, plugin, reason string) {
		s.book.Add(crash.Crash{Kind: crash.Plugin, Plugin: plugin, Event: e.Seq, Error: reason, Dirs: []string{e.Dir}})
	}}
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
	r := &repo{log: log, cursors: map[string]uint64{}, saved: map[string]uint64{}, cursorAt: filepath.Join(dir, "cursors.json"), follows: map[string]bool{}}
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

// registry 重读登记。新来的插件从现在开始听。
func (s *Service) registry(r *repo, place session.Place) (*ask.Registry, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	g := &kit.Git{CommonDir: place.Repo, GitDir: place.Repo, WorkTree: place.Dir}
	fresh, err := ask.Load(g, r.registry)
	if err != nil || fresh == r.registry {
		return fresh, err
	}
	r.registry = fresh
	for _, p := range fresh.Plugins {
		if r.follows[p.Name] {
			continue
		}
		if _, ok := r.cursors[p.Name]; !ok {
			r.cursors[p.Name] = r.log.Last()
			r.saveCursors()
		}
		r.follows[p.Name] = true
		go s.follow(r, p.Name)
	}
	return fresh, nil
}

func (r *repo) saveCursors() {
	if data, err := json.Marshal(r.cursors, json.Deterministic(true)); err == nil {
		_ = kit.WriteAtomic(r.cursorAt, data)
		maps.Copy(r.saved, r.cursors)
	}
}

// follow 把事件一条条告诉一个插件，听完一条才记下，所以重启后不漏。撤掉登记就停。
func (s *Service) follow(r *repo, name string) {
	r.mu.Lock()
	at := r.cursors[name]
	r.mu.Unlock()
	for s.ctx.Err() == nil {
		events, changed, err := r.log.Since(at, 100)
		if err != nil {
			s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: s.dirs()})
			return
		}
		for _, e := range events {
			p, registry := r.plugin(name)
			if p == nil {
				return
			}
			heard := p.Listens(e)
			if heard {
				s.guard("follow", func() { r.asker.Tell(s.ctx, registry, p, e) })
				if s.ctx.Err() != nil {
					return
				}
			}
			at = e.Seq
			r.advance(name, at, heard)
		}
		if len(events) == 0 {
			select {
			case <-changed:
			case <-s.ctx.Done():
			}
		}
	}
}

// plugin 找这个插件现在的登记。没有了就把它忘掉。
func (r *repo) plugin(name string) (*ask.Plugin, *ask.Registry) {
	r.mu.Lock()
	defer r.mu.Unlock()
	for i := range r.registry.Plugins {
		if p := &r.registry.Plugins[i]; p.Name == name {
			return p, r.registry
		}
	}
	delete(r.follows, name)
	delete(r.cursors, name)
	r.saveCursors()
	return nil, nil
}

// advance 记下听到哪了。和它无关的事件攒够一批再写。
func (r *repo) advance(name string, at uint64, heard bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.cursors[name] = at
	if heard || at-r.saved[name] >= 100 {
		r.saveCursors()
	}
}
