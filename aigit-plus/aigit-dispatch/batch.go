package main

import (
	"encoding/json/jsontext"
	"os"
	"sync"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// dispatch-state 只给开工、续做和收场所需的字段。完整计划由 start 返回。
type card struct {
	ID         string  `json:"id"`
	Revision   string  `json:"dispatch_revision"`
	State      string  `json:"state"`
	Dir        string  `json:"dir"`
	To         *string `json:"to" kit:"nullable"`
	Agent      *string `json:"agent" kit:"nullable"`
	Start      int64   `json:"start"`
	Model      *string `json:"model"`
	Execution  *string `json:"execution"`
	Result     *string `json:"result"`
	ResultFrom *string `json:"result_from"`
	ResumeOnly bool    `json:"resume_only" kit:"optional"`
	Order      *struct {
		At  int64   `json:"at"`
		Say *string `json:"say"`
	} `json:"order"`
	Wait        *waiting `json:"wait"`
	Message     *string  `json:"message"`
	Append      *string  `json:"append"`
	AppendError *struct {
		Message string `json:"message"`
	} `json:"append_error"`
	Launch *struct {
		Error *string `json:"error"`
	} `json:"launch"`
	Wanted bool `json:"wanted"`
}

type waiting struct {
	Reason         string `json:"reason"`
	CheckAt        int64  `json:"check_at"`
	StartedOrderAt *int64 `json:"started_order_at"`
}

func (c *card) hasResult() bool { return c.Execution != nil && c.Result != nil && c.ResultFrom == nil }
func (c *card) quotaWait() bool { return c.Wait != nil && c.Wait.Reason == "quota" }
func value(s *string) string {
	if s == nil {
		return ""
	}
	return *s
}

type batch struct {
	Cards   map[string]jsontext.Value `json:"cards"`
	Claimed []string                  `json:"claimed"`
	dirs    map[string]bool
}

func (d *dispatch) read(ids ...string) (*batch, error) {
	var b batch
	if err := command(d.cwd, &b, append([]string{"card", "dispatch-state"}, ids...)...); err != nil {
		return nil, err
	}
	b.dirs = make(map[string]bool)
	for _, dir := range b.Claimed {
		b.dirs[dir] = true
		b.dirs[kit.DirKey(dir)] = true
	}
	return &b, nil
}

func (b *batch) claimed(dir string) bool { return b.dirs[dir] || b.dirs[kit.DirKey(dir)] }
func (b *batch) lookup(id string) (*card, error) {
	var c card
	if err := kit.Checked(b.Cards[id], &c, "aigit card dispatch-state"); err != nil {
		return nil, err
	}
	if c.Wanted && c.To == nil {
		return nil, kit.Errorf("protocol", "任务卡状态缺少宿主")
	}
	return &c, nil
}

func (d *dispatch) show(id string) (*card, error) {
	b, err := d.read(id)
	if err != nil {
		return nil, err
	}
	return b.lookup(id)
}

// 一次写卡会再次通知所有到点的卡，先逐卡拿锁再一起读取。每张卡做完就释放自己的锁。
func (d *dispatch) cards(ids []string) error {
	if err := os.MkdirAll(d.root, 0o777); err != nil {
		return err
	}
	locks := map[string]*kit.FileLock{}
	defer func() {
		for _, lock := range locks {
			lock.Unlock()
		}
	}()
	var locked []string
	for _, id := range ids {
		lock, err := kit.TryLock(d.file(id, "lock"))
		if err != nil {
			return err
		}
		if lock == nil {
			continue
		}
		busy, err := kit.LockBusy(d.file(id, "host-lock"))
		if err != nil || busy {
			lock.Unlock()
			if err != nil {
				return err
			}
			continue
		}
		locks[id] = lock
		if err := remove(d.file(id, "stop")); err != nil {
			return err
		}
		locked = append(locked, id)
	}
	if len(locked) == 0 {
		return nil
	}
	b, err := d.read(locked...)
	if err != nil {
		return err
	}
	round := make(quotaRound)
	var jobs sync.WaitGroup

	results := make([]error, len(locked))
	var result error
	for i, id := range locked {
		c, err := b.lookup(id)
		if err != nil {
			if logErr := d.writeLog(id, err.Error()); logErr != nil {
				result = logErr
				break
			}
			result = err
		}
		var wait *quotaWait
		if err == nil && c.Wanted {
			wait, err = round.recheck(d, c)
			if err != nil {
				result = err
				break
			}
		}
		lock := locks[id]
		delete(locks, id)
		if wait == nil {
			lock.Unlock()
			continue
		}
		w := worker{dispatch: d, id: id, lock: lock, quota: wait}
		jobs.Go(func() {
			defer lock.Unlock()
			results[i] = w.run(b, c)
		})
	}
	jobs.Wait()
	for _, err := range results {
		if result == nil {
			result = err
		}
	}
	return result
}
