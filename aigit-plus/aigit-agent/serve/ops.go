package serve

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/ask"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/crash"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/match"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/message"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/sample"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Param 是一个操作的一项参数。
type Param struct {
	Name  string `json:"name"`
	Type  string `json:"type"` // string、int、bool、json、any（JSON 或直接写一个词）、list（命令行上是其余的位置参数）
	About string `json:"about"`
}

// Op 是一个操作。命令行、协议和说明都从这张表来。
type Op struct {
	Name   string  `json:"name"`
	About  string  `json:"about"`
	Params []Param `json:"params"`
	// Args 是命令行上可以不写选项名、按位置写的参数。
	Args []string `json:"args,omitzero"`
	// Run 在服务里做。Local 在命令行这边做，服务没在跑也能用。
	Run   func(*Call) (any, error)                                           `json:"-"`
	Local func(home wire.Home, dir string, args map[string]any) (any, error) `json:"-"`
	Text  func(data jsontext.Value) string                                   `json:"-"`
	// Inside 是脚本和长开的插件里也能用，同一个名字。Writes 是会改变什么，试跑规则时只记下不做。
	Inside bool `json:"inside"`
	Writes bool `json:"writes"`
}

// Call 是一次操作。
type Call struct {
	flowCtx   context.Context
	startRepo string
	slot      chan struct{}
	Args      map[string]any
	s         *Service
	who       string // 脚本或长开的插件要做的，写着它的名字
	conn      *wire.Conn
	req       *wire.Request
}

func number(args map[string]any, name string) (int64, bool) {
	switch v := args[name].(type) {
	case float64:
		return int64(v), true
	case int64:
		return v, true
	}
	return 0, false
}

func condition(args map[string]any) (*match.Match, error) {
	given, ok := args["match"]
	if !ok {
		return &match.Match{}, nil
	}
	data, err := json.Marshal(given)
	if err != nil {
		return nil, err
	}
	return match.Parse(data)
}

func (c *Call) repo() (*repo, error) {
	place, ok := locate(c.req.Cwd)
	if !ok {
		return nil, kit.Errorf("no_repo", "这里不是接入 aigit 的仓库")
	}
	return c.s.open(place)
}

var matchParam = Param{"match", "json", "条件，只要对得上的"}

// Ops 是操作表。
var Ops []Op

func init() { Ops = append(append(table(), controls()...), scheduling()...) }

