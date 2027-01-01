package serve

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"hash/fnv"
	"maps"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/ask"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	rulesName = "rules.jsonl"
	stateName = "state.jsonl"

	// maxWrong 是连续出错几次就停用。
	maxWrong = 10
	// keepState 是会话多久没动静，就忘掉规则替它记着的值。
	keepState = 30 * 24 * time.Hour
	loadWait  = 5 * time.Second
	// 底座自己在这么久里崩了几次，就怀疑刚装上的规则。
	waryFor   = 10 * time.Minute
	waryTimes = 3
)

// fileRow 是一个规则文件存下来的样子。Files 是最近能用的一版，文件写错时接着用它。
type fileRow struct {
	Where   string            `json:"where"`
	Main    string            `json:"main"`
	Hash    string            `json:"hash"`
	Files   map[string]string `json:"files"`
	Loaded  int64             `json:"loaded"`
	Problem string            `json:"problem,omitzero"` // 新的一版错在哪
	At      int64             `json:"at,omitzero"`
}

// ruleRow 是一条规则的近况。
type ruleRow struct {
	Where   string `json:"where"`
	Hash    string `json:"hash"` // 改过文件就重新算
	Fired   int64  `json:"fired,omitzero"`
	Times   int    `json:"times,omitzero"`
	Failed  int64  `json:"failed,omitzero"`
	Error   string `json:"error,omitzero"`
	Streak  int    `json:"streak,omitzero"`  // 连着错了几次
	Stopped string `json:"stopped,omitzero"` // 停用的原因
}

// source 是一个装上了的规则文件。
type source struct {
	name    string
	id      string // 全机唯一
	tried   string // 最近试过的那一版
	used    []string
	rules   []pipe.Listen
	plugins []ask.Plugin
	row     fileRow
}

// rules 是一个仓库的规则。
type rules struct {
	scripts *scripts
	repo    session2
	shelves map[string]*shelf
	files   map[string]*source
	wrong   []string
	table   *store.Table // 第一次有规则时才打开

	mu    sync.Mutex // 管下面两样，hook 和脚本进程那边都会碰
	rows  map[string]*ruleRow
	state *memory
}

// session2 是仓库在哪。
type session2 struct{ common, dir string }

func newRules(s *scripts, common string) *rules {
	return &rules{
		scripts: s, repo: session2{common: common}, shelves: map[string]*shelf{}, files: map[string]*source{}, rows: map[string]*ruleRow{},
	}
}

