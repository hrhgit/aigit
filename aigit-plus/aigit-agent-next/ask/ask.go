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
}

// Plugin 是一个听事件的插件和它的几条登记。
type Plugin struct {
	Name    string
	entries []Entry
}

// Registry 是一个仓库里的全部登记。
type Registry struct {
	Plugins []Plugin
	Wraps   []match.Wrap
	// Problems 是写错的登记，照原样放着，状态里报出来。
	Problems []string
	locate   kit.PluginLocator
	source   []kit.ConfigEntry
}

// Load 读登记。和 old 的来源一样就沿用它。
func Load(g *kit.Git, old *Registry) (*Registry, error) {
	source, err := g.ConfigRegexp(`^aigit-agent\.(on|wrap)\.`, false)
	if err != nil {
		return old, err
	}
	if old != nil && slices.Equal(source, old.source) {
		return old, nil
	}
	r := &Registry{source: source, locate: g.Plugins()}
	byName := map[string]*Plugin{}
	for _, entry := range source {
		kind, name, _ := strings.Cut(strings.TrimPrefix(entry.Key, "aigit-agent."), ".")
		if kind == "wrap" {
			if words := strings.Fields(entry.Value); len(words) > 0 {
				r.Wraps = append(r.Wraps, words)
			}
			continue
		}
		parsed, err := parse(entry.Value)
		if err != nil {
			r.Problems = append(r.Problems, fmt.Sprintf("%s：%v", entry.Key, err))
			continue
		}
		if byName[name] == nil {
			byName[name] = &Plugin{Name: name}
		}
		byName[name].entries = append(byName[name].entries, parsed)
	}
	for _, name := range slices.Sorted(maps.Keys(byName)) {
		r.Plugins = append(r.Plugins, *byName[name])
	}
	return r, nil
}

func parse(text string) (Entry, error) {
	var e Entry
	if err := json.Unmarshal([]byte(text), &e, json.RejectUnknownMembers(true)); err != nil {
		return e, kit.Errorf("register", "登记读不出来：%v", err)
	}
	if e.V != event.Version {
		return e, kit.Errorf("register", "不支持登记格式 %d，这一版是 %d", e.V, event.Version)
	}
	for _, want := range e.Want {
		if !slices.Contains([]string{"input", "output", "prompt", "reply"}, want) {
			return e, kit.Errorf("register", "want 里没有 %s", want)
		}
	}
	condition, err := json.Marshal(e.Match)
	if err != nil {
		return e, err
	}
	e.match, err = match.Parse(condition)
	return e, err
}

// call 是要告诉一个插件的一件事。
type call struct {
	want    []string
	timeout time.Duration
}

// picks 看这条事件要不要给它。answer 选的是要等回答的，否则是只听的。
func (p *Plugin) picks(e *event.Event, answer bool) (c call, ok bool) {
	for i := range p.entries {
		entry := &p.entries[i]
		waits := entry.Answer && len(e.Can) > 0
		if entry.Answer && e.Late || waits != answer || !entry.match.Hits(e) {
			continue
		}
		ok = true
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

// Waited 给出要等谁回答这条事件。
func (r *Registry) Waited(e *event.Event) (names []string) {
	for i := range r.Plugins {
		if _, ok := r.Plugins[i].picks(e, true); ok {
			names = append(names, r.Plugins[i].Name)
		}
	}
	return names
}

// Listens 说这条事件要不要告诉它，不等回答。要回答的登记遇到接不住回答的事件时也算。
func (p *Plugin) Listens(e *event.Event) bool {
	_, ok := p.picks(e, false)
	return ok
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
