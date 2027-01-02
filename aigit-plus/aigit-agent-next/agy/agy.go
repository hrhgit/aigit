// Package agy 翻译 Antigravity CLI 的 hook。
package agy

import (
	"encoding/json/v2"
	"path/filepath"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type Host struct{}

func (Host) Name() string { return "agy" }
func (Host) Private(name string) bool {
	return name == wakeEnv || strings.HasPrefix(name, "ANTIGRAVITY_")
}
func (Host) Hooks() []string {
	return []string{"SessionStart", "PreInvocation", "PreToolUse", "PostToolUse", "Stop"}
}

type payload struct {
	Hook       string  `json:"hookEventName"`
	ID         string  `json:"conversationId"`
	Root       string  `json:"rootConversationId"`
	Cwd        string  `json:"cwd"`
	Transcript *string `json:"transcriptPath"`
	Artifacts  *string `json:"artifactDirectoryPath"`
	Model      *string `json:"modelName"`
	Prompt     *string `json:"lastUserInput"`
	Invocation *int    `json:"invocationNum"`
	Call       *call   `json:"toolCall"`
	Result     *string `json:"result"`
	Error      *string `json:"error"`
	Idle       *bool   `json:"fullyIdle"`
	Reason     *string `json:"terminationReason"`
	Again      bool    `json:"continuationActive" kit:"optional"`
}

type call struct {
	ID   string         `json:"id"`
	Name string         `json:"name"`
	Args map[string]any `json:"args"`
}

func (Host) Read(raw []byte, env map[string]string) (*host.Report, error) {
	var p payload
	if err := kit.Decode(raw, &p); err != nil {
		return nil, err
	}
	if p.ID == "" || p.Root == "" || p.Hook == "" {
		return nil, kit.Errorf("payload", "agy 缺会话号或 hook 名")
	}
	r := &host.Report{Hook: p.Hook, Session: p.Root, Cwd: p.Cwd, Model: p.Model}
	if p.ID != p.Root {
		r.Actor = &p.ID
	} else {
		r.Address = address(&p, env)
	}
	e := &event.Event{Actor: r.Actor, Can: []string{}}
	r.Events = []*event.Event{e}
	switch p.Hook {
	case "SessionStart":
		if r.Actor != nil {
			e.Type, e.Data = event.ActorStart, event.Acted{}
		} else {
			e.Type, e.Data, e.Can = event.SessionStart, event.Started{Source: "new", Model: p.Model}, []string{event.CanText}
		}
	case "PreInvocation":
		if p.Invocation == nil {
			return nil, kit.Errorf("payload", "PreInvocation 缺 invocationNum")
		}
		// 同一会话的下一轮又从 0 计起。子会话的 0 属于主会话已开始的回合。
		if r.Actor == nil && *p.Invocation == 0 {
			r.Big.Prompt = p.Prompt
			by := "unknown"
			if p.Prompt != nil && *p.Prompt != "" {
				by = "user"
			}
			e.Type, e.Data = event.TurnStart, event.Asked{By: by}
		} else {
			e.Type, e.Data = event.TurnStep, event.Step{}
		}
		e.Can = []string{event.CanText}
	case "PreToolUse", "PostToolUse":
		if p.Call == nil || p.Call.ID == "" || p.Call.Name == "" {
			return nil, kit.Errorf("payload", "%s 缺工具名或调用号", p.Hook)
		}
		input, err := json.Marshal(p.Call.Args, json.Deterministic(true))
		if err != nil {
			return nil, err
		}
		r.Big.Input = event.Ptr(string(input))
		tool := p.Call.tool(r.Cwd)
		if p.Hook == "PreToolUse" {
			e.Type, e.Data, e.Can = event.ToolAsk, tool, []string{event.CanDeny}
		} else {
			r.Big.Output = p.Result
			// 命令的退出码只写在给模型看的文字里。退出 1 时 error 也是空的。
			tool.Outcome = event.Ptr(event.Unknown)
			if p.Error != nil && *p.Error != "" {
				tool.OK, tool.Outcome = event.Ptr(false), event.Ptr(event.Failed)
				r.Big.Output = p.Error
			} else if p.Error != nil && tool.Tool != "run_command" && p.Result != nil {
				tool.OK, tool.Outcome = event.Ptr(true), event.Ptr(event.Normal)
			}
			e.Type, e.Data = event.ToolEnd, tool
		}
	case "Stop":
		// 主会话停下了，后台还在跑，也算停下。子 agent 的要等它全部做完。
		if r.Actor != nil && p.Idle != nil && !*p.Idle {
			return nil, nil
		}
		outcome := event.Unknown
		if p.Error != nil && *p.Error != "" {
			outcome = event.Failed
		} else if p.Reason != nil && *p.Reason == "NO_TOOL_CALL" && p.Idle != nil {
			outcome = event.Normal
		}
		if r.Actor != nil {
			e.Type, e.Data = event.ActorEnd, event.Acted{Outcome: &outcome, Again: p.Again}
		} else {
			var background *bool
			if p.Idle != nil {
				background = event.Ptr(!*p.Idle)
			}
			e.Type, e.Data = event.TurnEnd, event.Turned{Outcome: outcome, Reason: p.Reason, Background: background, Again: p.Again}
		}
		if outcome == event.Normal {
			e.Can = []string{event.CanContinue}
		}
	default:
		return nil, nil
	}
	return r, nil
}

func (c *call) tool(cwd string) event.Tool {
	t := event.Tool{Tool: c.Name, Call: &c.ID, Kind: []string{event.KindRun}}
	path, _ := c.Args["Path"].(string)
	if path != "" && !filepath.IsAbs(path) {
		path = filepath.Join(cwd, path)
	}
	switch c.Name {
	case "read_file":
		t.Kind, t.Writes = []string{event.KindRead}, &event.Paths{}
		if path != "" {
			t.Reads = []event.Read{{Path: path}}
		}
	case "edit_file", "write_file":
		t.Kind = []string{event.KindWrite}
		if path != "" {
			t.Writes = &event.Paths{path}
		}
		if c.Name == "write_file" && c.Args["Overwrite"] == true {
			t.Kind = append(t.Kind, event.KindOverwrite)
		}
	case "run_command":
		if command, ok := c.Args["CommandLine"].(string); ok {
			t.Command = &command
		}
	}
	return t
}

func (Host) Write(r *host.Report, a host.Answer) ([]byte, error) {
	out := map[string]any{}
	switch {
	case a.Deny != "":
		out["decision"], out["reason"] = "deny", a.Deny
	case r.Hook == "PreToolUse":
		out["decision"] = "allow"
	case a.Continue != "":
		out["decision"], out["reason"] = "continue", a.Continue
	case a.Text != "":
		out["injectSteps"] = []any{map[string]any{"systemMessage": map[string]string{"systemMessage": a.Text}}}
	}
	return json.Marshal(out, json.Deterministic(true))
}
