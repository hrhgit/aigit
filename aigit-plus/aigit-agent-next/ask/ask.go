// Package ask 管谁要听哪些事件，去问它们，把几家的回答合成一个。
package ask

import (
	"encoding/json/v2"
	"fmt"
	"maps"
	"reflect"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/match"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/message"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	usual   = 5 * time.Second
	longest = time.Minute
	// 停下前的检查可能要跑测试，另给一个上限。宿主那边登记的时限都比这两个长。
	longestStop = 10 * time.Minute
)

// Entry 是一条登记。
type Entry struct {
	V       int      `json:"v" doc:"格式版本，现在是 1"`
	Match   any      `json:"match" doc:"条件"`
	Answer  bool     `json:"answer,omitzero" doc:"agent 要等它的回答"`
	Timeout float64  `json:"timeout,omitzero" doc:"最多等几秒，默认 5"`
	Want    []string `json:"want,omitzero" doc:"要带上的大块内容：input、output、prompt、reply"`

	match *match.Match
	own   bool // 自己引起的事件也听
}

// Plugin 是听事件的一方：一个插件和它的几条登记，或一条规则。
type Plugin struct {
	Name string // 回答时写的名字
	// Group 是一起听的一组，事件按先后一条条给它们。一个规则文件是一组，一个插件自己是一组。
	Group string
	Where string // 规则写在哪个文件的第几行
	Flow  *pipe.Replay
	Mode  string
	Rule  *pipe.Rule // 是规则时，脚本进程里的第几条
	Serve bool       // 一直开着，不是每次一启

	entries []Entry
}

// Registry 是一个仓库里的全部登记。
type Registry struct {
	Plugins []Plugin
	Wraps   []match.Wrap
	// Rules 是各插件带来的规则放在哪个目录。
	Rules map[string]string
	// Problems 是写错的登记，照原样放着，状态里报出来。
	Problems []string
	off      []string // 在这台机器上停用的
	locate   kit.PluginLocator
	source   []kit.ConfigEntry
}

// Load 读登记。和 old 的来源一样就沿用它。
func Load(g *kit.Git, old *Registry) (*Registry, error) {
	source, err := g.ConfigRegexp(`^(aigit-agent\.((on|wrap|run|rules)\..*|off)|aigit\..*\.(program|registered)|aigit\.pluginpath)$`, false)
	if err != nil {
		return old, err
	}
	if old != nil && slices.Equal(source, old.source) {
		return old, nil
	}
	r := &Registry{source: source, locate: g.Plugins(), Rules: map[string]string{}}
	byName := map[string]*Plugin{}
	serves := map[string]bool{}
	for _, entry := range source {
		key, ours := strings.CutPrefix(entry.Key, "aigit-agent.")
		if !ours {
			continue
		}
		kind, name, _ := strings.Cut(key, ".")
		switch kind {
		case "off":
			r.off = append(r.off, entry.Value)
		case "rules":
			r.Rules[name] = entry.Value
		case "wrap":
			if words := strings.Fields(entry.Value); len(words) > 0 {
				r.Wraps = append(r.Wraps, words)
			}
		case "run":
			if serves[name] = entry.Value == "serve"; !serves[name] && entry.Value != "" {
				r.Problems = append(r.Problems, fmt.Sprintf("%s：只能写 serve，没有 %s", entry.Key, entry.Value))
			}
		case "on":
			parsed, err := Parse([]byte(entry.Value))
			if err != nil {
				r.Problems = append(r.Problems, fmt.Sprintf("%s：%v", entry.Key, err))
				continue
			}
			if byName[name] == nil {
				byName[name] = &Plugin{Name: name, Group: name}
			}
			byName[name].entries = append(byName[name].entries, parsed)
		}
	}
	for _, name := range slices.Sorted(maps.Keys(byName)) {
		p := byName[name]
		p.Serve = serves[name]
		if !r.Off(name) {
			r.Plugins = append(r.Plugins, *p)
		}
	}
	return r, nil
}