func (r *rules) open() error {
	if r.table != nil {
		return nil
	}
	table, _, err := store.OpenTable(filepath.Join(dataDir(r.repo.common), rulesName))
	if err != nil {
		return err
	}
	memory, err := openMemory(filepath.Join(dataDir(r.repo.common), stateName))
	if err != nil {
		table.Close()
		return err
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	r.table, r.state = table, memory
	for key, data := range table.Rows() {
		if name, ok := strings.CutPrefix(key, "rule/"); ok {
			row := &ruleRow{}
			if json.Unmarshal(data, row) == nil {
				r.rows[name] = row
			}
		}
	}
	return nil
}

func (r *rules) close() {
	if r.table != nil {
		r.table.Close()
		r.state.table.Close()
	}
}

// refresh 看三处有没有改过，改过的重新装。给出有没有变。
func (r *rules) refresh(g *kit.Git, registry *ask.Registry) bool {
	r.repo.dir = g.WorkTree
	fresh := map[string]*shelf{
		mine:   look(mine, filepath.Join(r.repo.common, "aigit", "rules"), ".git/aigit/rules/", r.shelves[mine]),
		shared: trunk(g, r.shelves[shared]),
	}
	for name, dir := range registry.Rules {
		if name != mine && name != shared {
			fresh[name] = look(name, dir, dir+"/", r.shelves[name])
		}
	}
	if maps.Equal(fresh, r.shelves) {
		return false
	}
	r.wrong = nil
	kept := map[string]bool{}
	for _, name := range slices.Sorted(maps.Keys(fresh)) {
		shelf := fresh[name]
		if shelf.wrong != "" {
			r.wrong = append(r.wrong, shelf.wrong)
		}
		for _, main := range shelf.mains() {
			file := name + "/" + strings.TrimSuffix(main, ".js")
			kept[file] = true
			if err := r.open(); err != nil {
				r.wrong = append(r.wrong, err.Error())
				return true
			}
			r.install(file, main, shelf)
		}
	}
	for name, src := range r.files {
		if !kept[name] {
			delete(r.files, name)
			r.scripts.drop(src.id)
			r.forget(name)
		}
	}
	r.shelves = fresh
	return true
}

// forget 忘掉一个已经没了的文件。记着的值留着，文件可能只是改了名又改回来。
func (r *rules) forget(name string) {
	_ = r.table.Put("file/"+name, nil)
	r.mu.Lock()
	defer r.mu.Unlock()
	for rule := range r.rows {
		if file, _, _ := strings.Cut(rule, "#"); file == name {
			delete(r.rows, rule)
			_ = r.table.Put("rule/"+rule, nil)
		}
	}
}

func digest(files map[string]string, used []string) string {
	sum := fnv.New64a()
	for _, name := range used {
		_, _ = fmt.Fprintf(sum, "%s %d\n%s\n", name, len(files[name]), files[name])
	}
	return fmt.Sprintf("%016x", sum.Sum64())
}

// install 装一个文件。和上次试的一样就不动，新的写错了就接着用上一版。
func (r *rules) install(name, main string, from *shelf) {
	src := r.files[name]
	if src == nil {
		src = &source{name: name, id: r.repo.common + " " + name}
		r.files[name] = src
		if data, ok := r.table.Rows()["file/"+name]; ok {
			_ = json.Unmarshal(data, &src.row)
		}
	} else if digest(from.files, src.used) == src.tried {
		return
	}
	load := &pipe.Load{
		File: src.id, Name: name, Main: main, Files: from.files, Repo: r.repo.common, Dir: r.repo.dir, Config: configOf(name), Ops: insideOps(),
	}
	now := time.Now().UnixMilli()
	got := r.scripts.load(r, load)
	src.used = got.Used
	if len(src.used) == 0 {
		src.used = []string{main}
	}
	src.tried = digest(from.files, src.used)
	if got.Error == "" {
		good := map[string]string{}
		for _, file := range got.Used {
			good[file] = from.files[file]
		}
		if src.row.Hash != src.tried || src.row.Loaded == 0 {
			src.row.Loaded = now
		}
		src.row = fileRow{Where: from.show + main, Main: main, Hash: src.tried, Files: good, Loaded: src.row.Loaded}
		src.take(got.Rules)
	} else {
		if src.rules == nil && src.row.Files != nil {
			// 底座重起过，把存下的那一版装回来。
			load.Files, load.Main = src.row.Files, src.row.Main
			if again := r.scripts.load(r, load); again.Error == "" {
				src.take(again.Rules)
			}
		}
		src.row.Where, src.row.Main, src.row.Problem, src.row.At = from.show+main, main, got.Error, now
	}
	_ = r.table.Put("file/"+name, src.row)
	r.settle(src)
}

// take 收下装好的几条规则。
func (src *source) take(all []pipe.Listen) { src.rules = all }

// settle 给每条规则起名，文件改过的重新算出错次数。
func (r *rules) settle(src *source) {
	src.plugins = nil
	r.mu.Lock()
	defer r.mu.Unlock()
	kept := map[string]bool{}
	for i, l := range src.rules {
		name := src.name
		switch {
		case l.Name != "":
			name += "#" + l.Name
		case len(src.rules) > 1:
			name += fmt.Sprintf("#%d", i+1)
		}
		where := fmt.Sprintf("%s:%d", src.row.Where, l.Line)
		kept[name] = true
		p, err := ask.Listening(name, src.name, where, pipe.Rule{File: src.id, At: i}, l)
		row := r.rows[name]
		if row == nil || row.Hash != src.row.Hash {
			row = &ruleRow{Hash: src.row.Hash}
			r.rows[name] = row
		}
		row.Where = where
		if err != nil {
			row.Stopped = kit.AsError(err).Message
		}
		if r.scripts.wary && row.Stopped == "" && time.Since(time.UnixMilli(src.row.Loaded)) < waryFor {
			row.Stopped = fmt.Sprintf("底座 %d 分钟内崩了 %d 次，先停用刚装上的规则", int(waryFor.Minutes()), waryTimes)
		}
		_ = r.table.Put("rule/"+name, row)
		src.plugins = append(src.plugins, p)
	}
	for name := range r.rows {
		if file, _, _ := strings.Cut(name, "#"); file == src.name && !kept[name] {
			delete(r.rows, name)
			_ = r.table.Put("rule/"+name, nil)
		}
	}
}

// configOf 是一个规则文件的设置写在 git 配置的哪里。插件带来的就是插件自己的设置。
func configOf(name string) string {
	from, file, _ := strings.Cut(name, "/")
	if from == mine || from == shared {
		return "aigit-agent.rule." + file + "."
	}
	return "aigit." + from + "."
}

// plugins 是此刻起作用的规则。
func (r *rules) plugins(registry *ask.Registry) (all []ask.Plugin) {
	r.mu.Lock()
	defer r.mu.Unlock()
	for _, name := range slices.Sorted(maps.Keys(r.files)) {
		for _, p := range r.files[name].plugins {
			if r.rows[p.Name].Stopped == "" && !registry.Off(p.Name) {
				all = append(all, p)
			}
		}
	}
	return all
}

// done 记下一条规则又运行了一次。连着错够了就停用，给出是不是刚停。
func (r *rules) done(p *ask.Plugin, a store.Answer) (stopped bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	row := r.rows[p.Name]
	if row == nil {
		return false
	}
	row.Fired, row.Times = time.Now().UnixMilli(), row.Times+1
	if a.Error == "" {
		row.Streak = 0
	} else {
		row.Failed, row.Error, row.Streak = row.Fired, a.Error, row.Streak+1
		if row.Streak >= maxWrong && row.Stopped == "" {
			row.Stopped, stopped = fmt.Sprintf("连着出错 %d 次", maxWrong), true
		}
	}
	_ = r.table.Put("rule/"+p.Name, row)
	return stopped
}

// problems 给状态看：写错的文件和停用的规则。不需要服务在跑。
func ruleProblems(common string) (all []string) {
	rows, _, err := store.ReadTable(filepath.Join(dataDir(common), rulesName))
	if err != nil {
		return nil
	}
	for _, key := range slices.Sorted(maps.Keys(rows)) {
		kind, name, _ := strings.Cut(key, "/")
		if kind == "file" {
			var row fileRow
			if json.Unmarshal(rows[key], &row) == nil && row.Problem != "" {
				using := "还没有能用的一版"
				if row.Files != nil {
					using = "接着用上一版"
				}
				all = append(all, fmt.Sprintf("规则文件 %s 写错了，%s：%s", name, using, row.Problem))
			}
			continue
		}
		var row ruleRow
		if json.Unmarshal(rows[key], &row) == nil && row.Stopped != "" {
			text := fmt.Sprintf("规则 %s 停用了：%s。改过 %s 后自动恢复", name, row.Stopped, row.Where)
			if row.Error != "" {
				text += "。最近一次的错：" + row.Error
			}
			all = append(all, text)
		}
	}
	return all
}

// memory 是规则记着的值，分规则文件、分会话。
type memory struct {
	table *store.Table
	rows  map[string]*remembered
}

type remembered struct {
	At     int64                     `json:"at"`
	Values map[string]jsontext.Value `json:"values"`
}

func openMemory(path string) (*memory, error) {
	table, _, err := store.OpenTable(path)
	if err != nil {
		return nil, err
	}
	m := &memory{table: table, rows: map[string]*remembered{}}
	old := time.Now().Add(-keepState).UnixMilli()
	for key, data := range table.Rows() {
		row := &remembered{}
		_, of, _ := strings.Cut(key, " ")
		if json.Unmarshal(data, row) != nil || of != "" && row.At < old {
			_ = table.Put(key, nil)
			continue
		}
		m.rows[key] = row
	}
	return m, nil
}

func (r *rules) recall(file, of string) map[string]jsontext.Value {
	r.mu.Lock()
	defer r.mu.Unlock()
	if row := r.state.rows[file+" "+of]; row != nil {
		return maps.Clone(row.Values)
	}
	return map[string]jsontext.Value{}
}

func (r *rules) remember(file string, sets []pipe.Set) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	changed := map[string]bool{}
	for _, set := range sets {
		key := file + " " + set.Of
		row := r.state.rows[key]
		if row == nil {
			row = &remembered{Values: map[string]jsontext.Value{}}
			r.state.rows[key] = row
		}
		if row.At = time.Now().UnixMilli(); set.Value.Kind() == 'n' {
			delete(row.Values, set.Key)
		} else {
			row.Values[set.Key] = set.Value
		}
		changed[key] = true
	}
	for key := range changed {
		if err := r.state.table.Put(key, r.state.rows[key]); err != nil {
			return err
		}
	}
	return nil
}

