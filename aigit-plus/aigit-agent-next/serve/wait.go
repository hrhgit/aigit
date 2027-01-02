package serve

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/match"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/session"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func scheduling() []Op {
	return []Op{
		{Name: "wait", About: "等第一条对上条件的事件，超时返回 null", Run: waitEvent, Inside: true, Params: []Param{matchParam, {"since", "int", "从这个编号之后查起，默认从现在"}, {"timeout", "string", "等多长时间，例如 30m"}, {"want", "json", "另带哪些内容，例如 [\"reply\"]"}}},
		{Name: "emit", About: "发一个自己的事件", Inside: true, Writes: true, Run: emit, Args: []string{"type"}, Params: []Param{{"type", "string", "名字.事件"}, {"data", "json", "事件内容"}, {"from", "string", "命令行发送者"}, {"id", "string", "重发用同一编号"}}},
		{Name: "on-event", About: "把内核的事件转成 aigit.*，由 aigit 从标准输入给，一行一条", Writes: true, Run: relay, Params: []Param{{"event", "json", "一条内核事件"}}},
		{Name: "timer", About: "到点发 timer.fired", Inside: true, Writes: true, Run: timer, Args: []string{"id"}, Params: []Param{{"id", "string", "定时编号，重发用同一编号"}, {"at", "string", "带时区的时间或 Unix 毫秒"}, {"every", "string", "间隔，例如 30m"}, {"missed", "string", "错过时补最近一次 latest 或跳过 skip"}, {"cancel", "bool", "取消这个定时"}}},
		{Name: "flows", About: "查流程、看每一步或取消流程", Run: flows, Args: []string{"do", "id"}, Params: []Param{{"do", "string", "show 或 cancel"}, {"id", "string", "流程编号"}, {"all", "bool", "也列出已结束的流程"}}},
	}
}

func waitEvent(c *Call) (any, error) {
	r, err := c.repo()
	if err != nil {
		return nil, err
	}
	return r.wait(c.s.ctx, c.req.Args, r.log.Last(), time.Now())
}

// 起算时刻和起始编号来自这一步第一次发出前的记录，重启不会延长等待。
func (r *repo) wait(ctx context.Context, args jsontext.Value, after uint64, from time.Time) (any, error) {
	var a struct {
		Match   jsontext.Value `json:"match"`
		Since   *uint64        `json:"since"`
		Timeout string         `json:"timeout"`
		Want    []string       `json:"want"`
	}
	if err := json.Unmarshal(args, &a, json.RejectUnknownMembers(true)); err != nil {
		return nil, kit.Errorf("usage", "wait 参数写错了：%v", err)
	}
	if len(a.Match) == 0 {
		a.Match = jsontext.Value("{}")
	}
	m, err := match.Parse(a.Match)
	if err != nil {
		return nil, err
	}
	if a.Since != nil {
		after = *a.Since
	}
	for _, k := range a.Want {
		if !slices.Contains([]string{"input", "output", "reply", "prompt"}, k) {
			return nil, kit.Errorf("usage", "want 里没有 %s", k)
		}
	}
	var until time.Time
	var expired <-chan time.Time
	if a.Timeout != "" {
		duration, err := time.ParseDuration(a.Timeout)
		if err != nil || duration < 0 {
			return nil, kit.Errorf("usage", "timeout 写多长时间，例如 30m")
		}
		until = from.Add(duration)
		clock := time.NewTimer(time.Until(until))
		defer clock.Stop()
		expired = clock.C
	}
	for ctx.Err() == nil {
		events, changed, err := r.log.Since(after, 100)
		if err != nil {
			return nil, err
		}
		for _, e := range events {
			after = e.Seq
			if !until.IsZero() && e.At > until.UnixMilli() {
				continue
			}
			if m.Hits(e) {
				return r.with(e, a.Want)
			}
		}
		if len(events) > 0 {
			continue
		}
		select {
		case <-changed:
		case <-expired:
			return nil, nil
		case <-ctx.Done():
		}
	}
	return nil, ctx.Err()
}

