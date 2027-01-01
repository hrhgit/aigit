package main

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"slices"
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

func visit(dir string) (row jsontext.Value) {
	defer func() {
		if recover() != nil {
			row, _ = json.Marshal(map[string]any{"at": time.Now().Unix(), "error": "核对时程序出错"})
		}
	}()
	start := time.Now()
	git, err := kit.DiscoverWorktree(dir)
	if err == nil {
		_, err = tick(git)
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
	busy := make(map[string]chan jsontext.Value)
	wakes := startWakes()
	defer wakes.close()
	var next time.Time
	for {
		leaving := watch.Changed()
		if !leaving && !time.Now().Before(next) {
			next = time.Now().Add(interval())
			dirs, err := repos()
			if err != nil {
				kit.Log(kit.LevelWarn, kit.AsError(err).Code, err.Error())
			} else {
				wakes.update(dirs)
				for dir := range s.Repos {
					if !slices.Contains(dirs, dir) {
						delete(s.Repos, dir)
					}
				}
				for _, dir := range dirs {
					if busy[dir] != nil {
						continue
					}
					result := make(chan jsontext.Value, 1)
					busy[dir] = result
					go func() { result <- visit(dir) }()
				}
			}
		}
		changed := false
		for dir, job := range busy {
			select {
			case s.Repos[dir] = <-job:
				delete(busy, dir)
				changed = true
			default:
			}
		}
		if changed {
			if err := s.save(home); err != nil {
				return err
			}
		}
		if leaving && len(busy) == 0 {
			return nil
		}
		time.Sleep(500 * time.Millisecond)
	}
}
