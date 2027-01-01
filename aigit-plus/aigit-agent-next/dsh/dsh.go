// Package dsh 翻译 DeepSeek Harness 进程内事件，由 bridge.mjs 转交。
package dsh

import (
	"encoding/json/v2"
	"strconv"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type Host struct{}

func (Host) Name() string { return "dsh" }
func (Host) Private(name string) bool {
	return name != "DSH_HOME" && strings.HasPrefix(name, "DSH_")
}
func (Host) Hooks() []string {
	return []string{"agent/created", "agent/pre-step", "tools/pre-execute", "tools/post-execute",
		"approval/asked", "job/settled", "compaction/end", "agent/turn-stopping", "turn/end", "session/disposed"}
}

type payload struct {
	Hook    string `json:"hook"`
	Session string `json:"session"`
	Root    string `json:"root"`
	Cwd     string `json:"cwd"`
	PID     int    `json:"pid" kit:"optional"`
	Wake    *struct {
		Port  int    `json:"port"`
		Token string `json:"token"`
	} `json:"wake"`
	Source   string         `json:"source" kit:"optional"`
	Turn     *int           `json:"turn"`
	Step     *int           `json:"step"`
	Messages []message      `json:"messages" kit:"optional"`
	Again    bool           `json:"again" kit:"optional"`
	Name     string         `json:"name" kit:"optional"`
	Call     *string        `json:"callId"`
	Args     map[string]any `json:"args" kit:"optional"`
	Result   *result        `json:"result"`
	Data     struct {
		Tool   *string `json:"toolName"`
		Job    string  `json:"jobId" kit:"optional"`
		Status string  `json:"status" kit:"optional"`
		Turn   *int    `json:"turn"`
		Reason *struct {
			Kind string `json:"kind"`
		} `json:"reason"`
	} `json:"data" kit:"optional"`
}

type message struct {
	Source *struct {
		Kind string `json:"kind"`
	} `json:"source"`
	Content []struct {
		Type string  `json:"type"`
		Text *string `json:"text"`
	} `json:"content"`
}

func (Host) Read(raw []byte, env map[string]string) (*host.Report, error) {
	var p payload
	if err := kit.Decode(raw, &p); err != nil {
		return nil, err
	}
	if p.Session == "" || p.Root == "" || p.Hook == "" {
		return nil, kit.Errorf("payload", "dsh 缺会话号或事件名")
	}
	r := &host.Report{Hook: p.Hook, Session: p.Root, Cwd: p.Cwd, PID: p.PID}
	if p.Root != p.Session {
		r.Actor = &p.Session
	} else {
		r.Address = address(&p, env)
	}
	if p.Turn != nil && r.Actor == nil {
		r.Turn = event.Ptr(strconv.Itoa(*p.Turn))
	}
	e := &event.Event{Actor: r.Actor, Can: []string{}}
	r.Events = []*event.Event{e}
	switch p.Hook {
	case "agent/created":
		if r.Actor != nil {
			e.Type, e.Data = event.ActorStart, event.Acted{}
		} else {
			if p.Source == "startup" {
				p.Source = "new"
			}
			e.Type, e.Data, e.Can = event.SessionStart, event.Started{Source: p.Source}, []string{event.CanText}
		}
	case "compaction/end":
		e.Type, e.Data = event.SessionStart, event.Started{Source: "compact"}
	case "agent/pre-step":
		if p.Step == nil || p.Turn == nil {
			return nil, kit.Errorf("payload", "dsh 缺回合号或步数")
		}
		if *p.Step == 1 && r.Actor == nil {
			by := "unknown"
			r.Big.Prompt = said(p.Messages, "user")
			if heard := said(p.Messages, bridge); heard != nil {
				r.Heard = *heard
			}
			if r.Big.Prompt != nil {
				by = "user"
			}
			e.Type, e.Data = event.TurnStart, event.Asked{By: by}
		} else {
			e.Type, e.Data = event.TurnStep, event.Step{}
		}
		e.Can = []string{event.CanText}
	case "tools/pre-execute", "tools/post-execute":
		if err := p.tool(r, e); err != nil {
			return nil, err
		}
	case "approval/asked":
		e.Type, e.Data = event.UserWait, event.Waiting{For: "permission", Tool: p.Data.Tool}
	case "job/settled":
		if p.Data.Job == "" {
			return nil, kit.Errorf("payload", "dsh 缺任务号")
		}
		outcome := event.Unknown
		switch p.Data.Status {
		case "completed":
			outcome = event.Normal
		case "failed", "killed":
			outcome = event.Failed
		}
		e.Type, e.Data = event.TaskEnd, event.Tasked{Task: p.Data.Job, Outcome: &outcome}
	case "turn/end", "agent/turn-stopping":
		outcome := event.Normal
		var reason *string
		if p.Hook == "agent/turn-stopping" {
			e.Can = []string{event.CanContinue}
		} else {
			if p.Data.Reason == nil || p.Data.Turn == nil {
				return nil, kit.Errorf("payload", "dsh 缺结束原因或回合号")
			}
			reason = &p.Data.Reason.Kind
			if r.Actor == nil {
				r.Turn = event.Ptr(strconv.Itoa(*p.Data.Turn))
			}
			if *reason != "completed" {
				outcome, r.Halted = event.Failed, *reason == "aborted"
			}
		}
		if r.Actor != nil {
			e.Type, e.Data = event.ActorEnd, event.Acted{Outcome: &outcome, Again: p.Again}
		} else {
			e.Type, e.Data = event.TurnEnd, event.Turned{Outcome: outcome, Reason: reason, Again: p.Again}
		}
	case "session/disposed":
		e.Type, e.Data = event.SessionEnd, event.Ended{Outcome: event.Normal}
	default:
		return nil, nil
	}
	return r, nil
}

// said 取出一种来源的话。
func said(messages []message, kind string) *string {
	var text []string
	for _, m := range messages {
		if m.Source == nil || m.Source.Kind != kind {
			continue
		}
		for _, part := range m.Content {
			if part.Type == "text" && part.Text != nil {
				text = append(text, *part.Text)
			}
		}
	}
	if len(text) == 0 {
		return nil
	}
	return event.Ptr(strings.Join(text, "\n"))
}

func (Host) Write(_ *host.Report, a host.Answer) ([]byte, error) {
	if a.Text == "" && a.Deny == "" && a.Continue == "" {
		return nil, nil
	}
	return json.Marshal(struct {
		Text     string `json:"text,omitzero"`
		Deny     string `json:"deny,omitzero"`
		Continue string `json:"continue,omitzero"`
	}{a.Text, a.Deny, a.Continue})
}
