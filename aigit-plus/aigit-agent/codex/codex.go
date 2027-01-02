// Package codex 翻译 Codex CLI 的 hook。
package codex

import (
	"encoding/json/v2"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type Host struct{}

func (Host) Name() string { return "codex" }
func (Host) Private(name string) bool {
	return name != "CODEX_HOME" && strings.HasPrefix(name, "CODEX_")
}

// 压缩后自带 SessionStart。模型请求只有开始能翻成 turn.step。
func (Host) Hooks() []string {
	return []string{"SessionStart", "UserPromptSubmit", "PreModelRequest", "PreToolUse", "PostToolUse",
		"PermissionRequest", "SubagentStart", "SubagentStop", "Stop", "Interrupt", "SessionEnd"}
}

type payload struct {
	RequestKind string         `json:"kind" kit:"optional"`
	Hook        string         `json:"hook_event_name"`
	Transcript  *string        `json:"transcript_path"`
	Session     string         `json:"session_id"`
	Cwd         string         `json:"cwd"`
	Turn        *string        `json:"turn_id"`
	Model       *string        `json:"model"`
	Source      string         `json:"source" kit:"optional"`
	Reason      *string        `json:"reason"`
	Actor       *string        `json:"agent_id"`
	Kind        *string        `json:"agent_type"`
	Prompt      *string        `json:"prompt"`
	Reply       *string        `json:"last_assistant_message"`
	Again       bool           `json:"stop_hook_active" kit:"optional"`
	Tool        string         `json:"tool_name" kit:"optional"`
	Call        *string        `json:"tool_use_id"`
	Input       map[string]any `json:"tool_input" kit:"optional"`
	Response    *string        `json:"tool_response"`
}

func (Host) Read(raw []byte, _ map[string]string) (*host.Report, error) {
	var p payload
	if err := kit.Decode(raw, &p); err != nil {
		return nil, err
	}
	if p.Session == "" || p.Hook == "" {
		return nil, kit.Errorf("payload", "Codex 没给会话号或 hook 名")
	}
	r := &host.Report{Hook: p.Hook, Session: p.Session, Cwd: p.Cwd, Turn: p.Turn, Actor: p.Actor, Model: p.Model}
	if p.Actor != nil && *p.Actor != "" {
		r.ActorWorker = "codex/" + *p.Actor
	}
	if p.Actor == nil && p.Transcript != nil {
		r.Address = address(*p.Transcript)
	}
	e := &event.Event{Actor: p.Actor, Can: []string{}}
	e.Worker = r.ActorWorker
	r.Events = []*event.Event{e}
	switch p.Hook {
	case "SessionStart":
		if p.Source == "startup" {
			p.Source = "new"
		}
		e.Type, e.Data, e.Can = event.SessionStart, event.Started{Source: p.Source, Model: p.Model}, []string{event.CanText}
	case "UserPromptSubmit":
		r.Big.Prompt = p.Prompt
		e.Type, e.Data, e.Can = event.TurnStart, event.Asked{By: "user"}, []string{event.CanText}
	case "PreModelRequest":
		// 压缩请求可能早于续开会话，不是用户回合的一步。
		if p.RequestKind != "sampling" {
			return nil, nil
		}
		e.Type, e.Data = event.TurnStep, event.Step{}
	case "PreToolUse", "PostToolUse":
		if p.Call == nil || *p.Call == "" || p.Tool == "" {
			return nil, kit.Errorf("payload", "%s 缺工具名或调用号", p.Hook)
		}
		if p.Input != nil {
			data, err := json.Marshal(p.Input, json.Deterministic(true))
			if err != nil {
				return nil, err
			}
			r.Big.Input = event.Ptr(string(data))
		}
		t := p.tool()
		if p.Hook == "PreToolUse" {
			e.Type, e.Data, e.Can = event.ToolAsk, t, []string{event.CanText, event.CanDeny}
		} else {
			// 失败和成功都给一段文字，后台命令等到轮询结束才报。
			t.Outcome = event.Ptr(event.Unknown)
			r.Big.Output = p.Response
			e.Type, e.Data, e.Can = event.ToolEnd, t, []string{event.CanText}
		}
	case "PermissionRequest":
		e.Type, e.Data = event.UserWait, event.Waiting{For: "permission", Tool: &p.Tool}
	case "SubagentStart", "SubagentStop":
		if p.Actor == nil || *p.Actor == "" {
			return nil, kit.Errorf("payload", "%s 缺子 agent 编号", p.Hook)
		}
		e.Type, e.Data = event.ActorStart, event.Acted{Kind: p.Kind}
		if p.Hook == "SubagentStop" {
			r.Big.Reply = p.Reply
			e.Type, e.Data = event.ActorEnd, event.Acted{Kind: p.Kind, Outcome: event.Ptr(event.Normal), Again: p.Again}
			e.Can = []string{event.CanContinue}
		}
	case "Stop":
		r.Big.Reply = p.Reply
		e.Type, e.Data, e.Can = event.TurnEnd, event.Turned{Outcome: event.Normal, Again: p.Again}, []string{event.CanContinue}
	case "Interrupt":
		r.Halted = true
		e.Type, e.Data = event.TurnEnd, event.Turned{Outcome: event.Failed, Reason: event.Ptr("interrupt")}
	case "SessionEnd":
		e.Type, e.Data = event.SessionEnd, event.Ended{Outcome: event.Normal, Reason: p.Reason}
	default:
		return nil, nil
	}
	return r, nil
}

func (p payload) tool() event.Tool {
	t := event.Tool{Tool: p.Tool, Call: p.Call, Kind: []string{event.KindRun}}
	command, _ := p.Input["command"].(string)
	switch p.Tool {
	case "exec_command":
		if cmd, ok := p.Input["cmd"].(string); ok && cmd != "" {
			t.Command = &cmd
		}
	case "Bash":
		if bg, ok := p.Input["run_in_background"].(bool); ok {
			t.Background = &bg
		}
		if command != "" && p.Input["shell"] == nil {
			t.Command = &command
		}
	case "apply_patch":
		return host.PatchTool(t, p.Cwd, command)
	}
	return t
}

func (Host) Write(r *host.Report, a host.Answer) ([]byte, error) {
	if a.Continue != "" {
		return json.Marshal(map[string]string{"decision": "block", "reason": a.Continue}, json.Deterministic(true))
	}
	if a.Text == "" && a.Deny == "" {
		return nil, nil
	}
	out := map[string]string{"hookEventName": r.Hook}
	if a.Text != "" {
		out["additionalContext"] = a.Text
	}
	if a.Deny != "" {
		out["permissionDecision"] = "deny"
		out["permissionDecisionReason"] = a.Deny
	}
	return json.Marshal(map[string]any{"hookSpecificOutput": out}, json.Deterministic(true))
}