// Off 看一个名字停用了没有。停用一个规则文件，里面的几条都算。
func (r *Registry) Off(name string) bool {
	file, _, _ := strings.Cut(name, "#")
	return slices.Contains(r.off, name) || slices.Contains(r.off, file)
}

// With 加上别处来的几家，和连着的插件临时要听的。原来的不动。
func (r *Registry) With(more []Plugin, extra map[string][]Entry) *Registry {
	all := *r
	all.Plugins = append(slices.Clone(r.Plugins), more...)
	for i := range all.Plugins {
		p := &all.Plugins[i]
		p.entries = append(slices.Clone(p.entries), extra[p.Name]...)
	}
	return &all
}

// Parse 读一条登记。
func Parse(text []byte) (Entry, error) {
	e := Entry{own: true} // 程序凭 from 认得出自己的话，不替它挡
	if err := json.Unmarshal(text, &e, json.RejectUnknownMembers(true)); err != nil {
		return e, kit.Errorf("register", "登记读不出来：%v", err)
	}
	if e.V != event.Version {
		return e, kit.Errorf("register", "不支持登记格式 %d，这一版是 %d", e.V, event.Version)
	}
	condition, err := json.Marshal(e.Match)
	if err != nil {
		return e, err
	}
	return e, e.complete(condition)
}

// Listening 把规则在听的变成一家。
func Listening(name, group, where string, rule pipe.Rule, l pipe.Listen) (Plugin, error) {
	e := Entry{V: event.Version, Answer: l.Answer, Timeout: l.Timeout, Want: l.Want, own: l.Nested}
	err := e.complete(l.Match)
	return Plugin{Name: name, Group: group, Where: where, Rule: &rule, entries: []Entry{e}}, err
}

func (e *Entry) complete(condition []byte) (err error) {
	for _, want := range e.Want {
		if !slices.Contains([]string{"input", "output", "prompt", "reply"}, want) {
			return kit.Errorf("register", "want 里没有 %s", want)
		}
	}
	if e.Timeout < 0 {
		return kit.Errorf("register", "timeout 要写几秒")
	}
	e.match, err = match.Parse(condition)
	return err
}

// call 是要告诉一家的一件事。
type call struct {
	want    []string
	timeout time.Duration
	answer  bool
}

// picks 看这条事件要不要给它。answer 选的是要等回答的，否则是只听的。
func (p *Plugin) picks(e *event.Event, answer bool) (c call, ok bool) {
	for i := range p.entries {
		entry := &p.entries[i]
		waits := entry.Answer && len(e.Can) > 0
		if entry.Answer && e.Late || waits != answer || !entry.own && e.Cause != nil && *e.Cause == p.Group || !entry.match.Hits(e) {
			continue
		}
		ok = true
		c.answer = answer
		c.want = append(c.want, entry.Want...)
		limit := longest
		if e.Type == event.TurnEnd || e.Type == event.ActorEnd {
			limit = longestStop
		}
		timeout := usual
		if entry.Timeout > 0 {
			timeout = time.Duration(entry.Timeout * float64(time.Second))
		}
		c.timeout = max(c.timeout, min(timeout, limit))
	}
	return c, ok
}

// Want 是脚本登记时要求随事件带上的内容。
func (p *Plugin) Want() []string { return p.entries[0].Want }

// Hears 看它听不听这条事件，agent 等不等它回答。给试跑用。
func (p *Plugin) Hears(e *event.Event) (heard, waits bool) {
	if _, ok := p.picks(e, true); ok {
		return true, true
	}
	_, heard = p.picks(e, false)
	return heard, false
}

// Waited 给出要等谁回答这条事件。
func (r *Registry) Waited(e *event.Event) (names []string) {
	for i := range r.Plugins {
		if _, ok := r.Plugins[i].picks(e, true); ok {
			names = append(names, r.Plugins[i].Name)
		}
	}
	return names
}

// Ordered 是要回答这条事件、又一直开着的那些组。问它们之前，先让它们听完前面的事件。
func (r *Registry) Ordered(e *event.Event) (groups []string) {
	for i := range r.Plugins {
		p := &r.Plugins[i]
		if p.Rule == nil && !p.Serve || slices.Contains(groups, p.Group) {
			continue
		}
		if _, ok := p.picks(e, true); ok {
			groups = append(groups, p.Group)
		}
	}
	return groups
}

