package main

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const day = 86400
const keep = 30 * day

type signal struct {
	Kind   string  `json:"kind"`
	What   string  `json:"what"`
	Starts []int64 `json:"starts"`
	Last   int64   `json:"last"`
	Active bool    `json:"active"`
	Done   bool    `json:"done" kit:"optional"`
}
type state struct {
	Version uint32             `json:"version"`
	Checked int64              `json:"checked"`
	Signals map[string]*signal `json:"signals"`
}
type sight struct {
	key, kind, what string
	since           *int64
}
type candidate struct {
	ID    string `json:"id"`
	Kind  string `json:"kind"`
	What  string `json:"what"`
	Times int    `json:"times"`
	First int64  `json:"first"`
	Last  int64  `json:"last"`
}

func (c candidate) line() string {
	text, _, _ := strings.Cut(c.What, "\n")
	return fmt.Sprintf("  %s  %s（%d 次）", c.ID, strings.TrimSuffix(text, "\r"), c.Times)
}
func (s *state) absorb(items []sight, now int64) {
	before := map[string]bool{}
	for id, v := range s.Signals {
		before[id] = v.Active
		v.Active = false
	}
	for _, item := range items {
		id := fmt.Sprintf("%016x", kit.FNV1a64(item.key))[:6]
		v := s.Signals[id]
		if v == nil {
			v = &signal{Kind: item.kind}
			s.Signals[id] = v
		}
		if item.since != nil && !slices.Contains(v.Starts, *item.since) {
			v.Starts = append(v.Starts, *item.since)
		}
		if item.since == nil && !before[id] {
			v.Starts = append(v.Starts, now)
		}
		v.What, v.Last, v.Active = item.what, now, true
	}
	for id, v := range s.Signals {
		if now-v.Last > keep {
			delete(s.Signals, id)
			continue
		}
		slices.Sort(v.Starts)
		if len(v.Starts) > 0 {
			newest := v.Starts[len(v.Starts)-1]
			v.Starts = slices.DeleteFunc(v.Starts, func(t int64) bool { return now-t > keep && t != newest })
		}
	}
	s.Checked = now
}
func (s *state) candidates(now int64) []candidate {
	var list []candidate
	for _, id := range slices.Sorted(maps.Keys(s.Signals)) {
		v := s.Signals[id]
		if v.Done {
			continue
		}
		recent := 0
		for _, t := range v.Starts {
			if now-t <= 7*day {
				recent++
			}
		}
		n := len(v.Starts)
		long := v.Active && n > 0 && now-v.Starts[n-1] >= day
		if v.Kind == "flaky" || recent >= 3 || long {
			first := v.Last
			if n > 0 {
				first = v.Starts[0]
			}
			list = append(list, candidate{id, v.Kind, v.What, n, first, v.Last})
		}
	}
	return list
}
func (r *repo) statePath() string { return filepath.Join(r.DataDir(), "issue", "state.json") }
func (r *repo) readState() (*state, error) {
	file := r.statePath()
	data, err := os.ReadFile(file)
	if os.IsNotExist(err) {
		return &state{Signals: map[string]*signal{}}, nil
	}
	if err != nil {
		return nil, err
	}
	var s state
	if err := kit.Decode(data, &s); err != nil {
		return nil, err
	}
	if s.Version != 1 {
		return nil, kit.Errorf("format", "读不懂 %s", file)
	}
	for _, v := range s.Signals {
		if v == nil || !slices.Contains([]string{"flaky", "alarm", "error"}, v.Kind) {
			return nil, kit.Errorf("json", "候选格式不对")
		}
	}
	return &s, nil
}
func (r *repo) update(change func(*state) error) error {
	lock, err := kit.Lock(filepath.Join(r.DataDir(), "issue", "state.lock"))
	if err != nil {
		return err
	}
	defer lock.Unlock()
	s, err := r.readState()
	if err != nil {
		return err
	}
	if err := change(s); err != nil {
		return err
	}
	s.Version = 1
	data, err := json.Marshal(s, json.Deterministic(true), jsontext.WithIndent("  "))
	if err != nil {
		return err
	}
	return kit.WriteAtomic(r.statePath(), data)
}
func (s *state) get(id string) (*signal, error) {
	v := s.Signals[id]
	if v == nil {
		return nil, kit.Errorf("not_found", "没有候选 %s", id)
	}
	return v, nil
}
func (r *repo) settle(id string) (string, error) {
	var what string
	err := r.update(func(s *state) error {
		v, err := s.get(id)
		if err != nil {
			return err
		}
		v.Done = true
		what = v.What
		return nil
	})
	return what, err
}

type summary struct {
	OK      *bool   `json:"ok"`
	Message *string `json:"message"`
	Alarms  *[]struct {
		Kind  string  `json:"kind"`
		Text  *string `json:"text"`
		Since *int64  `json:"since"`
	} `json:"alarms"`
	Failures *[]struct {
		State   string    `json:"state"`
		Block   *string   `json:"block"`
		Tests   *[]string `json:"failed_tests"`
		Updated *int64    `json:"updated_at"`
	} `json:"failures"`
}