func table() []Op {
	return []Op{
		{
			Name: "sessions", About: "列出会话和它们此刻的状态", Run: sessions, Text: sessionsText, Inside: true,
			Params: []Param{matchParam, {"all", "bool", "已经结束的也列出来"}, {"everywhere", "bool", "所有仓库的，默认只列这个仓库的"}},
		},
		{
			Name: "events", About: "查这个仓库的事件", Run: events, Inside: true,
			Params: []Param{matchParam, {"since", "int", "从这个编号之后查起"}, {"last", "int", "最近几条，默认 20"}},
		},
		{
			Name: "listen", About: "一直听事件，一行一条", Run: listen,
			Params: []Param{matchParam, {"since", "int", "从这个编号之后听起，默认从现在"}},
		},
		{
			Name: "why", About: "一条事件谁听到了、各自回了什么、怎样合并", Run: why, Text: whyText, Inside: true,
			Params: []Param{{"seq", "int", "事件编号"}, {"last", "int", "最近几条有人插手的，默认 10"}},
			Args:   []string{"seq"},
		},
		{
			Name: "say", About: "给会话送话：插话、排队、挂在文件上、轮末交待、叫醒", Run: say, Text: saidText, Inside: true, Writes: true,
			Args: []string{"to", "text"},
			Params: []Param{
				{"to", "any", "会话地址，几个写成数组，或条件 {host,session,dir,state,tags}"},
				{"text", "string", "要说的话"},
				{"when", "any", "什么时候送：interrupt、next、turn.end、idle 或一个条件，几个写成数组"},
				{"need", "string", "要它动手写 act（默认），看看就行写 read"},
				{"wake", "bool", "会话闲着时为这句话开一轮，act 默认要"},
				{"actor", "string", "送给它的哪个子 agent"},
				{"from", "string", "谁说的。规则和长开的插件默认是自己，别的默认 cli"},
				{"key", "string", "同一个发送者、同一个键的话，后来的替换先来的"},
				{"until", "any", "过了就不送：多长时间（30m）或 Unix 毫秒"},
				{"check", "bool", "送之前先问发送者还要不要送"},
				{"revive", "bool", "会话结束了也留着，等它回来再送，默认留。子 agent 没办的交给会话"},
				{"cause", "string", "起因：会话地址或事件编号。收件会话自己引起的不送"},
				{"id", "string", "这次请求的编号，用同一个编号重发不会多送"},
			},
		},
		{
			Name: "messages", About: "查送出的话走到了哪一步，默认只列没送完的", Run: messages, Text: messagesText, Inside: true,
			Params: []Param{{"ids", "list", "只看这几句，给出全文"}, {"to", "string", "只看送给这个会话的"}, {"all", "bool", "送完和丢弃的也列出来"}},
		},
		{
			Name: "output-window", About: "读取会话内一个时刻前后的 AI 文字", Run: outputWindow, Inside: true,
			Args: []string{"session"},
			Params: []Param{
				{"session", "string", "宿主/会话号"}, {"actor", "string", "子 agent 的编号"},
				{"at", "int", "开始找送话位置的时间，Unix 毫秒"}, {"count", "int", "前后各取多少条"},
				{"mark", "string", "以宿主收到的这条记号为界"}, {"cursor", "json", "上次返回的游标"},
			},
		},
		{
			Name: "recall", About: "撤回还没送出的话", Run: recall, Text: saidText, Inside: true, Writes: true,
			Params: []Param{
				{"ids", "list", "话的编号"}, {"from", "string", "谁说的，和 key 一起用"},
				{"key", "string", "按键撤回"}, {"to", "string", "只撤回送给这个会话的"},
			},
		},
		{
			Name: "rules", About: "有哪些规则，试一个，停用和恢复", Run: listRules, Text: rulesText, Inside: true, Writes: true,
			Params: []Param{
				{"do", "string", "不写是列出来。try 拿最近的真实事件试一遍，只说会做什么；off 在这台机器上停用，on 恢复"},
				{"what", "string", "规则的名字，或规则文件"},
				{"from", "string", "try 时改用这份样例里的事件，一行一条"},
			},
			Args: []string{"do", "what"},
		},
		{Name: "hosts", About: "各家宿主从外面能做什么", Local: hosts, Text: hostsText, Inside: true},
		{Name: "status", About: "服务在不在、登记和规则对不对、哪些话没送完、最近一天的崩溃", Local: status, Text: statusText, Inside: true},
		{
			Name: "crashes", About: "每次崩溃的完整记录", Local: crashes, Text: crashesText, Inside: true,
			Params: []Param{{"days", "int", "最近几天，默认 7"}},
		},
		{
			Name: "record", About: "把宿主给的真实内容录成测试样例，去掉原话和文件内容", Local: record,
			Params: []Param{{"dir", "string", "录到这个目录"}, {"stop", "bool", "不录了"}},
		},
		{
			Name: "replay", About: "拿样例核对适配器", Local: replay,
			Params: []Param{{"files", "list", "样例文件"}, {"write", "bool", "把样例改成现在的结果"}},
		},
		{Name: "schema", About: "事件和操作的格式说明", Local: schema},
	}
}

// Find 找一个操作。
func Find(name string) *Op {
	if i := slices.IndexFunc(Ops, func(o Op) bool { return o.Name == name }); i >= 0 {
		return &Ops[i]
	}
	return nil
}

