package main

import (
	"cmp"
	"encoding/json/v2"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 每个用户一条队列，跨仓库。没有名额，目录和名字空着就开始。死活看文件锁，进程一退出就
// 让出位置，不需要常驻程序。

const (
	parentEnv = "AIGIT_RUN_PARENT"
	pollQueue = 100 * time.Millisecond
	// 先发 SIGTERM，过这么久再强行结束。要长过 aigit-readfs 卸载用的 2 秒。
	stopGrace = 3500 * time.Millisecond

	waitingState = "waiting"
	runningState = "running"
)

// job 是队列里的一项，也是 jobs --json 里的一项。字段只加不改。
type job struct {
	ID            string     `json:"id"`
	Parent        *string    `json:"parent"`
	Root          string     `json:"root"`
	Order         uint64     `json:"order"`
	PID           int        `json:"pid"`
	Directory     string     `json:"directory"`
	Source        string     `json:"source"`
	Requested     string     `json:"requested_command"`
	Agent         *string    `json:"agent"`
	SubmittedAtMS uint64     `json:"submitted_at_ms"`
	EstimatedMS   *uint64    `json:"estimated_ms"`
	CommandKey    string     `json:"command_key"`
	StartedAtMS   *uint64    `json:"started_at_ms"`
	WaitMS        uint64     `json:"wait_ms"`
	WaitingSince  *uint64    `json:"waiting_since_ms"`
	State         string     `json:"state"`
	Resources     []string   `json:"resources"`
	Command       *execution `json:"command"`
}

// execution 是已经启动的进程组和它的临时目录。执行器被强行杀掉时，别人照着它收拾。
type execution struct {
	Directory string `json:"directory"`
	Command   string `json:"command"`
	PID       int    `json:"pid"`
	Scratch   string `json:"scratch"`
}

func stateDir() string {
	base := os.Getenv("XDG_STATE_HOME")
	if !filepath.IsAbs(base) {
		home := kit.HomeDir()
		if home == "" {
			return ""
		}
		base = filepath.Join(home, ".local", "state")
	}
	return filepath.Join(base, "aigit", "run")
}

// entry 是自己在队列里的位置。live 由本进程持有，held 由启动的命令一起持有。
type entry struct {
	home string
	slot string
	live *kit.FileLock
	held *kit.FileLock
	job  job
}

func (e *entry) save() error {
	data, err := json.Marshal(e.job)
	if err != nil {
		return err
	}
	return kit.WriteCacheAtomic(filepath.Join(e.slot, "job.json"), data)
}

// leave 让出位置。
func (e *entry) leave() {
	if e.held != nil {
		e.held.Unlock()
	}
	e.live.Unlock()
	_ = os.RemoveAll(e.slot)
}

// enter 取号并等到轮到自己。等的时候收到信号就给出它，这时已经让出位置。
func enter(home string, j job, signals <-chan os.Signal) (*entry, syscall.Signal, error) {
	begun := time.Now()
	since := kit.NowMS()
	lock, err := kit.Lock(filepath.Join(home, "jobs.lock"))
	if err != nil {
		return nil, 0, err
	}
	defer func() {
		if lock != nil {
			lock.Unlock()
		}
	}()
	jobs, err := liveJobs(home)
	if err != nil {
		return nil, 0, err
	}
	e, err := register(home, j, jobs)
	if err != nil {
		return nil, 0, err
	}
	e.job.WaitingSince = &since
	for saved := false; ; {
		if canStart(&e.job, jobs) {
			e.job.State, e.job.WaitingSince = runningState, nil
			e.job.WaitMS = uint64(time.Since(begun).Milliseconds())
			if err := e.save(); err != nil {
				e.leave()
				return nil, 0, err
			}
			return e, 0, nil
		}
		if !saved {
			if err := e.save(); err != nil {
				e.leave()
				return nil, 0, err
			}
			saved = true
		}
		lock.Unlock()
		var stopped os.Signal
		select {
		case stopped = <-signals:
		case <-time.After(pollQueue):
		}
		if lock, err = kit.Lock(filepath.Join(home, "jobs.lock")); err == nil && stopped == nil {
			jobs, err = liveJobs(home)
		}
		if err != nil || stopped != nil {
			e.job.WaitMS = uint64(time.Since(begun).Milliseconds())
			e.leave()
			return e, number(stopped), err
		}
	}
}

func register(home string, j job, jobs []*job) (*entry, error) {
	parentID := os.Getenv(parentEnv)
	parent := slices.IndexFunc(jobs, func(other *job) bool { return other.ID == parentID && other.State == runningState })
	dir := filepath.Join(home, "jobs")
	if err := os.MkdirAll(dir, 0o777); err != nil {
		return nil, err
	}
	slot, err := os.MkdirTemp(dir, "job-")
	if err != nil {
		return nil, err
	}
	live, err := kit.Lock(filepath.Join(slot, "live"))
	if err != nil {
		return nil, errors.Join(err, os.RemoveAll(slot))
	}
	e := &entry{home: home, slot: slot, live: live, job: j}
	if e.held, err = kit.Lock(filepath.Join(slot, "held")); err != nil {
		e.leave()
		return nil, err
	}
	e.job.ID, e.job.State, e.job.PID = filepath.Base(slot), waitingState, os.Getpid()
	e.job.Root = e.job.ID
	if len(jobs) > 0 {
		e.job.Order = jobs[len(jobs)-1].Order + 1
	}
	if parent >= 0 {
		e.job.Parent, e.job.Root, e.job.Agent = &jobs[parent].ID, jobs[parent].Root, jobs[parent].Agent
	}
	return e, nil
}

// liveJobs 按取号次序列出还活着的，顺手收拾已经死了的。调用时要持有 jobs.lock。
func liveJobs(home string) ([]*job, error) {
	entries, err := os.ReadDir(filepath.Join(home, "jobs"))
	if err != nil && !errors.Is(err, fs.ErrNotExist) {
		return nil, err
	}
	var jobs []*job
	for _, item := range entries {
		if !item.IsDir() || !strings.HasPrefix(item.Name(), "job-") {
			continue
		}
		slot := filepath.Join(home, "jobs", item.Name())
		busy, err := kit.LockBusy(filepath.Join(slot, "live"))
		if err != nil {
			return nil, err
		}
		data, readErr := os.ReadFile(filepath.Join(slot, "job.json"))
		var j job
		if readErr == nil {
			readErr = kit.Decode(data, &j)
		}
		switch {
		case !busy:
			if readErr == nil {
				if err := reclaim(slot, &j); err != nil {
					warn("reclaim", "没收拾干净 %s 留下的进程或临时目录，下次再试：%v", j.Directory, err)
					continue
				}
			}
			_ = os.RemoveAll(slot) // Windows 上可能有人正开着，下次再删
		case readErr == nil:
			jobs = append(jobs, &j)
		case !errors.Is(readErr, fs.ErrNotExist):
			return nil, readErr
		}
	}
	slices.SortFunc(jobs, func(a, b *job) int { return cmp.Compare(a.Order, b.Order) })
	return jobs, nil
}

// reclaim 收拾被强行杀掉的执行器留下的进程和临时目录。命令的进程还拿着 held 才按组号去停，
// 都没了的话组号可能已经是别人的。Windows 上作业在执行器退出时就收走了进程。
func reclaim(slot string, j *job) error {
	if j.Command == nil {
		return nil
	}
	busy, err := kit.LockBusy(filepath.Join(slot, "held"))
	if err == nil && busy {
		err = kit.FinishOrphanGroup(j.Command.PID, 0, stopGrace)
	}
	if err != nil {
		return err
	}
	return os.RemoveAll(j.Command.Scratch)
}

func number(sig os.Signal) syscall.Signal {
	n, _ := sig.(syscall.Signal)
	return n
}