// Groups 是全部的组，按名字排。
func (r *Registry) Groups() (names []string) {
	for i := range r.Plugins {
		if group := r.Plugins[i].Group; !slices.Contains(names, group) {
			names = append(names, group)
		}
	}
	return names
}

// Listeners 是一组里要听这条事件、又不用等它回答的。要回答的登记遇到接不住回答的事件时也算。
func (r *Registry) Listeners(group string, e *event.Event) (all []*Plugin) {
	for i := range r.Plugins {
		if p := &r.Plugins[i]; p.Group == group {
			if _, ok := p.picks(e, false); ok {
				all = append(all, p)
			}
		}
	}
	return all
}

// instead 说明改写不了时该换成什么。
func instead(changes map[string]any) string {
	if command, ok := changes["command"].(string); ok && len(changes) == 1 {
		return "换成这条命令：" + command
	}
	line, _ := json.Marshal(changes, json.Deterministic(true))
	return "把参数换成：" + string(line)
}

// Merge 合并几家的回答，结果和谁先答完无关。
func Merge(e *event.Event, answers []store.Answer) store.Result {
	answers = slices.Clone(answers)
	slices.SortStableFunc(answers, func(a, b store.Answer) int { return strings.Compare(a.By, b.By) })
	result := store.Result{Seq: e.Seq}
	var texts, denies, continues []string
	changes := map[string]any{}
	by := map[string]string{}
	conflict := map[string]bool{}
	can := func(a store.Answer, what string, given bool) bool {
		if given && !slices.Contains(e.Can, what) {
			result.Notes = append(result.Notes, fmt.Sprintf("%s 回了 %s，此刻接不住", a.By, what))
			return false
		}
		return given
	}
	for _, a := range answers {
		can(a, event.CanKeep, a.Reply.Keep)
		can(a, event.CanDrop, a.Reply.Drop != "")
		if can(a, event.CanText, a.Reply.Text != "") {
			texts = append(texts, "["+a.By+"] "+message.Clip(a.Reply.Text, message.MaxNote, fmt.Sprintf("aigit agent why %d", e.Seq)))
		}
		if can(a, event.CanDeny, a.Reply.Deny != "") {
			denies = append(denies, "["+a.By+"] "+a.Reply.Deny)
		}
		if can(a, event.CanContinue, a.Reply.Continue != "") {
			continues = append(continues, "["+a.By+"] "+a.Reply.Continue)
		}
		if a.Reply.OrDeny && len(a.Reply.Rewrite) > 0 && !slices.Contains(e.Can, event.CanRewrite) && slices.Contains(e.Can, event.CanDeny) {
			denies = append(denies, "["+a.By+"] "+instead(a.Reply.Rewrite))
			result.Notes = append(result.Notes, fmt.Sprintf("这家宿主改写不了，%s 的改写换成了拦下", a.By))
			continue
		}
		if !can(a, event.CanRewrite, len(a.Reply.Rewrite) > 0) {
			continue
		}
		for _, key := range slices.Sorted(maps.Keys(a.Reply.Rewrite)) {
			value := a.Reply.Rewrite[key]
			if old, ok := changes[key]; ok && !reflect.DeepEqual(old, value) {
				conflict[key] = true
				result.Notes = append(result.Notes, fmt.Sprintf("%s 和 %s 把 %s 改得不一样，都没采纳", by[key], a.By, key))
				continue
			}
			changes[key], by[key] = value, a.By
		}
	}
	maps.DeleteFunc(changes, func(key string, _ any) bool { return conflict[key] })
	result.Reply = store.Reply{
		Text: strings.Join(texts, "\n\n"), Deny: strings.Join(denies, "\n\n"), Continue: strings.Join(continues, "\n\n"),
	}
	if len(denies) == 0 && len(changes) > 0 {
		result.Reply.Rewrite = changes
	}
	return result
}
