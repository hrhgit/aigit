package serve

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/json/jsontext"
	"fmt"
	"math/rand/v2"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/ask"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const flowsName = "flows.jsonl"

type flowBook struct {
	mu      sync.Mutex
	table   *store.Table
	rows    map[string]flow
	active  map[string]bool
	running map[string]context.CancelFunc
}

type overview struct {
	ID      string `json:"id"`
	Rule    string `json:"rule"`
	Session string `json:"session"`
	Seq     uint64 `json:"seq"`
	State   string `json:"state"`
	Error   string `json:"error"`
}

type flow struct {
	overview
	Place  session.Place  `json:"place"`
	Where  string         `json:"where"`
	Event  jsontext.Value `json:"event"`
	Replay pipe.Replay    `json:"replay"`
	Steps  []step         `json:"steps"`
}

type step struct {
	pipe.Action
	Since uint64 `json:"since"`
	At    int64  `json:"at"`
}

func (f flow) active() bool { return f.State == "running" || f.State == "queued" }
func (f flow) same(other flow) bool {
	return f.Place.Repo == other.Place.Repo && f.Rule == other.Rule && f.Session == other.Session
}

func decodeSchedule[T any](rows map[string]jsontext.Value, bad int) (map[string]T, error) {
	if bad != 0 {
		return nil, kit.Errorf("data", "流程或定时有 %d 行读不出来", bad)
	}
	all := map[string]T{}
	for k, data := range rows {
		var item T
		if err := kit.Decode(data, &item); err != nil {
			return nil, kit.Errorf("data", "%s 读不出来：%v", k, err)
		}
		all[k] = item
	}
	return all, nil
}

func checkSchedules(home wire.Home) error {
	rows, bad, err := store.ReadTable(home.Path(flowsName))
	if err != nil {
		return err
	}
	if _, err = decodeSchedule[flow](rows, bad); err != nil {
		return err
	}
	rows, bad, err = store.ReadTable(home.Path(timersName))
	if err != nil {
		return err
	}
	_, err = decodeSchedule[alarm](rows, bad)
	return err
}

func (s *Service) openSchedules() error {
	var err error
	var bad int
	b := &s.jobs
	b.table, bad, err = store.OpenDurable(s.home.Path(flowsName))
	if err != nil {
		return err
	}
	b.rows, err = decodeSchedule[flow](b.table.Rows(), bad)
	if err != nil {
		return err
	}
	b.running = map[string]context.CancelFunc{}
	b.active = map[string]bool{}
	for id, f := range b.rows {
		if f.active() {
			b.active[id] = true
		}
	}
	t := &s.alarms
	t.table, bad, err = store.OpenDurable(s.home.Path(timersName))
	if err != nil {
		return err
	}
	t.rows, err = decodeSchedule[alarm](t.table.Rows(), bad)
	t.clocks = map[string]*time.Timer{}
	return err
}

func (s *Service) scheduled() bool {
	s.jobs.mu.Lock()
	busy := len(s.jobs.running) > 0
	s.jobs.mu.Unlock()
	s.alarms.mu.Lock()
	defer s.alarms.mu.Unlock()
	return busy || len(s.alarms.clocks) > 0
}

func (s *Service) resumeSchedules() {
	b, t := &s.jobs, &s.alarms
	b.mu.Lock()
	var active []flow
	for id := range b.active {
		active = append(active, b.rows[id])
	}
	b.mu.Unlock()
	t.mu.Lock()
	var pending []alarm
	for _, a := range t.rows {
		if a.Next != 0 || a.Firing != 0 {
			pending = append(pending, a)
		}
	}
	t.mu.Unlock()
	for _, f := range active {
		s.wake(f.Place)
		b.mu.Lock()
		if b.rows[f.ID].State == "running" {
			s.begin(f)
		}
		b.mu.Unlock()
	}
	for _, a := range pending {
		s.wake(a.Place)
		if r, err := s.open(a.Place); err == nil {
			t.mu.Lock()
			if t.rows[a.key()] == a {
				s.arm(r, a, true)
			}
			t.mu.Unlock()
		}
	}
}

// save 先一起落盘，再让新状态可见。更新队列时不能只保存一半。
func (b *flowBook) save(changed ...flow) error {
	rows := make([]store.Row, 0, len(changed))
	for i, f := range changed {
		if !f.active() {
			changed[i].Replay.Source.Files = nil
		}
		rows = append(rows, store.Row{Key: f.ID, Value: changed[i]})
	}
	if err := b.table.Save(rows...); err != nil {
		return err
	}
	for _, f := range changed {
		b.rows[f.ID] = f
		if f.active() {
			b.active[f.ID] = true
		} else {
			delete(b.active, f.ID)
		}
		if stop := b.running[f.ID]; stop != nil && !f.active() {
			stop()
			delete(b.running, f.ID)
		}
	}
	return nil
}

