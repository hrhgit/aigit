package serve

import (
	"cmp"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"maps"
	"os/exec"
	"path/filepath"
	"slices"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/ask"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// scripts 是脚本进程，全部仓库共用一个。它没了重起时，把还在用的文件都装回去。
type scripts struct {
	link  *ask.Link
	wary  bool // 底座刚崩过几次
	began int64
	logs  chan func()

	mu      sync.Mutex
	files   map[string]loadedFile
	loading map[string]loadedFile
}

type loadedFile struct {
	rules *rules
	load  *pipe.Load
}

func (s *Service) newScripts() *scripts {
	c := &scripts{
		files: map[string]loadedFile{}, loading: map[string]loadedFile{}, logs: make(chan func(), 1000),
		wary: s.isWary(), began: time.Now().UnixMilli(),
	}
	c.link = &ask.Link{
		Command: s.startScripts,
		Ready: func(call func(pipe.Down) (pipe.Up, error)) error {
			c.mu.Lock()
			all := maps.Clone(c.files)
			c.mu.Unlock()
			for _, f := range all {
				// 装不上的，用到它时自己会报错，不耽误别的。
				if _, err := call(pipe.Down{Load: f.load}); err != nil {
					return err
				}
			}
			return nil
		},
		Op: func(up pipe.Up) (any, error) {
			f := c.file(up.File)
			if f.rules == nil {
				return nil, kit.Errorf("gone", "这个规则文件已经没了")
			}
			if up.Op == "state" {
				var of struct {
					Of string `json:"of"`
				}
				if err := json.Unmarshal(up.Args, &of); err != nil {
					return nil, err
				}
				return f.rules.recall(f.load.Name, of.Of), nil
			}
			return s.inside(up, cmp.Or(up.Cwd, f.load.Dir), f.load.Name)
		},
		Note: func(up pipe.Up) {
			f := c.file(up.File)
			if f.rules == nil {
				return
			}
			if len(up.State) > 0 {
				if err := f.rules.remember(f.load.Name, up.State); err != nil {
					s.book.Add(crash.Crash{Kind: crash.Data, Error: err.Error(), Dirs: []string{f.load.Dir}})
				}
			}
			if up.Log != "" {
				c.log(func() { kit.LogIn(f.load.Dir, kit.LevelInfo, "rule", f.load.Name+" "+up.Log) })
			}
		},
		Died: func(problem, detail string) {
			s.book.Add(crash.Crash{Kind: crash.Scripts, Error: problem, Detail: detail, Dirs: s.dirs()})
		},
	}
	go func() {
		for {
			select {
			case write := <-c.logs:
				write()
			case <-s.ctx.Done():
				return
			}
		}
	}()
	return c
}

// startScripts 起一个脚本进程，程序在底座旁边。
func (s *Service) startScripts() (*exec.Cmd, error) {
	self := ask.Self()
	program := filepath.Join(filepath.Dir(self), "aigit-agent-scripts"+filepath.Ext(filepath.Base(self)))
	return kit.Command(string(s.home), program), nil
}

// log 排队写日志。写日志要等锁，不能挡住脚本进程那边。写不过来的丢掉。
func (c *scripts) log(write func()) {
	select {
	case c.logs <- write:
	default:
	}
}

func (c *scripts) file(id string) loadedFile {
	c.mu.Lock()
	defer c.mu.Unlock()
	if f, ok := c.loading[id]; ok {
		return f
	}
	return c.files[id]
}

// load 装一个文件。写错时脚本进程接着用原来的那个，problem 是和内容无关、过会儿再试可能就好的原因。
func (c *scripts) load(r *rules, load *pipe.Load) (got pipe.Loaded, problem string) {
	f := loadedFile{r, load}
	c.mu.Lock()
	c.loading[load.File] = f
	c.mu.Unlock()
	ctx, cancel := context.WithTimeout(context.Background(), loadWait)
	defer cancel()
	up, problem := c.link.Call(ctx, pipe.Down{Load: load})
	c.mu.Lock()
	defer c.mu.Unlock()
	delete(c.loading, load.File)
	switch {
	case up.Fatal != "":
		return pipe.Loaded{Error: up.Fatal}, ""
	case problem != "":
		return got, problem
	case up.Loaded == nil:
		return got, "脚本进程答非所问"
	case up.Loaded.Error == "":
		c.files[load.File] = f
	}
	return *up.Loaded, ""
}

func (c *scripts) drop(id string) {
	c.mu.Lock()
	delete(c.files, id)
	c.mu.Unlock()
	c.link.Tell(pipe.Down{Drop: id})
}

// inside 替脚本和长开的插件做一个操作，和命令行做的是同一个。who 是谁要做的。
func (s *Service) inside(up pipe.Up, cwd, who string) (any, error) {
	op := Find(up.Op)
	if op == nil || !op.Inside {
		return nil, kit.Errorf("unknown_op", "没有操作 %s，或者不能在这里用", up.Op)
	}
	args := up.Args
	if len(args) == 0 {
		args = jsontext.Value("{}")
	}
	// 它给的编号只用来认结果，重起后会重复，不能当请求的编号。
	call := &Call{s: s, who: who, req: &wire.Request{V: wire.Version, Op: up.Op, ID: wire.NewID(), Cwd: cwd, Args: args}}
	if err := json.Unmarshal(args, &call.Args); err != nil {
		return nil, kit.Errorf("usage", "参数读不出来：%v", err)
	}
	if op.Local != nil {
		return op.Local(s.home, cwd, call.Args)
	}
	return op.Run(call)
}

func insideOps() (names []string) {
	for _, op := range Ops {
		if op.Inside {
			names = append(names, op.Name)
		}
	}
	return names
}

// serving 是一个长开的插件。
type serving struct {
	link  *ask.Link
	stamp kit.FileStamp // 起它时的程序
}

// link 给出怎样和一家说话，每次一启的是 nil。
func (s *Service) link(r *repo, p *ask.Plugin) *ask.Link {
	if p.Rule != nil {
		return s.scripts.link
	}
	if !p.Serve {
		return nil
	}
	name := p.Name
	r.mu.Lock()
	stamp, _ := kit.Stamp(r.registry.Program(name))
	v := r.serving[name]
	old := v != nil && v.stamp != stamp
	if v == nil {
		v = &serving{link: s.newServing(r, name)}
		r.serving[name] = v
	}
	v.stamp = stamp
	r.mu.Unlock()
	if old {
		v.link.Restart() // 装了新的一版
	}
	return v.link
}

func (s *Service) newServing(r *repo, name string) *ask.Link {
	dir := home(r.common)
	return &ask.Link{
		Hello: pipe.Hello{Repo: r.common, Dir: dir},
		Command: func() (*exec.Cmd, error) {
			r.mu.Lock()
			program := r.registry.Program(name)
			if r.extra[name] != nil { // 上一个临时要听的不算了
				delete(r.extra, name)
				r.rebuild()
			}
			r.mu.Unlock()
			if program == "" {
				return nil, kit.Errorf("missing", "找不到程序 aigit-%s", name)
			}
			cmd := kit.Command(dir, program, "agent-serve")
			cmd.Env = append(cmd.Environ(), ask.Program+"="+ask.Self())
			return cmd, nil
		},
		Op: func(up pipe.Up) (any, error) {
			if up.Op == "on" || up.Op == "off" {
				return r.change(name, up)
			}
			return s.inside(up, cmp.Or(up.Cwd, dir), name)
		},
		Note: func(up pipe.Up) {
			if up.Log != "" {
				s.scripts.log(func() { kit.LogIn(dir, kit.LevelInfo, "plugin", name+" "+up.Log) })
			}
		},
		Died: func(problem, detail string) {
			s.book.Add(crash.Crash{Kind: crash.Plugin, Plugin: name, Error: problem, Detail: detail, Dirs: []string{dir}})
		},
	}
}

// home 是替整个仓库做事时所在的目录，工作目录随时可能删掉。
func home(common string) string {
	if filepath.Base(common) == ".git" {
		return filepath.Dir(common)
	}
	return common
}

// change 临时加减一家要听的，它退出后就不算了。
func (r *repo) change(name string, up pipe.Up) (any, error) {
	var id struct {
		ID   string         `json:"id"`
		Rest jsontext.Value `json:",embed"`
	}
	if err := json.Unmarshal(up.Args, &id); err != nil || id.ID == "" {
		return nil, kit.Errorf("usage", "要写 id，以后凭它撤掉")
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.extra[name] == nil {
		r.extra[name] = map[string]ask.Entry{}
	}
	delete(r.extra[name], id.ID)
	if up.Op == "on" {
		entry, err := ask.Parse(id.Rest)
		if err != nil {
			return nil, err
		}
		r.extra[name][id.ID] = entry
	}
	r.rebuild()
	return map[string]any{"id": id.ID}, nil
}

// closeLinks 在服务退出时请它们都退出。
func (s *Service) closeLinks() {
	s.mu.Lock()
	repos := slices.Collect(maps.Values(s.repos))
	s.mu.Unlock()
	all := []*ask.Link{s.scripts.link}
	for _, r := range repos {
		r.mu.Lock()
		for _, v := range r.serving {
			all = append(all, v.link)
		}
		r.mu.Unlock()
	}
	var wait sync.WaitGroup
	for _, link := range all {
		wait.Go(link.Close)
	}
	wait.Wait()
}

// wary 看底座是不是刚崩过几次，是的话先不信刚装上的规则。
func (s *Service) isWary() bool {
	all, err := crash.Recent(s.home, time.Now().Add(-waryFor).UnixMilli())
	if err != nil {
		return false
	}
	times := 0
	for _, c := range all {
		if c.Kind == crash.Service {
			times++
		}
	}
	return times >= waryTimes
}
