package main

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"io"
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
	Told   bool    `json:"told" kit:"optional"`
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
func (s *state) fresh() []candidate {
	return slices.DeleteFunc(s.candidates(time.Now().Unix()), func(c candidate) bool { return s.Signals[c.ID].Told })
}
func (r *repo) events() error {
	enabled, err := r.ConfigBool("aigit-issue.tell", true)
	if err != nil || !enabled {
		return err
	}
	input, err := io.ReadAll(os.Stdin)
	if err != nil {
		return err
	}
	var change *string
	for line := range strings.Lines(string(input)) {
		var event struct {
			Kind   string  `json:"kind"`
			Change *string `json:"change"`
		}
		if kit.Decode([]byte(line), &event) == nil && event.Kind == "landed" && event.Change != nil {
			change = event.Change
		}
	}
	if change == nil {
		return nil
	}
	s, err := r.readState()
	if err != nil || len(s.fresh()) == 0 {
		return err
	}
	return r.update(func(s *state) error {
		list := s.fresh()
		if len(list) == 0 {
			return nil
		}
		var lines []string
		for _, c := range list {
			lines = append(lines, c.line())
		}
		text := "这几天反复出现、还没记成问题的：\n" + strings.Join(lines, "\n") + "\n先运行 aigit issue list 看有没有记过。值得记：aigit issue new <英文短名> --from <候选号> --area <哪一块> --title <一句话>。已经记过：aigit issue seen <问题> --from <候选号>。不值得：aigit issue skip <候选号>。不用现在修，这几条只提这一次。"
		if kit.TellResponsible(r.start, *change, "aigit-issue:candidates", text) == nil {
			for _, c := range list {
				s.Signals[c.ID].Told = true
			}
		}
		return nil
	})
}
func (r *repo) registration(app *kit.App, cmd string) error {
	points := []kit.Point{kit.OnEvent}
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
		text := "没有启用自动收集和提醒，记和查照常能用"
		if installed {
			text = "已启用自动收集和提醒"
		}
		app.Say(map[string]any{"ok": true, "installed": installed, "registration": reg, "alarms": []any{}, "held": []any{}}, text)
		return nil
	}
	on := cmd == "install"
	result, err := r.SetPoints("issue", points, on, "landed")
	if err != nil {
		return err
	}
	changed, err := r.Daemon("issue", on)
	if err != nil {
		return err
	}
	text := "已停用自动收集和提醒，记下的问题都留着"
	if on {
		text = "已启用：反复出现的问题会攒成候选，落地后提醒一次"
	}
	app.Say(map[string]any{"ok": true, "installed": on, "changed": changed || result.Changed}, text)
	return nil
}
