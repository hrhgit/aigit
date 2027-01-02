package serve

import (
	"cmp"
	"encoding/json/v2"
	"fmt"
	"maps"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/message"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/session"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// list 可以只写一个，也可以写几个。
type list[T any] []T

func (l *list[T]) UnmarshalJSON(data []byte) error {
	if len(data) > 0 && data[0] == '[' {
		return json.Unmarshal(data, (*[]T)(l))
	}
	var one T
	if err := json.Unmarshal(data, &one); err != nil {
		return err
	}
	*l = list[T]{one}
	return nil
}

// target 是一个收件人：会话地址，或挑会话的条件。
type target struct {
	Tags    map[string]string `json:"tags"`
	Session string            `json:"session"`
	Host    string            `json:"host"`
	Dir     string            `json:"dir"`
	State   string            `json:"state"`
	picks   bool
}

func (t *target) UnmarshalJSON(data []byte) error {
	if len(data) > 0 && data[0] == '"' {
		return json.Unmarshal(data, &t.Session)
	}
	type plain target
	if err := json.Unmarshal(data, (*plain)(t), json.RejectUnknownMembers(true)); err != nil {
		return err
	}
	phases := []session.Phase{"", session.Busy, session.Waiting, session.Idle}
	if !slices.Contains(phases, session.Phase(t.State)) {
		return kit.Errorf("usage", "state 能写 busy、waiting 或 idle，没有 %s", t.State)
	}
	if t.Dir != "" {
		t.Dir = filepath.Clean(t.Dir)
		if real, err := filepath.EvalSymlinks(t.Dir); err == nil {
			t.Dir = real
		}
	}
	t.picks = true
	return nil
}

func (t *target) hits(v view) bool {
	for key, value := range t.Tags {
		if got, ok := v.tags[key]; !ok || got != value {
			return false
		}
	}
	return (t.Session == "" || t.Session == v.name) && (t.Host == "" || t.Host == v.host) &&
		(t.Dir == "" || t.Dir == v.place.Dir) && (t.State == "" || t.State == string(v.phase))
}

// sayArgs 是 say 的参数。
type sayArgs struct {
	To     list[target]       `json:"to"`
	Text   string             `json:"text"`
	Actor  *string            `json:"actor"`
	When   list[message.When] `json:"when"`
	Need   message.Need       `json:"need"`
	Wake   *bool              `json:"wake"`
	From   string             `json:"from"`
	Key    *string            `json:"key"`
	Until  any                `json:"until"`
	Check  bool               `json:"check"`
	Revive *bool              `json:"revive"`
	Cause  *string            `json:"cause"`
	ID     string             `json:"id"`
}

// decode 读参数，多写的报错。
func (c *Call) decode(into any) error {
	if err := json.Unmarshal(c.req.Args, into, json.RejectUnknownMembers(true)); err != nil {
		return kit.Errorf("usage", "参数读不出来：%v", err)
	}
	return nil
}

func say(c *Call) (any, error) {
	if _, ok := c.Args["items"]; ok {
		return messageBatch(c, say)
	}
	var a sayArgs
	if err := c.decode(&a); err != nil {
		return nil, err
	}
	until, err := deadline(a.Until)
	if err != nil {
		return nil, err
	}
	a.From = cmp.Or(a.From, c.who, "cli")
	if err := a.complete(); err != nil {
		return nil, err
	}
	s := c.s
	// 重发的同一次请求不重新挑人，会话这会儿可能已经变了。
	request := a.ID
	if request == "" {
		request = c.req.ID
	}
	same := func(m message.Message) bool { return m.Request == request }
	if old := s.mail.List(same); len(old) > 0 {
		return said(old), nil
	}
	var origin message.Place
	if place, ok := locate(c.req.Cwd); ok {
		origin = message.Place{Repo: place.Repo, Dir: place.Dir}
	}
	if a.Check {
		if err := s.canAsk(a.From, origin); err != nil {
			return nil, err
		}
	}
	to, err := s.pick(&a)
	if err != nil {
		return nil, err
	}
	now := time.Now().UnixMilli()
	var fresh []*message.Message
	for _, v := range to {
		m := &message.Message{
			ID: wire.NewID(), Request: request, From: a.From, To: v.name, Actor: a.Actor, Text: a.Text,
			When: a.When, Need: a.Need, Wake: *a.Wake, Key: a.Key, Until: until, Check: a.Check, Revive: *a.Revive,
			Cause: a.Cause, Origin: origin, At: now, State: message.Waiting,
		}
		if a.Cause != nil && s.causedBy(*a.Cause, v, origin) {
			m.Drop(message.Self)
		} else if m.Urgent() && !can(v.host, "interrupt") {
			if !m.Patient() {
				return nil, kit.Errorf("unsupported", "%s 停不下手上的一轮，它能做的是：%s。另给一个时机，例如 next",
					v.host, strings.Join(host.Abilities(Hosts[v.host]), "、"))
			}
		}
		fresh = append(fresh, m)
		s.rested(v.name)
	}
	die("say.before")
	all, err := s.mail.Accept(fresh)
	if err != nil {
		return nil, err
	}
	die("say.saved")
	for _, v := range to {
		s.nudge(v.name)
	}
	return said(all), nil
}

func can(name, ability string) bool {
	return slices.Contains(host.Abilities(Hosts[name]), ability)
}

// complete 补上默认值，挡住自相矛盾的写法。
func (a *sayArgs) complete() error {
	usage := func(format string, args ...any) error { return kit.Errorf("usage", format, args...) }
	if len(a.To) == 0 || strings.TrimSpace(a.Text) == "" {
		return usage("要写明送给谁和说什么")
	}
	if a.Revive == nil {
		a.Revive = event.Ptr(true)
	}
	if a.Need == "" {
		a.Need = message.Act
	}
	if a.Need != message.Act && a.Need != message.Read {
		return usage("need 能写 read 或 act，没有 %s", a.Need)
	}
	if len(a.When) == 0 {
		if a.Need == message.Read {
			return usage("只要看看的话要写明什么时候送：--when，免得随手打断别人")
		}
		a.When = message.Usual(a.Actor != nil)
	}
	if a.Actor != nil {
		// 子 agent 没法从外面找到，只能在它自己的 hook 里说。
		if a.Wake != nil && *a.Wake || slices.ContainsFunc(a.When, message.When.Outside) {
			return usage("送给子 agent 的话不能用 wake、interrupt 和 idle，它停下就结束了")
		}
		a.Wake = new(bool)
	}
	if a.Wake == nil {
		act := a.Need == message.Act
		a.Wake = &act
	}
	return nil
}

// deadline 读 until：多长时间以后，或 Unix 毫秒。
func deadline(given any) (*int64, error) {
	var at int64
	switch v := given.(type) {
	case nil:
		return nil, nil
	case float64:
		at = int64(v)
	case string:
		d, err := time.ParseDuration(v)
		if err != nil {
			return nil, kit.Errorf("usage", "until 写多长时间（例如 30m）或 Unix 毫秒，读不出 %s", v)
		}
		at = time.Now().Add(d).UnixMilli()
	default:
		return nil, kit.Errorf("usage", "until 写多长时间（例如 30m）或 Unix 毫秒")
	}
	return &at, nil
}

// pick 当场挑出收件的会话。点名的必须在，按条件挑的可以一个都没有。
func (s *Service) pick(a *sayArgs) ([]view, error) {
	all := map[string]view{}
	for _, e := range s.entries() {
		if v := e.look(); v.seen {
			all[v.name] = v
		}
	}
	got := map[string]view{}
	for _, t := range a.To {
		if t.picks {
			for name, v := range all {
				if t.hits(v) && v.phase != session.Ended {
					got[name] = v
				}
			}
			continue
		}
		v, ok := all[t.Session]
		switch {
		case !ok:
			return nil, kit.Errorf("no_session", "没有会话 %s，用 aigit agent sessions --everywhere 看有哪些", t.Session)
		case v.phase == session.Ended && !*a.Revive:
			return nil, kit.Errorf("session_ended", "会话 %s 已经结束，这句话写明了不留", t.Session)
		case a.Actor != nil && !slices.Contains(v.actors, *a.Actor):
			return nil, kit.Errorf("no_actor", "会话 %s 里没有在跑的子 agent %s", t.Session, *a.Actor)
		}
		got[v.name] = v
	}
	if a.Actor != nil {
		maps.DeleteFunc(got, func(_ string, v view) bool { return !slices.Contains(v.actors, *a.Actor) })
	}
	names := slices.Sorted(maps.Keys(got))
	to := make([]view, 0, len(names))
	for _, name := range names {
		to = append(to, got[name])
	}
	return to, nil
}

// causedBy 看话的起因是不是收件会话自己。起因写会话地址或事件编号。
func (s *Service) causedBy(cause string, to view, origin message.Place) bool {
	if cause == to.name {
		return true
	}
	for _, place := range []session.Place{to.place, {Repo: origin.Repo, Dir: origin.Dir}} {
		if place.Repo == "" {
			continue
		}
		if r, err := s.open(place); err == nil {
			if e := r.log.Find(cause); e != nil {
				return e.Session == to.name
			}
		}
	}
	return false
}

func said(all []message.Message) any {
	if all == nil {
		all = []message.Message{}
	}
	return map[string]any{"messages": all}
}

func messages(c *Call) (any, error) {
	var a struct {
		IDs []string `json:"ids"`
		To  string   `json:"to"`
		All bool     `json:"all"`
	}
	if err := c.decode(&a); err != nil {
		return nil, err
	}
	got := c.s.mail.List(func(m message.Message) bool {
		if len(a.IDs) > 0 {
			return slices.Contains(a.IDs, m.ID)
		}
		return (a.To == "" || a.To == m.To) && (a.All || !m.State.Over())
	})
	for _, id := range a.IDs {
		if !slices.ContainsFunc(got, func(m message.Message) bool { return m.ID == id }) {
			return nil, kit.Errorf("not_found", "没有消息 %s，送完的只留 7 天", id)
		}
	}
	return said(got), nil
}

func recall(c *Call) (any, error) {
	if _, ok := c.Args["items"]; ok {
		return messageBatch(c, recall)
	}
	var a struct {
		IDs  []string `json:"ids"`
		From string   `json:"from"`
		Key  string   `json:"key"`
		To   string   `json:"to"`
	}
	if err := c.decode(&a); err != nil {
		return nil, err
	}
	a.From = cmp.Or(a.From, c.who)
	if (len(a.IDs) == 0) == (a.Key == "") || a.Key != "" && a.From == "" {
		return nil, kit.Errorf("usage", "写明撤回哪几句的编号，或用 --from 和 --key")
	}
	got, err := c.s.mail.Recall(func(m message.Message) bool {
		if a.Key == "" {
			return slices.Contains(a.IDs, m.ID)
		}
		// 按键撤回时，以前送完的同一个键不算。
		return m.From == a.From && m.Key != nil && *m.Key == a.Key && (a.To == "" || a.To == m.To) && !m.State.Over()
	})
	if err == nil && len(got) < len(a.IDs) {
		err = kit.Errorf("not_found", "这几个编号里有 %d 个找不到，其余的已撤回", len(a.IDs)-len(got))
	}
	return said(got), err
}

// HostView 是一家宿主从外面能做什么。
type HostView struct {
	Name  string   `json:"name"`
	Can   []string `json:"can"`
	Hooks []string `json:"hooks"`
}

func hosts(_ wire.Home, dir string, _ map[string]any) (any, error) {
	all := []HostView{}
	for _, name := range slices.Sorted(maps.Keys(Hosts)) {
		all = append(all, HostView{name, host.Abilities(Hosts[name]), Hosts[name].Hooks()})
	}
	if g, err := kit.DiscoverLocal(dir); err == nil {
		entries, err := g.ConfigRegexp(`^aigit-agent[.]host[.]`, false)
		if err != nil {
			return nil, err
		}
		seen := map[string]bool{}
		for _, entry := range entries {
			name := strings.TrimSuffix(strings.TrimPrefix(entry.Key, "aigit-agent.host."), ".path")
			if Hosts[name] == nil && !seen[name] && adapterAt(dir, name) != nil {
				seen[name] = true
				all = append(all, HostView{name, []string{}, []string{}})
			}
		}
	}
	return map[string]any{"hosts": all}, nil
}

// Held 是一个会话名下还没送完的话。
type Held struct {
	Session string        `json:"session"`
	State   message.State `json:"state"`
	Reason  string        `json:"reason" doc:"留着没送的原因，没有就是还没到时候"`
	Detail  string        `json:"detail"`
	Count   int           `json:"count"`
	Since   int64         `json:"since"` // 其中最早的一句
}

// held 把没送完的话按会话和原因归到一起。
func held(all []message.Message) []Held {
	groups := []Held{}
	for _, m := range all {
		if m.State.Over() {
			continue
		}
		h := Held{Session: m.To, State: m.State, Detail: m.Detail, Since: m.At}
		if m.Reason != nil {
			h.Reason = *m.Reason
		}
		i := slices.IndexFunc(groups, func(g Held) bool {
			return g.Session == h.Session && g.State == h.State && g.Reason == h.Reason
		})
		if i < 0 {
			i, groups = len(groups), append(groups, h)
		}
		groups[i].Count++
	}
	return groups
}

func (h Held) text() string {
	why := map[string]string{
		message.Streak:      fmt.Sprintf("已经连着让它接着做了 %d 次，等用户发话", session.MaxPushes),
		message.Halted:      "它是被人或额度停下的，等用户发话",
		message.Refused:     "没送成：" + h.Detail,
		message.NoInterrupt: "没能停下手上的一轮：" + h.Detail,
		message.Unheard:     "送出过一次，没有回音，等它下次能带话时再说",
	}[h.Reason]
	switch {
	case h.State == message.Unsure:
		why = "送出去了，查不清收到没有"
	case h.State == message.Sending:
		why = "正在送"
	case why == "":
		why = "还没到时候"
	}
	return fmt.Sprintf("%s 有 %d 句话没送完：%s", h.Session, h.Count, why)
}