// RuleView 是给外面看的一条规则。
type RuleView struct {
	Name   string         `json:"name"`
	Where  string         `json:"where"`
	Match  jsontext.Value `json:"match"`
	Answer bool           `json:"answer"`
	State  string         `json:"state"` // on 在用，off 停用了，stopped 出错太多被停用，broken 新的一版写错了
	Why    string         `json:"why,omitzero"`
	Fired  int64          `json:"fired"` // 最近一次运行，没有是 0
	Times  int            `json:"times"`
	Failed int64          `json:"failed"`
	Error  string         `json:"error,omitzero"`
}

func (r *rules) views(registry *ask.Registry) []RuleView {
	r.mu.Lock()
	defer r.mu.Unlock()
	views := []RuleView{}
	for _, name := range slices.Sorted(maps.Keys(r.files)) {
		src := r.files[name]
		for i, p := range src.plugins {
			row := r.rows[p.Name]
			v := RuleView{
				Name: p.Name, Where: p.Where, Match: src.rules[i].Match, Answer: src.rules[i].Answer, State: "on",
				Fired: row.Fired, Times: row.Times, Failed: row.Failed, Error: row.Error,
			}
			switch {
			case registry.Off(p.Name):
				v.State = "off"
			case row.Stopped != "":
				v.State, v.Why = "stopped", row.Stopped
			case src.row.Problem != "":
				v.State, v.Why = "broken", "新的一版写错了，接着用上一版："+src.row.Problem
			}
			views = append(views, v)
		}
		if len(src.plugins) == 0 && src.row.Problem != "" {
			views = append(views, RuleView{Name: name, Where: src.row.Where, Match: jsontext.Value("null"), State: "broken", Why: src.row.Problem})
		}
	}
	return views
}

// behind 等一组听完 e 之前的事件，再问它。等不到也照问，不让 agent 久等。
func (r *repo) behind(ctx context.Context, registry *ask.Registry, e *event.Event) {
	late := time.NewTimer(time.Second)
	defer late.Stop()
	for _, group := range registry.Ordered(e) {
		for {
			r.mu.Lock()
			at, moved := r.cursors[group], r.moved
			r.mu.Unlock()
			if at+1 >= e.Seq {
				break
			}
			select {
			case <-moved:
			case <-late.C:
				return
			case <-ctx.Done():
				return
			}
		}
	}
}
