package main

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 沿用上一版逐仓结果。没核对过的仓库没有记录。
type state struct {
	PID     *int                      `json:"pid"`
	Started *int64                    `json:"started"`
	Repos   map[string]jsontext.Value `json:"repos" kit:"optional"`
}

func loadState(home string) state {
	data, err := os.ReadFile(filepath.Join(home, "state.json"))
	var s state
	if err != nil || kit.Decode(data, &s) != nil {
		return state{}
	}
	return s
}

func (s state) save(home string) error {
	data, err := json.Marshal(s, json.Deterministic(true))
	if err != nil {
		return err
	}
	return kit.WriteAtomic(filepath.Join(home, "state.json"), data)
}

func (w *worker) visit(dir string) (row jsontext.Value) {
	defer func() {
		if recover() != nil {
			w.close()
			row, _ = json.Marshal(map[string]any{"at": time.Now().Unix(), "error": "核对时程序出错"})
		}
	}()
	start := time.Now()
	git, err := kit.DiscoverWorktree(dir)
	if err == nil {
		_, err = checkRepo(git, w)
	} else {
		w.close()
	}
	var message *string
	if err != nil {
		e := kit.AsError(kit.SystemError(err))
		_, _ = fmt.Fprintf(os.Stderr, "%s：%s\n", dir, e.Message)
		kit.LogIn(dir, kit.LevelWarn, e.Code, e.Message)
		message = &e.Message
	}
	row, _ = json.Marshal(map[string]any{"at": start.Unix(), "ms": time.Since(start).Milliseconds(), "error": message}, json.Deterministic(true))
	return row
}

func serve(home string) error {
	lock, err := kit.TryLock(filepath.Join(home, "lock"))
	if err != nil || lock == nil {
		return err
	}
	kit.SetLogFallback(home)
	watch := kit.WatchExe()
	err = loop(home, watch)
	lock.Unlock()
	if err != nil {
		return err
	}
	return watch.Handoff()
}

func loop(home string, watch *kit.ExeWatch) error {
	s := loadState(home)
	s.PID, s.Started = new(os.Getpid()), new(time.Now().Unix())
	if s.Repos == nil {
		s.Repos = make(map[string]jsontext.Value)
	}
	if err := s.save(home); err != nil {
		return err
	}
	workers := make(map[string]*worker)
	defer func() {
		for _, w := range workers {
			if w.job != nil {
				<-w.job
			}
			w.close()
		}
	}()
	var registered map[string]bool
	wakes := startWakes()
	defer wakes.close()
	var next time.Time
	for {
		leaving := watch.Changed()
		changed := false
		if !leaving && !time.Now().Before(next) {
			dirs, interval, err := schedule()
			next = time.Now().Add(interval)
			if err != nil {
				kit.Log(kit.LevelWarn, kit.AsError(err).Code, err.Error())
			} else {
				wakes.update(dirs)
				registered = make(map[string]bool, len(dirs))
				for _, dir := range dirs {
					registered[dir] = true
				}
				for dir := range s.Repos {
					if !registered[dir] {
						delete(s.Repos, dir)
						changed = true
					}
				}
				for _, dir := range dirs {
					w := workers[dir]
					if w == nil {
						w = &worker{}
						workers[dir] = w
					}
					if w.job != nil {
						continue
					}
					w.job = make(chan jsontext.Value, 1)
					go func() { w.job <- w.visit(dir) }()
				}
			}
		}
		for dir, w := range workers {
			select {
			case row := <-w.job:
				w.job = nil
				if registered[dir] {
					s.Repos[dir] = row
					changed = true
				}
			default:
			}
			if w.job == nil && (leaving || !registered[dir]) {
				w.close()
				delete(workers, dir)
			}
		}
		if changed {
			if err := s.save(home); err != nil {
				return err
			}
		}
		if leaving && len(workers) == 0 {
			return nil
		}
		time.Sleep(500 * time.Millisecond)
	}
}