func readStatus(name string, s summary, err error) []sight {
	if err != nil || s.OK != nil && !*s.OK {
		why := "没有回答"
		if s.Message != nil {
			why = *s.Message
		}
		return []sight{{"error/" + name, "error", "aigit " + name + " 答不上自己的情况：" + why, nil}}
	}
	var items []sight
	if s.Alarms != nil {
		for _, a := range *s.Alarms {
			text := a.Kind
			if a.Text != nil {
				text = *a.Text
			}
			items = append(items, sight{"alarm/" + name + "/" + a.Kind, "alarm", "aigit " + name + " 的警报：" + text, a.Since})
		}
	}
	if s.Failures != nil {
		for _, f := range *s.Failures {
			if f.State != "flaky" {
				continue
			}
			which := "未知"
			if f.Block != nil {
				which = *f.Block
			}
			if f.Tests != nil && len(*f.Tests) > 0 {
				which = strings.Join(*f.Tests, "、")
			}
			items = append(items, sight{"flaky/" + name + "/" + which, "flaky", "测试时好时坏：" + which, f.Updated})
		}
	}
	return items
}
func (r *repo) tick() error {
	enabled, err := r.ConfigBool("aigit-issue.collect", true)
	if err != nil || !enabled {
		return err
	}
	s, err := r.readState()
	if err != nil || time.Now().Unix()-s.Checked < 600 {
		return err
	}
	names, err := r.ConfigAll("aigit.status", false)
	if err != nil {
		return err
	}
	slices.Sort(names)
	names = slices.Compact(names)
	// 自己的警报就是还没记的候选，再收进来会无限套下去。
	names = slices.DeleteFunc(names, func(name string) bool { return name == "issue" })
	var items []sight
	var pending []string
	for _, name := range names {
		data := r.StatusSnapshot(name)
		if data == nil {
			pending = append(pending, name)
			continue
		}
		var reply summary
		err := kit.Decode(data, &reply)
		items = append(items, readStatus(name, reply, err)...)
	}
	var mu sync.Mutex
	var wg sync.WaitGroup
	jobs := make(chan string)
	for range min(8, len(pending)) {
		wg.Go(func() {
			for name := range jobs {
				var reply summary
				err := kit.PluginStatus(r.start, name, &reply)
				found := readStatus(name, reply, err)
				mu.Lock()
				items = append(items, found...)
				mu.Unlock()
			}
		})
	}
	for _, name := range pending {
		jobs <- name
	}
	close(jobs)
	wg.Wait()
	now := time.Now().Unix()
	return r.update(func(s *state) error { s.absorb(items, now); return nil })
}

// alarms 把还没记的候选合成一条给人看，不交给正在干活的 agent。
func (r *repo) alarms() ([]any, error) {
	alarms := []any{}
	enabled, err := r.ConfigBool("aigit-issue.collect", true)
	if err != nil || !enabled {
		return alarms, err
	}
	s, err := r.readState()
	if err != nil {
		return alarms, err
	}
	list := s.candidates(time.Now().Unix())
	if len(list) == 0 {
		return alarms, nil
	}
	since := list[0].First
	for _, c := range list {
		since = min(since, c.First)
	}
	text := fmt.Sprintf("%d 个问题反复出现，还没记下。用 aigit issue list 看，值得记的用 aigit issue new --from <候选号>，不值得的用 aigit issue skip <候选号>", len(list))
	return append(alarms, map[string]any{"kind": "candidates", "text": text, "since": since}), nil
}
func (r *repo) registration(app *kit.App, cmd string) error {
	points := []kit.Point{kit.Status}
	if cmd == "status" {
		reg, err := r.CheckPoints("issue", points, "aigit issue install")
		if err != nil {
			return err
		}
		installed := false
		if reg.Complete {
			installed, err = r.DaemonRegistered("issue")
			if err != nil {
				return err
			}
		}
		alarms := []any{}
		text := "没有启用自动收集，记和查照常能用"
		if installed {
			text = "已启用自动收集"
			if alarms, err = r.alarms(); err != nil {
				return err
			}
		}
		app.Say(map[string]any{"ok": true, "installed": installed, "registration": reg, "alarms": alarms, "held": []any{}}, text)
		return nil
	}
	on := cmd == "install"
	result, err := r.SetPoints("issue", points, on)
	if err != nil {
		return err
	}
	// 以前登记过落地事件，现在不听了。
	old, err := r.SetPoints("issue", []kit.Point{kit.OnEvent}, false)
	if err != nil {
		return err
	}
	changed, err := r.Daemon("issue", on)
	if err != nil {
		return err
	}
	text := "已停用自动收集，记下的问题都留着"
	if on {
		text = "已启用：反复出现的问题会攒成候选，在 aigit status 里报"
	}
	app.Say(map[string]any{"ok": true, "installed": on, "changed": changed || result.Changed || old.Changed}, text)
	return nil
}
