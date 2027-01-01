package main

import (
	"errors"
	"os"
	"path/filepath"
	"sync"

	"github.com/fsnotify/fsnotify"
	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 一台机器一个用户共用同一个文件监听器。每个中心只在有信号时
// 接手最新请求。派发期间再来多少次信号，都只需再看一遍。
type wakeService struct {
	watcher *fsnotify.Watcher
	done    chan struct{}
	mu      sync.Mutex
	workers map[string]*wakeRepo
	active  sync.WaitGroup
}

type wakeRepo struct {
	common  string
	dir     string
	pending chan struct{}
	wanted  bool
	refresh bool
	watched os.FileInfo // 只有本仓库处理通知的 goroutine 读写。
}

// 常驻程序本身带有临时设置时，保留定时核对，交由发起命令自行启动跟进。
var wakeOverrides = []string{
	"GIT_NAMESPACE", "GIT_SHALLOW_FILE", "GIT_GRAFT_FILE", "GIT_REPLACE_REF_BASE",
	"GIT_CONFIG", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT", "GIT_CONFIG_LOCAL", "GIT_CONFIG_SYSTEM",
	"AIGIT_NO_LIB", "AIGIT_NO_RUNNER", "AIGIT_TEST_PAUSE", "AIGIT_FAILPOINT", "AIGIT_TEST_ERRORPOINT",
}

func startWakes() *wakeService {
	for _, key := range wakeOverrides {
		if value, ok := os.LookupEnv(key); ok && !(key == "GIT_CONFIG_COUNT" && value == "0") {
			return nil
		}
	}
	watcher, err := fsnotify.NewWatcher()
	if err != nil {
		kit.Log(kit.LevelWarn, "wake", err.Error())
		return nil
	}
	s := &wakeService{watcher: watcher, done: make(chan struct{}), workers: make(map[string]*wakeRepo)}
	go s.listen()
	return s
}

func (s *wakeService) close() {
	if s == nil {
		return
	}
	s.update(nil)
	s.active.Wait()
	_ = s.watcher.Close()
	<-s.done
}

// 与定时核对共用一次仓库清单。等待文件锁、拉起进程均在本仓库内进行。
func (s *wakeService) update(dirs []string) {
	if s == nil {
		return
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, r := range s.workers {
		r.wanted = false
	}
	for _, common := range dirs {
		dir := wakeDir(common)
		r := s.workers[dir]
		if r == nil {
			r = &wakeRepo{common: common, dir: dir, pending: make(chan struct{}, 1)}
			s.workers[dir] = r
			s.active.Go(func() { s.run(r) })
		}
		r.wanted = true
	}
	for _, r := range s.workers {
		r.signal(true)
	}
}

func (r *wakeRepo) signal(refresh bool) {
	r.refresh = r.refresh || refresh
	select {
	case r.pending <- struct{}{}:
	default:
	}
}

func (s *wakeService) listen() {
	defer close(s.done)
	for {
		select {
		case event, ok := <-s.watcher.Events:
			if !ok {
				return
			}
			s.mu.Lock()
			if r := s.workers[event.Name]; r != nil {
				r.signal(true)
			} else if filepath.Base(event.Name) == "job.json" {
				// macOS 原子替换可能先报告旧文件被删除。始终看路径现在的内容。
				if r := s.workers[filepath.Dir(event.Name)]; r != nil {
					r.signal(false)
				}
			}
			s.mu.Unlock()
		case err, ok := <-s.watcher.Errors:
			if !ok {
				return
			}
			kit.Log(kit.LevelWarn, "wake", err.Error())
			if errors.Is(err, fsnotify.ErrEventOverflow) {
				s.mu.Lock()
				for _, r := range s.workers {
					r.signal(true)
				}
				s.mu.Unlock()
			}
		}
	}
}

func (s *wakeService) run(r *wakeRepo) {
	for range r.pending {
		s.mu.Lock()
		wanted, refresh := r.wanted, r.refresh
		r.refresh = false
		s.mu.Unlock()
		if err := r.process(s.watcher, wanted, refresh); err != nil {
			kit.LogIn(r.common, kit.LevelWarn, "wake", err.Error())
		}
		if !wanted {
			s.mu.Lock()
			if !r.wanted {
				delete(s.workers, r.dir)
				s.mu.Unlock()
				return
			}
			s.mu.Unlock()
		}
	}
}

func (r *wakeRepo) process(w *fsnotify.Watcher, wanted, refresh bool) error {
	if !wanted {
		return r.stop(w)
	}
	if !refresh {
		if r.watched == nil {
			return nil
		}
		if _, err := os.Stat(filepath.Join(r.dir, "job.json")); err != nil {
			if os.IsNotExist(err) {
				return nil
			}
			return err
		}
		_, err := updateWake(r.common, nil, 0)
		return err
	}
	if _, err := os.Stat(filepath.Join(r.common, "aigit", "state.db")); err != nil {
		if os.IsNotExist(err) {
			return r.stop(w)
		}
		return err
	}
	if err := os.MkdirAll(r.dir, 0755); err != nil {
		return err
	}
	info, err := os.Stat(r.dir)
	if err != nil {
		return err
	}
	if r.watched == nil || !os.SameFile(info, r.watched) {
		if r.watched != nil {
			_ = w.Remove(r.dir)
			r.watched = nil
		}
		if err := w.Add(r.dir); err != nil {
			return err
		}
		r.watched = info
	}
	ready, err := ownerJSON(r.common)
	if err != nil {
		return err
	}
	changed, err := updateWake(r.common, ready, 0)
	if changed {
		// 刚才读取名单后可能有人卸载。只有新登记时，放锁后才核对此目录。
		value, checkErr := global("--fixed-value", "--get-all", repoKey, r.common)
		if checkErr != nil {
			return errors.Join(err, checkErr)
		}
		if value == "" {
			return errors.Join(err, r.stop(w))
		}
	}
	return err
}

func (r *wakeRepo) stop(w *fsnotify.Watcher) error {
	if r.watched == nil {
		return nil
	}
	_, err := updateWake(r.common, nil, os.Getpid())
	r.watched = nil
	if removeErr := w.Remove(r.dir); removeErr != nil && !errors.Is(removeErr, fsnotify.ErrNonExistentWatch) {
		return errors.Join(err, removeErr)
	}
	return err
}
