package serve

import (
	"bufio"
	"cmp"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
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
	// tryLast 是拿最近多少条真实事件来试。
	tryLast = 1000
	tryFor  = 30 * time.Second
	tryOne  = 5 * time.Second
)

// listRules 是 rules 操作：列出来、试一个、停用和恢复。
func listRules(c *Call) (any, error) {
	place, ok := locate(c.req.Cwd)
	if !ok {
		return nil, kit.Errorf("no_repo", "这里不是接入 aigit 的仓库")
	}
	r, err := c.s.open(place)
	if err != nil {
		return nil, err
	}
	registry, err := c.s.registry(r, place)
	if err != nil {
		return nil, err
	}
	do, _ := c.Args["do"].(string)
	what, _ := c.Args["what"].(string)
	if do != "" && what == "" {
		return nil, kit.Errorf("usage", "写明是哪条规则，用 aigit agent rules 看名字")
	}
	switch do {
	case "":
		r.mu.Lock()
		wrong := append([]string{}, r.rules.wrong...)
		r.mu.Unlock()
		return map[string]any{"rules": r.rules.views(registry), "problems": wrong}, nil
	case "off", "on":
		if err := r.turn(registry, what, do == "on"); err != nil {
			return nil, err
		}
		if registry, err = c.s.registry(r, place); err != nil {
			return nil, err
		}
		views := slices.DeleteFunc(r.rules.views(registry), func(v RuleView) bool { return !under(v.Name, what) })
		return map[string]any{"rules": views, "problems": []string{}}, nil
	case "try":
		from, _ := c.Args["from"].(string)
		return c.s.try(r, c.req.Cwd, what, from)
	}
	return nil, kit.Errorf("usage", "能写 try、off、on，没有 %s", do)
}

// under 看一条规则是不是叫这个名字，或在叫这个名字的文件里。
func under(name, what string) bool {
	file, _, _ := strings.Cut(name, "#")
	return name == what || file == what
}

// turn 在这台机器上停用或恢复一条规则，或一个文件里的全部。
func (r *repo) turn(registry *ask.Registry, what string, on bool) error {
	if !slices.ContainsFunc(r.rules.views(registry), func(v RuleView) bool { return under(v.Name, what) }) {
		return kit.Errorf("not_found", "没有规则 %s，用 aigit agent rules 看名字", what)
	}
	g := &kit.Git{CommonDir: r.common, GitDir: r.common, WorkTree: home(r.common)}
	if !on {
		if registry.Off(what) {
			return nil
		}
		_, err := g.Run(nil, "config", "--local", "--add", offKey, what)
		return err
	}
	if file, _, one := strings.Cut(what, "#"); one && registry.Off(file) {
		return kit.Errorf("usage", "停用的是整个 %s，要恢复就写 %s", file, file)
	}
	for _, v := range r.rules.views(registry) {
		// 停用过文件又单独停用过其中一条的，恢复文件时一起恢复。
		if under(v.Name, what) {
			_, _ = g.Run(nil, "config", "--local", "--fixed-value", "--unset-all", offKey, v.Name)
		}
	}
	_, _ = g.Run(nil, "config", "--local", "--fixed-value", "--unset-all", offKey, what)
	r.mu.Lock()
	defer r.mu.Unlock()
	r.rules.revive(what)
	r.rebuild()
	return nil
}

const offKey = "aigit-agent.off"

// Tried 是试跑时一条规则处理一条事件的样子。
type Tried struct {
	Seq     uint64      `json:"seq"`
	Type    event.Type  `json:"type"`
	Session string      `json:"session"`
	At      int64       `json:"at"`
	Rule    string      `json:"rule"`
	Where   string      `json:"where"`
	Reply   store.Reply `json:"reply"`
	Would   []Wish      `json:"would"` // 会做什么，没有真做
	Log     []string    `json:"log"`
	Error   string      `json:"error,omitzero"`
}

// Wish 是规则想做、试跑时没做的一件事。
type Wish struct {
	Op   string         `json:"op"`
	Args jsontext.Value `json:"args"`
}

// Trial 是一次试跑的结果。
type Trial struct {
	File    string  `json:"file"`
	Listens int     `json:"listens"` // 里面有几条规则
	Events  int     `json:"events"`  // 看了多少条事件
	Runs    []Tried `json:"runs"`
	Cut     bool    `json:"cut"` // 时间到了，没看完
}

// find 找一个规则文件：装着的按名字找，没装的按路径找。
func (r *rules) find(cwd, what string) (name, main string, from *shelf, err error) {
	bare := strings.TrimSuffix(what, ".js")
	var found []*source
	for _, src := range r.files {
		if src.name == bare || strings.HasSuffix(src.name, "/"+bare) {
			found = append(found, src)
		}
	}
	if len(found) == 1 {
		prefix, _, _ := strings.Cut(found[0].name, "/")
		return found[0].name, found[0].row.Main, r.shelves[prefix], nil
	}
	if len(found) > 1 {
		var names []string
		for _, src := range found {
			names = append(names, src.name)
		}
		slices.Sort(names)
		return "", "", nil, kit.Errorf("usage", "有几个都叫 %s：%s", what, strings.Join(names, "、"))
	}
	path := what
	if !filepath.IsAbs(path) {
		path = filepath.Join(cwd, path)
	}
	if info, err := os.Stat(path); err != nil || info.IsDir() || filepath.Ext(path) != ".js" {
		return "", "", nil, kit.Errorf("not_found", "没有规则文件 %s", what)
	}
	dir, main := filepath.Split(path)
	return "try/" + strings.TrimSuffix(main, ".js"), main, look("try", dir, dir, nil), nil
}

