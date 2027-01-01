package serve

import (
	"cmp"
	"fmt"
	"strconv"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const timersName = "timers.jsonl"

type alarm struct {
	ID        string        `json:"id"`
	Place     session.Place `json:"place"`
	From      string        `json:"from"`
	At        int64         `json:"at"`
	Every     int64         `json:"every"`
	Missed    string        `json:"missed"`
	Next      int64         `json:"next"`
	Since     uint64        `json:"since"`
	Firing    int64         `json:"firing"`
	Cancelled bool          `json:"cancelled"`
}

func (a alarm) key() string { return a.Place.Repo + "\x00" + a.From + "\x00" + a.ID }

type alarms struct {
	mu     sync.Mutex
	table  *store.Table
	rows   map[string]alarm
	clocks map[string]*time.Timer
}

func timer(c *Call) (any, error) {
	var args struct {
		ID     string `json:"id"`
		At     any    `json:"at"`
		Every  string `json:"every"`
		Missed string `json:"missed"`
		Cancel bool   `json:"cancel"`
	}
	if err := c.decode(&args); err != nil {
		return nil, err
	}
	r, place, err := c.listening()
	if err != nil {
		return nil, err
	}
	a := alarm{ID: cmp.Or(args.ID, c.req.ID), Place: place, From: c.who, Missed: cmp.Or(args.Missed, "latest")}
	if args.Cancel && args.ID == "" {
		return nil, kit.Errorf("usage", "取消定时要写编号")
	}
	if a.Missed != "latest" && a.Missed != "skip" {
		return nil, kit.Errorf("usage", "missed 只能写 latest 或 skip")
	}
	if args.Every != "" {
		d, err := time.ParseDuration(args.Every)
		if err != nil || d < time.Millisecond || d%time.Millisecond != 0 {
			return nil, kit.Errorf("usage", "every 要写正的整毫秒间隔，例如 30m")
		}
		a.Every = d.Milliseconds()
	}
	if args.At != nil {
		text := fmt.Sprint(args.At)
		if ms, ok := args.At.(float64); ok {
			text = strconv.FormatFloat(ms, 'f', -1, 64)
		}
		a.At, err = strconv.ParseInt(text, 10, 64)
		if err != nil {
			at, err := time.Parse(time.RFC3339Nano, text)
			if err != nil {
				return nil, kit.Errorf("usage", "at 要写 Unix 毫秒或带时区的时间")
			}
			a.At = at.UnixMilli()
		}
		if a.At <= 0 {
			return nil, kit.Errorf("usage", "at 要晚于 Unix 起点")
		}
	}
	t := &c.s.alarms
	t.mu.Lock()
	defer t.mu.Unlock()
	if old, ok := t.rows[a.key()]; ok {
		if args.Cancel {
			old.Next, old.Firing, old.Cancelled = 0, 0, true
			return old, t.save(old)
		}
		if old.At != a.At || old.Every != a.Every || old.Missed != a.Missed {
			return nil, kit.Errorf("conflict", "定时 %s 已经用过，改时间请用新编号", a.ID)
		}
		return old, nil
	}
	if args.Cancel {
		return nil, kit.Errorf("not_found", "没有这个定时")
	}
	if a.At == 0 && a.Every == 0 {
		return nil, kit.Errorf("usage", "要写 at 或 every")
	}
	a.Next = a.At
	if a.Next == 0 {
		a.Next = time.Now().UnixMilli() + a.Every
	}
	if err := t.save(a); err != nil {
		return nil, err
	}
	c.s.arm(r, a, false)
	return a, nil
}

// save 后旧的回调即使已经醒来，也要重新核对 Next。
func (t *alarms) save(a alarm) error {
	key := a.key()
	if err := t.table.Save(store.Row{Key: key, Value: a}); err != nil {
		return err
	}
	t.rows[key] = a
	if old := t.clocks[key]; old != nil {
		old.Stop()
		delete(t.clocks, key)
	}
	return nil
}

// plan 保持原来的节拍。已决定发出的那一次先办完，避免在断点两边选中不同的时刻。
func (a alarm) plan(now int64, restarting bool) alarm {
	skip := restarting && a.Missed == "skip"
	if a.Next == 0 || a.Next > now || (a.Firing != 0 && !skip) {
		return a
	}
	due := a.Next
	a.Next = 0
	if a.Every > 0 {
		due += (now - due) / a.Every * a.Every
		a.Next = due + a.Every
	}
	if !skip {
		a.Firing = due
	}
	return a
}

// arm 在持有 alarms.mu 时调用。只在到点时醒来。
func (s *Service) arm(r *repo, a alarm, restarting bool) {
	t := &s.alarms
	if a.Next == 0 && a.Firing == 0 {
		return
	}
	delay := time.Until(time.UnixMilli(a.Next))
	if a.Firing != 0 {
		delay = 0
	}
	missed := restarting && delay <= 0
	t.clocks[a.key()] = time.AfterFunc(delay, func() {
		s.guard("timer", func() {
			if err := s.fireTimer(r, a, missed); err != nil {
				s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{a.Place.Dir}})
			}
		})
	})
}

func (s *Service) fireTimer(r *repo, a alarm, missed bool) error {
	t := &s.alarms
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.rows[a.key()] != a || s.ctx.Err() != nil {
		return nil
	}
	now := time.Now().UnixMilli()
	planned := a.plan(now, missed)
	if planned != a {
		if a.Firing == 0 && planned.Firing != 0 {
			planned.Since = r.log.Last()
		}
		if err := t.save(planned); err != nil {
			return err
		}
	}
	if planned.Firing != 0 {
		die("timer.before")
		e := &event.Event{V: event.Version, ID: fmt.Sprintf("timer/%q/%q/%d", a.From, a.ID, planned.Firing), Type: event.TimerFired, At: now, Repo: r.common, Dir: a.Place.Dir, Cwd: a.Place.Cwd, Data: event.Fired{ID: a.ID, Due: planned.Firing}}
		if a.From != "" {
			e.Cause = &a.From
		}
		// 只有重启接手未结清的一次才查磁盘。期间别的事件可能已把这条挤出内存。
		recorded := false
		if a.Firing != 0 {
			if err := r.log.Visit(a.Since, func(old *event.Event) {
				if old.ID == e.ID {
					recorded = true
				}
			}); err != nil {
				return err
			}
		}
		if !recorded {
			if err := r.log.AppendDurable(e); err != nil {
				return err
			}
		}
		die("timer.called")
		planned.Firing, planned.Since = 0, 0
		if err := t.save(planned); err != nil {
			return err
		}
		die("timer.saved")
	}
	s.arm(r, planned, false)
	return nil
}