// SessionView 是给外面看的会话。
type SessionView struct {
	IdleAt  int64             `json:"idle_at"`
	Can     []string          `json:"can"`
	Tags    map[string]string `json:"tags"`
	Session string            `json:"session"`
	Phase   session.Phase     `json:"phase"`
	Dir     string            `json:"dir"`
	PID     int               `json:"pid"`
	Model   *string           `json:"model"`
	Turn    *string           `json:"turn"`
	Started int64             `json:"started"`
	Last    int64             `json:"last"`
	Tools   []string          `json:"tools"`
	Tasks   []string          `json:"tasks"`
	Actors  []string          `json:"actors"`
}

func sessions(c *Call) (any, error) {
	views := []SessionView{}
	var filter target
	if raw, ok := c.Args["match"]; ok {
		data, err := json.Marshal(raw)
		if err != nil {
			return nil, err
		}
		if err = json.Unmarshal(data, &filter); err != nil {
			return nil, kit.Errorf("usage", "%v", err)
		}
	}
	place, _ := locate(c.req.Cwd)
	for _, e := range c.s.entries() {
		e.mu.Lock()
		st := e.st
		v := SessionView{
			IdleAt: st.IdleAt, Tags: maps.Clone(st.Tags), Session: st.Session, Phase: st.Phase, Dir: st.Place.Dir, PID: st.PID, Model: st.Model, Turn: st.Turn,
			Started: st.Started, Last: st.Last, Tools: keys(st.Tools), Tasks: keys(st.Tasks), Actors: keys(st.Actors),
		}
		here := st.Place.Repo == place.Repo || c.Args["everywhere"] == true
		e.mu.Unlock()
		h, _, _ := strings.Cut(v.Session, "/")
		if adapter := Hosts[h]; adapter != nil {
			v.Can = host.Abilities(adapter)
		}
		if here && filter.hits(view{name: v.Session, host: h, place: session.Place{Dir: v.Dir}, phase: v.Phase, tags: v.Tags}) && v.Started != 0 && (v.Phase != session.Ended || c.Args["all"] == true) {
			views = append(views, v)
		}
	}
	slices.SortFunc(views, func(a, b SessionView) int { return int(b.Last - a.Last) })
	return map[string]any{"sessions": views}, nil
}

func keys(open map[string]session.Open) []string {
	names := make([]string, 0, len(open))
	for name := range open {
		names = append(names, name)
	}
	slices.Sort(names)
	return names
}

func events(c *Call) (any, error) {
	r, err := c.repo()
	if err != nil {
		return nil, err
	}
	m, err := condition(c.Args)
	if err != nil {
		return nil, err
	}
	since, bounded := number(c.Args, "since")
	last, ok := number(c.Args, "last")
	if !ok {
		last = 20
	}
	found := []*event.Event{}
	for at := uint64(max(0, since)); ; {
		batch, _, err := r.log.Since(at, 1000)
		if err != nil {
			return nil, err
		}
		if len(batch) == 0 {
			break
		}
		for _, e := range batch {
			if m.Hits(e) {
				found = append(found, e)
			}
		}
		at = batch[len(batch)-1].Seq
		if bounded && len(found) >= int(last) {
			break
		}
	}
	if bounded {
		found = found[:min(len(found), int(last))]
	} else {
		found = found[max(0, len(found)-int(last)):]
	}
	return map[string]any{"events": found}, nil
}

func listen(c *Call) (any, error) {
	r, err := c.repo()
	if err != nil {
		return nil, err
	}
	m, err := condition(c.Args)
	if err != nil {
		return nil, err
	}
	at := r.log.Last()
	if since, ok := number(c.Args, "since"); ok {
		at = uint64(max(0, since))
	}
	// 听的一头不会再说话，读到东西或出错都是它走了。
	gone := make(chan struct{})
	go func() {
		defer close(gone)
		_, _ = c.conn.Line()
	}()
	if err := c.conn.Send(wire.Reply{OK: true}, nil); err != nil {
		return nil, err
	}
	for {
		batch, changed, err := r.log.Since(at, 100)
		if err != nil {
			return nil, err
		}
		for _, e := range batch {
			at = e.Seq
			if m.Hits(e) {
				if err := c.conn.Send(e, nil); err != nil {
					return nil, err
				}
			}
		}
		if len(batch) > 0 {
			continue
		}
		select {
		case <-changed:
		case <-gone:
			return nil, nil
		case <-c.s.ctx.Done():
			return nil, kit.Errorf("closing", "底座正在退出，从 %d 之后接着听", at)
		}
	}
}