// 事件记录里不带原话。服务重启后只在需要时查对应请求的那一行。
func (r *repo) with(e *event.Event, want []string) (jsontext.Value, error) {
	whole := *e
	reply := e.Type == event.TurnEnd && e.Big.Reply == nil && slices.Contains(want, "reply")
	prompt := (e.Type == event.TurnStart || e.Type == event.TurnAdd) && e.Big.Prompt == nil && slices.Contains(want, "prompt")
	if reply || prompt {
		r.requests.mu.RLock()
		defer r.requests.mu.RUnlock()
		err := host.Backwards(r.requests.path(e.Session), func(line []byte) bool {
			var row change
			if kit.Decode(line, &row) != nil || row.ID != e.ID {
				return true
			}
			if reply {
				whole.Big.Reply = row.Text
			} else {
				whole.Big.Prompt = row.Text
			}
			return false
		})
		if err != nil && !os.IsNotExist(err) {
			return nil, err
		}
	}
	return whole.With(want)
}

func (c *Call) listening() (*repo, session.Place, error) {
	place, ok := locate(c.req.Cwd)
	if !ok {
		return nil, place, kit.Errorf("no_repo", "这里不是接入 aigit 的仓库")
	}
	r, err := c.s.open(place)
	if err == nil {
		_, err = c.s.registry(r, place)
	}
	return r, place, err
}

func emit(c *Call) (any, error) {
	var a struct {
		Type string         `json:"type"`
		Data map[string]any `json:"data"`
		From string         `json:"from"`
		ID   string         `json:"id"`
	}
	if err := c.decode(&a); err != nil {
		return nil, err
	}
	if c.who != "" {
		a.From = c.who
	}
	if a.ID == "" {
		a.ID = c.req.ID
	}
	if a.From == "" || !strings.HasPrefix(a.Type, a.From+".") || a.Type == a.From+"." || strings.Contains(a.Type, "*") || event.Known(event.Type(a.Type)) {
		return nil, kit.Errorf("usage", "事件要以发送者的名字和点开头")
	}
	if _, err := condition(map[string]any{"match": map[string]string{"type": a.Type}}); err != nil {
		return nil, err
	}
	r, place, err := c.listening()
	if err != nil {
		return nil, err
	}
	e := &event.Event{V: event.Version, Type: event.Type(a.Type), ID: "emit/" + a.From + "/" + a.ID, At: time.Now().UnixMilli(), Repo: place.Repo, Dir: place.Dir, Cwd: place.Cwd, Data: a.Data, Cause: &a.From}
	if err := r.log.AppendDurable(e); err != nil {
		return nil, err
	}
	return map[string]any{"seq": e.Seq}, nil
}

// relay 原样转来一条内核事件，落盘以后才算收下。内核没收到回答会重发，按它的编号认。
func relay(c *Call) (any, error) {
	var a struct {
		Event jsontext.Value `json:"event"`
	}
	if err := c.decode(&a); err != nil {
		return nil, err
	}
	var k kit.Event
	if err := kit.Decode(a.Event, &k); err != nil {
		return nil, err
	}
	r, place, err := c.listening()
	if err != nil {
		return nil, err
	}
	data := map[string]any{"change": k.Change}
	for name, value := range k.Data {
		data[name] = value
	}
	// 内核在公共目录里叫它，事件算主检出的。
	dir := home(place.Repo)
	e := &event.Event{V: event.Version, Type: event.Type("aigit." + k.Kind), ID: fmt.Sprintf("aigit/%d", k.Seq), At: time.Now().UnixMilli(), Repo: place.Repo, Dir: dir, Cwd: dir, Can: []string{}, Data: data}
	if err := r.log.AppendDurable(e); err != nil {
		return nil, err
	}
	return map[string]any{"seq": e.Seq}, nil
}
