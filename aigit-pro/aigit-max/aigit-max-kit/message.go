// Package maxkit 提供消息状态与会话/能力/请求目录的共享格式与校验，供 aigit-site、message 和 board 复用。
package maxkit

import (
	"encoding/json/jsontext"
	"fmt"
	"maps"
	"slices"
	"strings"
	"unicode"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const MessageFormat = 1

// MessageID 构造消息唯一编号（<发送机器>:<逻辑时钟>）。
func MessageID(from string, clock uint64) string {
	return fmt.Sprintf("%s:%d", from, clock)
}

// Message 是一条跨机器消息。附加字段保存在 Extensions 中。
type Message struct {
	ID          string                    `json:"id"`
	Clock       uint64                    `json:"clock"`
	FromMachine string                    `json:"from_machine"`
	FromAgent   *string                   `json:"from_agent"`
	ToMachine   string                    `json:"to_machine"`
	ToAgent     *string                   `json:"to_agent"`
	ToSession   *string                   `json:"to_session"`
	Body        string                    `json:"body"`
	Extensions  map[string]jsontext.Value `json:"-"`
}

// MessageState 是消息插件的状态文件，顶层扩展按原样保存在 Extensions 中。
type MessageState struct {
	Format     uint32                    `json:"format"`
	Clock      uint64                    `json:"clock"`
	Messages   map[string]Message        `json:"messages"`
	Extensions map[string]jsontext.Value `json:"-"`
}

// AgentSession 是一条已发现的会话元数据。
type AgentSession struct {
	Agent     string  `json:"agent"`
	Session   string  `json:"session"`
	Dir       string  `json:"dir"`
	IdleSince *int64  `json:"idle_since"`
	Title     *string `json:"title,omitzero"`
}

// SessionSnapshot 是一台机器最近上报的会话列表。
type SessionSnapshot struct {
	SeenAt   int64          `json:"seen_at"`
	Sessions []AgentSession `json:"sessions"`
}

// DefaultAgentSnapshot 是收件机公布的默认宿主类型。
type DefaultAgentSnapshot struct {
	SeenAt int64   `json:"seen_at"`
	Agent  *string `json:"agent"`
}

// AgentCapabilities 是一台机器上某个宿主可用的模型与思考档位。
type AgentCapabilities struct {
	Models           []string `json:"models" kit:"default"`
	ReasoningEfforts []string `json:"reasoning_efforts" kit:"default"`
}

// CapabilitySnapshot 是一台机器最新的能力目录。
type CapabilitySnapshot struct {
	SeenAt int64                        `json:"seen_at"`
	Agents map[string]AgentCapabilities `json:"agents"`
}

// TurnState 表示一次请求的当前状态。
type TurnState string

const (
	TurnRunning TurnState = "running"
	TurnWaiting TurnState = "waiting"
	TurnDone    TurnState = "done"
	TurnFailed  TurnState = "failed"
	TurnLost    TurnState = "lost"
)

func validTurnState(state TurnState) bool {
	switch state {
	case TurnRunning, TurnWaiting, TurnDone, TurnFailed, TurnLost:
		return true
	default:
		return false
	}
}

// SharedTurn 是跨机上报的一次请求记录。
type SharedTurn struct {
	Agent    string    `json:"agent"`
	Session  string    `json:"session"`
	Start    uint64    `json:"start"`
	End      *uint64   `json:"end"`
	State    TurnState `json:"state"`
	Text     *string   `json:"text,omitzero"`
	Reply    *string   `json:"reply,omitzero"`
	TextCut  *bool     `json:"text_cut,omitzero"`
	ReplyCut *bool     `json:"reply_cut,omitzero"`
	Dir      *string   `json:"dir,omitzero"`
	LastSeen *uint64   `json:"last_seen,omitzero"`
}

// TurnSnapshot 是一台机器最近上报的请求列表。
type TurnSnapshot struct {
	SeenAt int64        `json:"seen_at"`
	Turns  []SharedTurn `json:"turns"`
}

// DirectoryError 记录某个无法解读的目录扩展或单机报告。
type DirectoryError struct {
	Extension string  `json:"extension"`
	Machine   *string `json:"machine"`
}

// Directory 是按需解读后的各类目录快照与错误列表。
type Directory struct {
	Sessions      map[string]SessionSnapshot      `json:"sessions"`
	DefaultAgents map[string]DefaultAgentSnapshot `json:"default_agents"`
	Capabilities  map[string]CapabilitySnapshot   `json:"capabilities"`
	Turns         map[string]TurnSnapshot         `json:"turns"`
	Errors        []DirectoryError                `json:"errors"`
}

// ValidAgentType 核对宿主类型名非空、不含斜杠和空白。
func ValidAgentType(agent string) bool {
	return agent != "" && !strings.Contains(agent, "/") && strings.IndexFunc(agent, unicode.IsSpace) < 0
}

// ParseMessageState 严格解析消息状态 JSON，缺少必填字段或类型不符时报错。
func ParseMessageState(data []byte) (*MessageState, error) {
	var state MessageState
	if err := kit.Decode(data, &state); err != nil {
		return nil, kit.Errorf("message", "%v", err)
	}
	var fields map[string]jsontext.Value
	if err := kit.Decode(data, &fields); err != nil {
		return nil, kit.Errorf("message", "%v", err)
	}
	delete(fields, "format")
	delete(fields, "clock")
	delete(fields, "messages")
	state.Extensions = fields
	return &state, nil
}

// Validate 核对消息格式版本号及所有消息编号与时钟的一致性。
func (s *MessageState) Validate() error {
	if s.Format != MessageFormat {
		return kit.Errorf("message", "消息数据格式 %d 不受支持", s.Format)
	}
	for id, m := range s.Messages {
		if id != m.ID || id != MessageID(m.FromMachine, m.Clock) ||
			m.FromMachine == "" || m.Clock == 0 || m.Clock > s.Clock || m.ToMachine == "" {
			return kit.Errorf("message", "消息编号与发送方信息不一致")
		}
	}
	return nil
}

// Directory 按需解读会话、默认宿主、能力和请求目录，单机坏数据独立报错。
func (s *MessageState) Directory() Directory {
	dir := Directory{
		Sessions:      map[string]SessionSnapshot{},
		DefaultAgents: map[string]DefaultAgentSnapshot{},
		Capabilities:  map[string]CapabilitySnapshot{},
		Turns:         map[string]TurnSnapshot{},
		Errors:        []DirectoryError{},
	}
	decodeReports(s.Extensions, "sessions", dir.Sessions, &dir.Errors, func(snap *SessionSnapshot) bool {
		if snap.SeenAt <= 0 {
			return false
		}
		for _, entry := range snap.Sessions {
			if entry.Agent == "" || entry.Session == "" || entry.Dir == "" {
				return false
			}
		}
		return true
	})
	decodeReports(s.Extensions, "default_agents", dir.DefaultAgents, &dir.Errors, func(snap *DefaultAgentSnapshot) bool {
		return snap.SeenAt > 0 && (snap.Agent == nil || ValidAgentType(*snap.Agent))
	})
	decodeReports(s.Extensions, "capabilities", dir.Capabilities, &dir.Errors, func(snap *CapabilitySnapshot) bool {
		if snap.SeenAt <= 0 {
			return false
		}
		for name, caps := range snap.Agents {
			if name == "" || slices.Contains(caps.Models, "") || slices.Contains(caps.ReasoningEfforts, "") {
				return false
			}
		}
		return true
	})
	decodeReports(s.Extensions, "turns", dir.Turns, &dir.Errors, func(snap *TurnSnapshot) bool {
		if snap.SeenAt <= 0 {
			return false
		}
		for _, entry := range snap.Turns {
			if entry.Agent == "" || entry.Session == "" || !validTurnState(entry.State) {
				return false
			}
		}
		return true
	})
	return dir
}

func decodeReports[T any](extensions map[string]jsontext.Value, name string, out map[string]T, errs *[]DirectoryError, valid func(*T) bool) {
	raw, ok := extensions[name]
	if !ok {
		return
	}
	var entries map[string]jsontext.Value
	if kit.Decode(raw, &entries) != nil {
		*errs = append(*errs, DirectoryError{Extension: name, Machine: nil})
		return
	}
	for _, machine := range slices.Sorted(maps.Keys(entries)) {
		var snapshot T
		if machine != "" && kit.Decode(entries[machine], &snapshot) == nil && valid(&snapshot) {
			out[machine] = snapshot
		} else {
			m := machine
			*errs = append(*errs, DirectoryError{Extension: name, Machine: &m})
		}
	}
}
