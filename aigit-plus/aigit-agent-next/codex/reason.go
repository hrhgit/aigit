package codex

import (
	"encoding/json/v2"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

type finalError struct {
	Info  any    `json:"codex_error_info"`
	Reset *int64 `json:"resets_at"`
}

func (e finalError) stop() host.Stop {
	code, _ := e.Info.(string)
	if obj, ok := e.Info.(map[string]any); ok && len(obj) == 1 {
		for key := range obj {
			code = key
		}
	}
	result := host.Stop{ResetAt: e.Reset}
	switch strings.ToLower(strings.ReplaceAll(code, "_", "")) {
	case "", "unknown":
		return host.Stop{}
	case "usagelimitexceeded":
		result.Reason = "quota"
	case "ratelimitexceeded":
		result.Reason = "rate_limit"
	case "httpconnectionfailed", "responsestreamconnectionfailed", "responsestreamdisconnected":
		result.Reason = "network"
	case "apikeyspendlimitexceeded", "projectspendlimitexceeded", "organizationspendlimitexceeded", "gatewayspendlimitexceeded":
		result.Reason = "billing"
	case "unauthorized":
		result.Reason = "auth"
	default:
		result.Reason = "other"
	}
	return result
}

// 倒着读时先遇到结果，再遇到开始。只有最终记录能说明原因，重试和文字都不算。
func (Host) Reason(t host.Target, s host.Selector) host.Stop {
	var result host.Stop
	var selected string
	finals := map[string]host.Stop{}
	err := host.Backwards(transcript(t), func(line []byte) bool {
		var row struct {
			Type, Timestamp string
			Payload         struct {
				Type, TurnID string
				StartedAt    int64
				Error        finalError
			}
		}
		if json.Unmarshal(line, &row, json.MatchCaseInsensitiveNames(true)) != nil || row.Type != "event_msg" {
			return true
		}
		p := row.Payload
		if p.Type != "task_started" && p.Type != "task_complete" && p.Type != "turn_aborted" {
			return true
		}
		id := p.TurnID
		if s.Turn != "" && id != s.Turn {
			return true
		}
		if _, ok := finals[id]; !ok && id != "" {
			if p.Type == "task_complete" {
				finals[id] = p.Error.stop()
			} else {
				finals[id] = host.Stop{}
			}
		}
		if s.Turn != "" || s.Start == 0 {
			result = finals[id]
			return false
		}
		at := p.StartedAt
		if p.Type == "task_started" && at == 0 {
			at = host.Seconds(row.Timestamp)
		}
		if at == s.Start {
			if id == "" || selected != "" && selected != id {
				result = host.Stop{}
				return false
			}
			selected, result = id, finals[id]
		}
		if p.Type == "task_started" {
			delete(finals, id)
			if at > 0 && at < s.Start {
				return false
			}
		}
		return true
	})
	if err != nil {
		return host.Stop{}
	}
	return result
}