func why(c *Call) (any, error) {
	r, err := c.repo()
	if err != nil {
		return nil, err
	}
	if seq, ok := number(c.Args, "seq"); ok {
		w, err := r.log.Explain(uint64(max(0, seq)))
		if err != nil {
			return nil, err
		}
		if w == nil {
			return nil, kit.Errorf("not_found", "没有编号 %d 的事件，可能已经过期", seq)
		}
		return map[string]any{"events": c.s.traced([]*store.Why{w})}, nil
	}
	last, ok := number(c.Args, "last")
	if !ok {
		last = 10
	}
	all, err := r.log.Touched(int(max(0, last)))
	return map[string]any{"events": c.s.traced(all)}, err
}

// Traced 是一条事件的来由，加上那次 hook 顺带送出去的话。
type Traced struct {
	*store.Why
	Said []message.Message `json:"said"`
}

func (s *Service) traced(all []*store.Why) []Traced {
	traced := make([]Traced, len(all))
	for i, w := range all {
		hook, _, _ := strings.Cut(w.Event.ID, ".")
		traced[i] = Traced{w, []message.Message{}}
		if len(w.Event.Can) > 0 {
			traced[i].Said = append(traced[i].Said, s.mail.List(func(m message.Message) bool {
				return m.Try != nil && m.Try.ID == hook
			})...)
		}
	}
	return traced
}

func crashes(home wire.Home, _ string, args map[string]any) (any, error) {
	days, ok := number(args, "days")
	if !ok {
		days = 7
	}
	all, err := crash.Recent(home, time.Now().Add(-time.Duration(days)*24*time.Hour).UnixMilli())
	return map[string]any{"crashes": all}, err
}

var KernelEvents = []string{"landed", "noop", "rejected", "canceled", "reverted"}

func registration(g *kit.Git) (kit.Registration, error) {
	r, err := g.CheckPoints("agent", Points, "aigit agent install", kit.ConfigEntry{Key: kit.DaemonPrefix + "agent", Value: kit.DaemonProtocol})
	if err != nil {
		return r, err
	}
	values, err := g.ConfigAll("aigit.agent.events", false)
	if err != nil {
		return r, err
	}
	events := map[string]bool{}
	for _, value := range values {
		name := strings.TrimSpace(value)
		if name == "" {
			clear(events)
		} else {
			events[name] = true
		}
	}
	for _, name := range KernelEvents {
		if !events[name] {
			r.Missing = append(r.Missing, "aigit.agent.events="+name)
			r.Complete = false
		}
	}
	return r, nil
}

var Points = []kit.Point{kit.OnEvent, kit.Status}

// Status 是服务的状况。
type Status struct {
	Installed    bool             `json:"installed"`
	Registration kit.Registration `json:"registration"`
	Alarms       []map[string]any `json:"alarms"`
	Running      bool             `json:"running"`
	PID          int              `json:"pid"`
	Version      string           `json:"version"`
	Started      int64            `json:"started"`
	Crashes      []Group          `json:"crashes"`  // 最近一天，同一个位置的合成一条
	Plugins      []string         `json:"plugins"`  // 这个仓库里登记了的
	Problems     []string         `json:"problems"` // 写错的登记
	Rules        []string         `json:"rules"`    // 写错的规则文件和停用的规则
	Messages     []Held           `json:"messages"` // 还没送完的话
}

// Group 是同一个位置的几次崩溃。
type Group struct {
	Kind   crash.Kind `json:"kind"`
	Plugin string     `json:"plugin,omitzero"`
	Where  string     `json:"where"`
	Error  string     `json:"error"` // 最近一次的
	Times  int        `json:"times"`
	Last   int64      `json:"last"`
	Passed int        `json:"passed"` // 因此没等到回答就放行的 hook 数
}