// 同一个触发事件在保存游标之前重来，仍然指向原来那一份。
func (s *Service) trigger(r *repo, p *ask.Plugin, e *event.Event) error {
	hash := sha256.Sum256([]byte(r.common + "\x00" + p.Name + "\x00" + e.ID))
	id := fmt.Sprintf("%x", hash[:16])
	input, err := r.with(e, p.Want())
	if err != nil {
		return err
	}
	f := flow{
		overview: overview{ID: id, Rule: p.Name, Session: e.Session, Seq: e.Seq, State: "running"},
		Place:    session.Place{Dir: e.Dir, Repo: e.Repo, Cwd: e.Cwd},
		Where:    p.Where, Event: input, Replay: *p.Flow,
	}
	f.Replay.Seed, f.Replay.At = rand.Uint64(), time.Now().UnixMilli()
	b := &s.jobs
	b.mu.Lock()
	defer b.mu.Unlock()
	if _, ok := b.rows[id]; ok {
		return nil
	}
	var changed []flow
	for id := range b.active {
		old := b.rows[id]
		if !f.same(old) {
			continue
		}
		switch p.Mode {
		case "queue":
			f.State = "queued"
		case "replace":
			old.State = "cancelled"
			changed = append(changed, old)
		default:
			f.State = "ignored"
		}
	}
	if err := b.save(append(changed, f)...); err != nil {
		return err
	}
	if f.State == "running" {
		s.begin(f)
	}
	return nil
}

// begin 在拿着 jobs.mu 时调。每个运行中的流程只有一个协程记步骤。
func (s *Service) begin(f flow) {
	b := &s.jobs
	if b.running[f.ID] != nil {
		return
	}
	ctx, cancel := context.WithCancel(s.ctx)
	b.running[f.ID] = cancel
	go s.guard("flow", func() {
		r, err := s.open(f.Place)
		var state, problem string
		if err != nil {
			state, problem = "failed", err.Error()
		} else {
			state, problem = s.drive(ctx, r, &f)
		}
		b.mu.Lock()
		if ctx.Err() != nil {
			b.mu.Unlock()
			return
		}
		f.State, f.Error = state, problem
		err = s.end(f)
		b.mu.Unlock()
		if err != nil {
			s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{f.Place.Dir}})
			return
		}
		if r == nil {
			return
		}
		answer := store.Answer{Seq: f.Seq, By: f.Rule, Where: f.Where, TookMS: time.Now().UnixMilli() - f.Replay.At, Error: problem}
		_ = r.log.SaveAnswer(answer)
		r.mu.Lock()
		defer r.mu.Unlock()
		if src := r.rules.files[f.Replay.Source.Name]; src != nil && src.row.Hash == f.Replay.Hash {
			if r.rules.done(&ask.Plugin{Name: f.Rule}, answer) {
				r.rebuild()
				s.followAll(r)
			}
		}
	})
}

// end 完成或取消一份时，把同组排在最前面的一份同时改成运行中。
func (s *Service) end(f flow) error {
	b := &s.jobs
	if b.rows[f.ID].State != "running" {
		return b.save(f)
	}
	var next flow
	for id := range b.active {
		other := b.rows[id]
		if other.State == "queued" && other.same(f) && (next.ID == "" || other.Seq < next.Seq) {
			next = other
		}
	}
	if next.ID == "" {
		return b.save(f)
	}
	next.State = "running"
	if err := b.save(f, next); err != nil {
		return err
	}
	s.begin(next)
	return nil
}

func flows(c *Call) (any, error) {
	r, err := c.repo()
	if err != nil {
		return nil, err
	}
	b := &c.s.jobs
	b.mu.Lock()
	defer b.mu.Unlock()
	do, _ := c.Args["do"].(string)
	id, _ := c.Args["id"].(string)
	if do == "show" || do == "cancel" {
		f, ok := b.rows[id]
		if !ok || f.Place.Repo != r.common {
			return nil, kit.Errorf("not_found", "没有流程 %s", id)
		}
		if do == "cancel" && f.active() {
			f.State = "cancelled"
			if err := c.s.end(f); err != nil {
				return nil, err
			}
		}
		return map[string]any{"flow": f.overview, "event": f.Event, "steps": f.Steps, "results": f.Replay.Results}, nil
	}
	if do != "" {
		return nil, kit.Errorf("usage", "flows 可以写 show 或 cancel")
	}
	type view struct {
		overview
		Step    int           `json:"step"`
		Waiting []pipe.Action `json:"waiting"`
	}
	var all []view
	for _, f := range b.rows {
		if f.Place.Repo != r.common || !f.active() && f.State != "unsure" && f.State != "failed" && c.Args["all"] != true {
			continue
		}
		v := view{overview: f.overview, Step: len(f.Steps)}
		if f.active() {
			for i, step := range f.Steps {
				if !f.resolved(i) {
					v.Waiting = append(v.Waiting, step.Action)
				}
			}
		}
		all = append(all, v)
	}
	slices.SortFunc(all, func(a, b view) int {
		if a.Seq != b.Seq {
			return cmp.Compare(a.Seq, b.Seq)
		}
		return strings.Compare(a.ID, b.ID)
	})
	return map[string]any{"flows": all}, nil
}
