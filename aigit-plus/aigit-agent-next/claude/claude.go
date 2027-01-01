// Package claude 是 Claude Code 的适配器。
package claude

import (
	"encoding/json/v2"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Host 是 Claude Code。
type Host struct{}

// Name 是宿主名。
func (Host) Name() string { return "claude" }

// Private 见接口。
func (Host) Private(name string) bool {
	return name != "CLAUDE_CONFIG_DIR" && strings.HasPrefix(name, "CLAUDE")
}

// Hooks 里没有 Notification 和 PostCompact：前者和 PermissionRequest 说的是同一件事，
// 后者已经有 source 为 compact 的 SessionStart。
func (Host) Hooks() []string {
	return []string{
		"SessionStart", "SessionEnd", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure",
		"PostToolBatch", "PermissionRequest", "SubagentStart", "SubagentStop", "Stop", "StopFailure",
	}
}

type payload struct {
	Hook        string         `json:"hook_event_name"`
	Session     string         `json:"session_id"`
	Cwd         string         `json:"cwd"`
	Transcript  string         `json:"transcript_path"`
	Prompt      string         `json:"prompt"`
	PromptID    *string        `json:"prompt_id"`
	Model       *string        `json:"model"`
	Source      string         `json:"source"`
	Reason      *string        `json:"reason"`
	AgentID     *string        `json:"agent_id"`
	AgentType   *string        `json:"agent_type"`
	ToolName    string         `json:"tool_name"`
	ToolInput   map[string]any `json:"tool_input"`
	ToolUseID   *string        `json:"tool_use_id"`
	Response    any            `json:"tool_response"`
	DurationMS  *int64         `json:"duration_ms"`
	Error       string         `json:"error"`
	StopActive  bool           `json:"stop_hook_active"`
	LastMessage *string        `json:"last_assistant_message"`
	Background  []struct {
		ID string `json:"id"`
	} `json:"background_tasks"`
	ToolCalls []struct {
		ID string `json:"tool_use_id"`
	} `json:"tool_calls"`
}

// Read 见接口。
func (Host) Read(raw []byte, env map[string]string) (*host.Report, error) {
	var p payload
	if err := json.Unmarshal(raw, &p); err != nil {
		return nil, kit.Errorf("payload", "Claude 的 hook 内容读不出来：%v", err)
	}
	if p.Session == "" || p.Hook == "" {
		return nil, kit.Errorf("payload", "Claude 的 hook 内容里没有会话号或 hook 名")
	}
	if strings.HasPrefix(p.Hook, "Subagent") && p.AgentID == nil {
		return nil, kit.Errorf("payload", "%s 里没有子 agent 的编号", p.Hook)
	}
	pid, _ := strconv.Atoi(env["CLAUDE_PID"])
	r := &host.Report{
		Hook: p.Hook, Session: p.Session, PID: pid, Cwd: p.Cwd, Model: p.Model, Turn: p.PromptID, Actor: p.AgentID,
	}
	if p.AgentID == nil {
		r.Address = address(&p, env)
	}
	switch p.Hook {
	case "SessionStart":
		r.Switch = p.Source == "clear" || p.Source == "resume"
		source := p.Source
		if source == "startup" {
			source = "new"
		}
		add(r, event.SessionStart, event.Started{Source: source, Model: p.Model}, event.CanText)
	case "SessionEnd":
		add(r, event.SessionEnd, event.Ended{Outcome: event.Normal, Reason: p.Reason})
	case "UserPromptSubmit":
		by := "user"
		if task, ok := notice(p.Prompt); ok {
			by = "task"
			if task != nil {
				add(r, event.TaskEnd, *task)
			}
		} else {
			r.Big.Prompt = &p.Prompt
		}
		add(r, event.TurnStart, event.Asked{By: by}, event.CanText)
	case "PostToolBatch":
		for _, call := range p.ToolCalls {
			r.Settled = append(r.Settled, call.ID)
		}
		add(r, event.TurnStep, event.Step{}, event.CanText)
	case "PreToolUse":
		p.ask(r)
	case "PostToolUse", "PostToolUseFailure":
		p.end(r)
	case "PermissionRequest":
		waits := "permission"
		if p.ToolName == "AskUserQuestion" {
			waits = "answer"
		}
		add(r, event.UserWait, event.Waiting{For: waits, Tool: &p.ToolName})
	case "SubagentStart":
		add(r, event.ActorStart, event.Acted{Kind: p.AgentType})
	case "SubagentStop":
		// Claude 自己的小帮手（猜下一句话、写压缩摘要）也报结束，类型是空的，不算 agent 派的。
		if p.AgentType == nil || *p.AgentType == "" {
			return nil, nil
		}
		r.Big.Reply = p.LastMessage
		add(r, event.ActorEnd, event.Acted{Kind: p.AgentType, Outcome: event.Ptr(event.Normal), Again: p.StopActive}, event.CanContinue)
	case "Stop":
		p.stop(r)
	case "StopFailure":
		r.Big.Reply = p.LastMessage
		add(r, event.TurnEnd, event.Turned{Outcome: event.Failed, Reason: &p.Error})
		if kind := limits[p.Error]; kind != "" {
			r.Halted = true
			add(r, event.SessionLimit, event.Limited{Kind: kind})
		}
	default:
		return nil, nil
	}
	return r, nil
}

// limits 是要等或要人处理才能继续的停法。这里看不出是额度用完还是请求太密，都算 rate。
var limits = map[string]string{"rate_limit": "rate", "billing_error": "billing", "authentication_failed": "auth"}

func add(r *host.Report, t event.Type, data any, can ...string) {
	r.Events = append(r.Events, &event.Event{Type: t, Actor: r.Actor, Data: data, Can: append([]string{}, can...)})
}

func (p *payload) stop(r *host.Report) {
	r.Big.Reply = p.LastMessage
	turned := event.Turned{Outcome: event.Normal, Again: p.StopActive}
	if p.Background != nil {
		r.Running = []string{}
		for _, task := range p.Background {
			r.Running = append(r.Running, task.ID)
		}
		turned.Background = event.Ptr(len(r.Running) > 0)
	}
	add(r, event.TurnEnd, turned, event.CanContinue)
}

var noticeField = regexp.MustCompile(`<(task-id|tool-use-id|status)>([^<]*)</`)

// notice 认出后台任务结束时 Claude 替用户发的那句话。认出来但没写是哪个任务时 task 是 nil。
func notice(prompt string) (task *event.Tasked, ok bool) {
	text := strings.TrimSpace(prompt)
	if !strings.HasPrefix(text, "<task-notification>") || !strings.HasSuffix(text, "</task-notification>") {
		return nil, false
	}
	fields := map[string]string{}
	for _, m := range noticeField.FindAllStringSubmatch(text, -1) {
		if _, seen := fields[m[1]]; !seen {
			fields[m[1]] = m[2]
		}
	}
	if fields["task-id"] == "" {
		return nil, true
	}
	outcome := event.Unknown
	switch fields["status"] {
	case "completed":
		outcome = event.Normal
	case "failed", "killed":
		outcome = event.Failed
	}
	task = &event.Tasked{Task: fields["task-id"], Kind: "other", Outcome: &outcome}
	if call := fields["tool-use-id"]; call != "" {
		task.Call = &call
	}
	return task, true
}

// Write 见接口。每次 hook 只对应一种写法。
func (Host) Write(r *host.Report, a host.Answer) ([]byte, error) {
	if a.Continue != "" {
		return json.Marshal(map[string]any{"decision": "block", "reason": a.Continue}, json.Deterministic(true))
	}
	out := map[string]any{"hookEventName": r.Hook}
	if a.Deny != "" {
		out["permissionDecision"] = "deny"
		out["permissionDecisionReason"] = a.Deny
	} else if len(a.Rewrite) > 0 {
		out["updatedInput"] = a.Rewrite
	}
	if a.Text != "" {
		out["additionalContext"] = a.Text
	}
	if len(out) == 1 {
		return nil, nil
	}
	return json.Marshal(map[string]any{"hookSpecificOutput": out}, json.Deterministic(true))
}

// words 是会带上用户原话、模型的话或文件内容的字段。
var words = []string{
	"prompt", "last_assistant_message", "compact_summary", "content", "originalFile", "old_string", "new_string",
	"oldString", "newString", "lines", "stdout", "stderr", "description", "message", "questions", "answers", "text",
	"custom_instructions", "summary", "title",
}

// Scrub 见接口。
func (Host) Scrub(raw []byte) ([]byte, error) {
	var all map[string]any
	if err := json.Unmarshal(raw, &all); err != nil {
		return nil, kit.Errorf("payload", "Claude 的 hook 内容读不出来：%v", err)
	}
	prompt, _ := all["prompt"].(string)
	scrub(all)
	if _, ok := notice(prompt); ok {
		kept := ""
		for _, m := range noticeField.FindAllStringSubmatch(prompt, -1) {
			kept += "<" + m[1] + ">" + m[2] + "</" + m[1] + ">"
		}
		all["prompt"] = "<task-notification>" + kept + "</task-notification>"
	}
	return json.Marshal(all, json.Deterministic(true))
}

func scrub(value any) {
	switch v := value.(type) {
	case map[string]any:
		for key, inner := range v {
			if slices.Contains(words, key) && inner != nil {
				if text, ok := inner.(string); ok {
					v[key] = strings.Repeat("x", min(len(text), 8))
				} else {
					v[key] = []any{}
				}
				continue
			}
			scrub(inner)
		}
	case []any:
		for _, inner := range v {
			scrub(inner)
		}
	}
}

func asJSON(value any) *string {
	line, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return nil
	}
	return event.Ptr(string(line))
}

func abs(cwd, path string) string {
	if path == "" || filepath.IsAbs(path) || cwd == "" {
		return path
	}
	return filepath.Join(cwd, path)
}