func status(home wire.Home, dir string, _ map[string]any) (any, error) {
	st := Status{Alarms: []map[string]any{}, Crashes: []Group{}, Plugins: []string{}, Problems: []string{}, Rules: []string{}}
	busy, err := kit.LockBusy(home.Lock())
	if err != nil {
		return nil, err
	}
	if run := crash.Running(home); busy && run != nil {
		st.Running, st.PID, st.Version, st.Started = true, run.PID, run.Version, run.Started
	}
	if g, err := kit.DiscoverLocal(dir); err == nil {
		st.Registration, err = registration(g)
		if err != nil {
			return nil, err
		}
		st.Installed = st.Registration.Complete
		if missing, err := missingHooks(home, g); err != nil {
			st.Alarms = append(st.Alarms, map[string]any{"kind": "hook_check_unknown", "text": err.Error()})
		} else {
			st.Alarms = append(st.Alarms, missing...)
		}
		registry, err := ask.Load(g, nil)
		if err != nil {
			return nil, err
		}
		for _, p := range registry.Plugins {
			st.Plugins = append(st.Plugins, p.Name)
		}
		st.Problems = append(st.Problems, registry.Problems...)
		st.Rules = append(st.Rules, ruleProblems(g.CommonDir)...)
	}
	mail, err := checkMail(home)
	if err != nil {
		return nil, err
	}
	st.Messages = held(mail)
	all, err := crash.Recent(home, time.Now().Add(-24*time.Hour).UnixMilli())
	if err != nil {
		return nil, err
	}
	for _, c := range all {
		i := slices.IndexFunc(st.Crashes, func(g Group) bool {
			return g.Kind == c.Kind && g.Plugin == c.Plugin && g.Where == c.Where
		})
		if i < 0 {
			i = len(st.Crashes)
			st.Crashes = append(st.Crashes, Group{Kind: c.Kind, Plugin: c.Plugin, Where: c.Where})
		}
		g := &st.Crashes[i]
		g.Times, g.Last, g.Error = g.Times+1, c.At, c.Error
		for _, h := range c.Hooks {
			if h.Passed {
				g.Passed++
			}
		}
	}
	for _, group := range st.Crashes {
		if group.Passed > 0 {
			st.Alarms = append(st.Alarms, map[string]any{"kind": "hook_failed", "text": group.Error, "count": group.Passed, "since": group.Last / 1000})
		}
	}
	return st, nil
}

func record(home wire.Home, _ string, args map[string]any) (any, error) {
	mark := home.Path("recording")
	if args["stop"] == true {
		if err := os.Remove(mark); err != nil && !os.IsNotExist(err) {
			return nil, err
		}
		return map[string]any{"recording": nil}, nil
	}
	dir, _ := args["dir"].(string)
	if dir == "" {
		return nil, kit.Errorf("usage", "写明录到哪：--dir <目录>，不录了用 --stop")
	}
	dir, err := filepath.Abs(dir)
	if err == nil {
		err = os.MkdirAll(dir, 0o700)
	}
	if err == nil {
		err = os.MkdirAll(string(home), 0o700)
	}
	if err == nil {
		err = kit.WriteAtomic(mark, []byte(dir))
	}
	return map[string]any{"recording": dir}, err
}

func replay(_ wire.Home, _ string, args map[string]any) (any, error) {
	files, _ := args["files"].([]string)
	if len(files) == 0 {
		return nil, kit.Errorf("usage", "写明要核对哪些样例文件")
	}
	differs, err := sample.Replay(Hosts, files, args["write"] == true)
	if err == nil && len(differs) > 0 && args["write"] != true {
		return nil, kit.Errorf("differs", "%d 处对不上：%s", len(differs), strings.Join(differs, "、"))
	}
	return map[string]any{"files": len(files), "changed": differs}, err
}

func schema(wire.Home, string, map[string]any) (any, error) {
	events, err := event.Schema()
	return map[string]any{"events": jsontext.Value(events), "ops": Ops}, err
}
