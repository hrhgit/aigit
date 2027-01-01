// Package crash 记每一次崩溃：底座自己的、插件的、数据坏了的。只记在后台，不告诉 agent。
package crash

import (
	"bufio"
	"cmp"
	"encoding/json/v2"
	"io"
	"os"
	"regexp"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Kind 是哪一种。
type Kind string

// 几种崩溃。
const (
	Service Kind = "service" // 底座没有正常退出
	Hang    Kind = "hang"    // 底座卡住，被 hook 结束
	Down    Kind = "down"    // 底座起不来
	Handler Kind = "handler" // 处理一次请求时出错，底座还在跑
	Plugin  Kind = "plugin"  // 插件异常退出
	Scripts Kind = "scripts" // 运行规则的脚本进程异常退出
	Data    Kind = "data"    // 一个仓库的数据读不出来或写不进去
	Upgrade Kind = "upgrade" // 新版本自查没通过，没有换
)

// Crash 是一次崩溃。
type Crash struct {
	ID      string   `json:"id"`
	Kind    Kind     `json:"kind"`
	At      int64    `json:"at" doc:"发现的时间"`
	Version string   `json:"version"`
	Where   string   `json:"where" doc:"出错的位置，被强行结束时没有"`
	Error   string   `json:"error"`
	Detail  string   `json:"detail,omitzero" doc:"报错原文的末尾"`
	Started int64    `json:"started,omitzero" doc:"崩掉的那个服务是什么时候起的"`
	Plugin  string   `json:"plugin,omitzero"`
	Event   uint64   `json:"event,omitzero" doc:"当时在处理的事件"`
	Dirs    []string `json:"dirs,omitzero"`
	Hooks   []Hook   `json:"hooks,omitzero" doc:"受影响的 hook"`
}

// Hook 是被一次崩溃打断的 hook。
type Hook struct {
	ID      string   `json:"id"`
	Name    string   `json:"name"`
	Session string   `json:"session"`
	LostMS  int64    `json:"lost_ms" doc:"断了多久"`
	Passed  bool     `json:"passed" doc:"没等到回答就放行了"`
	Skipped []string `json:"skipped,omitzero" doc:"因此没起作用的插件"`
}

// line 是文件里的一行：一次崩溃，或后来才知道的一个受影响的 hook。
type line struct {
	Crash *Crash `json:"crash,omitzero"`
	Of    string `json:"of,omitzero"`
	Hook  *Hook  `json:"hook,omitzero"`
}

// Book 是崩溃记录。
type Book struct{ home wire.Home }

// Open 打开记录。
func Open(home wire.Home) Book { return Book{home} }

func (b Book) append(l line) {
	data, err := json.Marshal(l)
	if err != nil {
		return
	}
	f, err := os.OpenFile(b.home.Path("crashes.jsonl"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o600)
	if err != nil {
		return
	}
	defer func() { _ = f.Close() }()
	_, _ = f.Write(append(data, '\n'))
}

// Add 记一次崩溃，同时写进涉及的仓库的日志。
func (b Book) Add(c Crash) Crash {
	c.ID = wire.NewID()
	if c.At == 0 {
		c.At = time.Now().UnixMilli()
	}
	if c.Version == "" {
		c.Version = kit.Version
	}
	b.append(line{Crash: &c})
	for _, dir := range c.Dirs {
		kit.LogIn(dir, kit.LevelError, "crash_"+string(c.Kind), c.Text())
	}
	if len(c.Dirs) == 0 {
		kit.LogIn(string(b.home), kit.LevelError, "crash_"+string(c.Kind), c.Text())
	}
	return c
}

// Touch 补记一个受影响的 hook。of 为空时不知道是哪次崩溃引起的。
func (b Book) Touch(of string, h Hook) { b.append(line{Of: of, Hook: &h}) }

// Text 是写进日志的一句话。
func (c Crash) Text() string {
	what := map[Kind]string{
		Service: "底座没有正常退出", Hang: "底座卡住，已结束", Down: "底座起不来", Handler: "底座处理一次请求时出错",
		Plugin: "插件 " + c.Plugin + " 异常退出", Scripts: "脚本进程异常退出", Data: "仓库数据出错", Upgrade: "新版本自查没通过，继续用旧的",
	}[c.Kind]
	for _, more := range []string{c.Error, c.Where} {
		if more != "" {
			what += "：" + more
		}
	}
	return what
}

// Recent 给出 since 以后的崩溃，从旧到新，受影响的 hook 归到各自名下。
// 底座刚崩、还没有谁再叫它起来时，这一次还没记进文件，也列在最后。
func Recent(home wire.Home, since int64) ([]Crash, error) {
	all, err := recorded(home, since)
	if err != nil {
		return nil, err
	}
	if busy, err := kit.LockBusy(home.Lock()); err == nil && !busy {
		if run := Running(home); run != nil {
			c := Left(home, *run)
			c.At = time.Now().UnixMilli()
			all = append(all, c)
		}
	}
	return all, nil
}

func recorded(home wire.Home, since int64) ([]Crash, error) {
	f, err := os.Open(home.Path("crashes.jsonl"))
	if os.IsNotExist(err) {
		return []Crash{}, nil
	}
	if err != nil {
		return nil, err
	}
	defer func() { _ = f.Close() }()
	all := []Crash{}
	index := map[string]int{}
	lines := bufio.NewScanner(f)
	lines.Buffer(nil, 1<<20)
	for lines.Scan() {
		var l line
		if json.Unmarshal(lines.Bytes(), &l) != nil {
			continue // 写到一半断掉的一行
		}
		if l.Crash != nil && l.Crash.At >= since {
			index[l.Crash.ID] = len(all)
			all = append(all, *l.Crash)
		}
		if i, ok := index[l.Of]; ok && l.Hook != nil {
			all[i].touch(*l.Hook)
		}
	}
	return all, lines.Err()
}

// touch 归并同一个 hook 先后知道的情况。
func (c *Crash) touch(h Hook) {
	for i := range c.Hooks {
		if old := &c.Hooks[i]; old.ID == h.ID {
			old.Session = cmp.Or(h.Session, old.Session)
			old.LostMS = max(old.LostMS, h.LostMS)
			old.Skipped = append(old.Skipped, h.Skipped...)
			return
		}
	}
	c.Hooks = append(c.Hooks, h)
}

var (
	faultLine = regexp.MustCompile(`(?m)^(panic: .*|fatal error: .*|SIGQUIT: quit.*|runtime: out of memory.*|signal .*)$`)
	frameLine = regexp.MustCompile(`(?m)^github\.com/hrhgit/aigit/aigit-plus/(aigit-agent-next[^\n]*)\([^\n]*\n\t[^\n]*/([^/\n]+:\d+)`)
)

// Left 看上次留下的标记和报错，说出上次是怎么没的。
func Left(home wire.Home, run Run) Crash {
	c := Crash{
		Kind: Service, Version: run.Version, Dirs: run.Dirs, Started: run.Started,
		Error: "被强行结束，没有留下报错",
	}
	said := tailFrom(home.Log(), run.LogAt)
	if fault := faultLine.FindStringIndex(said); fault != nil {
		c.Error = said[fault[0]:fault[1]]
		c.Detail = said[fault[0]:min(len(said), fault[0]+4000)]
		if m := frameLine.FindStringSubmatch(said[fault[0]:]); m != nil {
			c.Where = m[1] + " " + m[2]
		}
	}
	if hung(home) == run.PID {
		c.Kind, c.Error = Hang, "没有回音，由 hook 结束"
	}
	return c
}

func tailFrom(path string, from int64) string {
	const most = 256 << 10
	f, err := os.Open(path)
	if err != nil {
		return ""
	}
	defer func() { _ = f.Close() }()
	info, err := f.Stat()
	if err != nil {
		return ""
	}
	if from > info.Size() { // 日志太大时截过，只剩后一半
		from = max(0, info.Size()-(8<<10))
	}
	data, _ := io.ReadAll(io.NewSectionReader(f, from, most))
	return string(data)
}