// try 拿真实发生过的事件跑一遍规则，只记下它会做什么。另起一个脚本进程，不碰正在用的。
func (s *Service) try(r *repo, cwd, what, from string) (any, error) {
	r.mu.Lock()
	name, main, files, err := r.rules.find(cwd, what)
	r.mu.Unlock()
	if err != nil {
		return nil, err
	}
	if files.wrong != "" {
		return nil, kit.Errorf("rule", "%s", files.wrong)
	}
	var events []*event.Event
	if from == "" {
		if events, _, err = r.log.Since(r.log.Last()-min(r.log.Last(), tryLast), tryLast); err != nil {
			return nil, err
		}
	} else {
		if !filepath.IsAbs(from) {
			from = filepath.Join(cwd, from)
		}
		if events, err = sampleEvents(from); err != nil {
			return nil, err
		}
	}
	ctx, cancel := context.WithTimeout(s.ctx, tryFor)
	defer cancel()
	run := &tryout{s: s}
	link := &ask.Link{
		Command: s.startScripts,
		Op:      func(up pipe.Up) (any, error) { return run.op(up, cmp.Or(up.Cwd, r.rules.dir), name) },
		Note:    run.note,
	}
	defer link.Close()
	load := r.rules.request("try", name, main, files.files)
	load.Dry = true
	up, problem := link.Call(ctx, pipe.Down{Load: load})
	if problem == "" && up.Loaded != nil {
		problem = up.Loaded.Error
	}
	if problem != "" {
		return nil, kit.Errorf("rule", "%s", problem)
	}
	plugins := make([]ask.Plugin, len(up.Loaded.Rules))
	for i, l := range up.Loaded.Rules {
		where := fmt.Sprintf("%s%s:%d", files.show, main, l.Line)
		if plugins[i], err = ask.Listening(ruleName(name, up.Loaded.Rules, i), name, where, pipe.Rule{File: "try", At: i}, l); err != nil {
			return nil, err
		}
	}
	trial := Trial{File: name, Listens: len(plugins), Runs: []Tried{}}
	for _, e := range events {
		if trial.Cut = ctx.Err() != nil; trial.Cut {
			break
		}
		trial.Events++
		for i := range plugins {
			if heard, waits := plugins[i].Hears(e); heard {
				trial.Runs = append(trial.Runs, run.one(ctx, link, &plugins[i], up.Loaded.Rules[i].Want, e, waits))
			}
		}
	}
	return trial, nil
}

// tryout 收着正在试的这一次做了什么。
type tryout struct {
	s   *Service
	mu  sync.Mutex
	now Tried
}

func (t *tryout) one(ctx context.Context, link *ask.Link, p *ask.Plugin, want []string, e *event.Event, waits bool) Tried {
	t.mu.Lock()
	t.now = Tried{Seq: e.Seq, Type: e.Type, Session: e.Session, At: e.At, Rule: p.Name, Where: p.Where, Would: []Wish{}, Log: []string{}}
	t.mu.Unlock()
	input, err := e.With(want)
	var reply store.Reply
	problem := ""
	if err != nil {
		problem = err.Error()
	} else {
		ctx, cancel := context.WithTimeout(ctx, tryOne)
		defer cancel()
		var up pipe.Up
		if up, problem = link.Call(ctx, pipe.Down{Event: input, Answer: waits, Rule: p.Rule}); problem == "" {
			reply, problem = ask.Read(up.Reply, p, waits)
		}
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	t.now.Reply, t.now.Error = reply, problem
	return t.now
}

func (t *tryout) note(up pipe.Up) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if up.Log != "" {
		t.now.Log = append(t.now.Log, up.Log)
	}
}

// op 只读的照做，会改变什么的只记下来。
func (t *tryout) op(up pipe.Up, cwd, who string) (any, error) {
	if up.Op == "wait" {
		return nil, nil
	}
	if up.Op == "state" {
		return struct{}{}, nil // 从空的开始
	}
	if op := Find(up.Op); op != nil && op.Inside && !op.Writes {
		return t.s.inside(up, cwd, who)
	}
	t.mu.Lock()
	t.now.Would = append(t.now.Would, Wish{up.Op, up.Args})
	t.mu.Unlock()
	if up.Op == "run" {
		return map[string]any{"ok": true, "code": 0, "out": "", "err": ""}, nil
	}
	return map[string]any{"messages": []map[string]any{{"id": "try", "state": "waiting"}}}, nil
}

// sampleEvents 读一份样例，一行一条事件，或 record 录下来的一行。
func sampleEvents(path string) (all []*event.Event, err error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, kit.Errorf("not_found", "样例打不开：%v", err)
	}
	defer func() { _ = f.Close() }()
	lines := bufio.NewScanner(f)
	lines.Buffer(make([]byte, 64<<10), pipe.MaxLine)
	for n := 1; lines.Scan(); n++ {
		var row struct {
			Events []jsontext.Value `json:"events"`
		}
		err := json.Unmarshal(lines.Bytes(), &row)
		if len(strings.TrimSpace(lines.Text())) == 0 {
			continue
		}
		if err == nil && row.Events == nil {
			row.Events = []jsontext.Value{lines.Bytes()}
		}
		for _, text := range row.Events {
			var e *event.Event
			if err == nil {
				e, err = event.Decode(text)
			}
			if err == nil {
				if e.Seq == 0 {
					e.Seq = uint64(len(all) + 1)
				}
				all = append(all, e)
			}
		}
		if err != nil {
			return nil, kit.Errorf("usage", "%s 第 %d 行读不出来：%v", path, n, err)
		}
	}
	return all, lines.Err()
}
