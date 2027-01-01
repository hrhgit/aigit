// Package match 是条件。挑事件、触发规则、等某件事发生都用这一份，全底座没有第二份。
package match

import (
	"encoding/json/v2"
	"reflect"
	"slices"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Any 是对上一个就行的几个值，只有一个时可以不写成数组。
type Any []string

// UnmarshalJSON 接受一个字符串或一组字符串。
func (a *Any) UnmarshalJSON(data []byte) error {
	if data[0] == '"' {
		*a = Any{""}
		return json.Unmarshal(data, &(*a)[0])
	}
	return json.Unmarshal(data, (*[]string)(a))
}

// Match 是一个条件，写了的几项要同时满足。
type Match struct {
	Tags    map[string]string `json:"tags,omitzero" doc:"会话带有这些标签"`
	Type    Any               `json:"type,omitzero" doc:"事件名，可写 tool.*"`
	Host    Any               `json:"host,omitzero" doc:"哪家宿主"`
	Session Any               `json:"session,omitzero" doc:"宿主/会话号"`
	Dir     Any               `json:"dir,omitzero" doc:"工作目录"`
	Actor   Any               `json:"actor,omitzero" doc:"main、sub 或子 agent 的编号"`
	Kind    Any               `json:"kind,omitzero" doc:"read、write、overwrite、run"`
	Path    Any               `json:"path,omitzero" doc:"读或写到这些路径，写法同 .gitignore"`
	Command Any               `json:"command,omitzero" doc:"以这些词开头的命令"`
	OK      *bool             `json:"ok,omitzero"`
	Outcome Any               `json:"outcome,omitzero" doc:"怎样结束的"`
	Data    map[string]any    `json:"data,omitzero" doc:"其他字段等于这个值"`
	Not     *Match            `json:"not,omitzero" doc:"里面写的全都对上时排除"`

	paths []pathRule
}

// Parse 读一个条件。写了不认识的项就报错，不会当没写。
func Parse(data []byte) (*Match, error) {
	m := &Match{}
	if err := json.Unmarshal(data, m, json.RejectUnknownMembers(true)); err != nil {
		return nil, kit.Errorf("match", "条件写错了：%v", err)
	}
	return m, m.compile()
}

func (m *Match) compile() error {
	for _, t := range m.Type {
		if own := strings.HasSuffix(t, "*") || event.Known(event.Type(t)); !own && !foreign(t) {
			return kit.Errorf("match", "没有事件 %s", t)
		}
	}
	for _, c := range m.Command {
		if len(strings.Fields(c)) == 0 {
			return kit.Errorf("match", "命令不能是空的")
		}
	}
	for _, p := range m.Path {
		rule, err := newPathRule(p)
		if err != nil {
			return err
		}
		m.paths = append(m.paths, rule)
	}
	if m.Not != nil {
		return m.Not.compile()
	}
	return nil
}

// foreign 是内核或插件自己的事件，底座不知道有哪些。
func foreign(t string) bool {
	head, _, dotted := strings.Cut(t, ".")
	return dotted && !slices.ContainsFunc(event.All, func(i event.Info) bool {
		return strings.HasPrefix(string(i.Type), head+".")
	})
}

// Hits 看一条事件对不对得上。
func (m *Match) Hits(e *event.Event) bool {
	host, _, _ := strings.Cut(e.Session, "/")
	for key, want := range m.Tags {
		if value, ok := e.Tags[key]; !ok || value != want {
			return false
		}
	}
	tool := e.Tool()
	switch {
	case m.Type != nil && !slices.ContainsFunc(m.Type, func(t string) bool { return typeHits(t, string(e.Type)) }),
		m.Host != nil && !slices.Contains(m.Host, host),
		m.Session != nil && !slices.Contains(m.Session, e.Session),
		m.Dir != nil && !slices.Contains(m.Dir, e.Dir),
		m.Actor != nil && !actorHits(m.Actor, e.Actor),
		m.Kind != nil && (tool == nil || !slices.ContainsFunc(tool.Kind, func(k string) bool { return slices.Contains(m.Kind, k) })),
		m.Path != nil && (tool == nil || !m.pathHits(tool)),
		m.Command != nil && (tool == nil || !commandHits(m.Command, tool.Commands)),
		m.OK != nil && (tool == nil || tool.OK == nil || *tool.OK != *m.OK),
		m.Outcome != nil && !slices.Contains(m.Outcome, outcomeOf(e.Data)),
		m.Data != nil && !dataHits(m.Data, e.Data),
		m.Not != nil && m.Not.Hits(e):
		return false
	}
	return true
}

func typeHits(want, got string) bool {
	if head, wild := strings.CutSuffix(want, "*"); wild {
		return strings.HasPrefix(got, head)
	}
	return want == got
}

func actorHits(want Any, actor *string) bool {
	if actor == nil {
		return slices.Contains(want, "main")
	}
	return slices.Contains(want, "sub") || slices.Contains(want, *actor)
}

// PathHits 用同一套条件筛出一次工具调用里匹配的单个文件。
func (m *Match) PathHits(path string) bool {
	return m.Path == nil || slices.ContainsFunc(m.paths, func(r pathRule) bool { return r.hits(path) })
}

func (m *Match) pathHits(t *event.Tool) bool {
	hit := m.PathHits
	return slices.ContainsFunc(t.Reads, func(r event.Read) bool { return hit(r.Path) }) ||
		t.Writes != nil && slices.ContainsFunc(*t.Writes, hit)
}

func commandHits(want Any, commands event.Commands) bool {
	for _, w := range want {
		words := strings.Fields(w)
		for _, c := range commands {
			if len(c) >= len(words) && slices.Equal(c[:len(words)], words) {
				return true
			}
		}
	}
	return false
}

func outcomeOf(data any) string {
	var o *event.Outcome
	switch d := data.(type) {
	case event.Tool:
		o = d.Outcome
	case event.Turned:
		o = &d.Outcome
	case event.Ended:
		o = &d.Outcome
	case event.Tasked:
		o = d.Outcome
	case event.Acted:
		o = d.Outcome
	}
	if o == nil {
		return ""
	}
	return string(*o)
}

// dataHits 比的是写出去的样子，所以插件自己的事件也能用。
func dataHits(want map[string]any, data any) bool {
	line, err := json.Marshal(data)
	if err != nil {
		return false
	}
	var got map[string]any
	if json.Unmarshal(line, &got) != nil {
		return false
	}
	for key, value := range want {
		if have, ok := got[key]; !ok || !reflect.DeepEqual(have, value) {
			return false
		}
	}
	return true
}
