package codex

import (
	"encoding/json/v2"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Scrub 只留下翻译所需的字段。工具参数还可能装着发给子 agent 的原话。
func (Host) Scrub(raw []byte) ([]byte, error) {
	var d map[string]any
	if err := kit.Decode(raw, &d); err != nil {
		return nil, err
	}
	for key, v := range d {
		switch key {
		case "hook_event_name", "session_id", "turn_id", "model", "source", "reason", "agent_id", "agent_type", "stop_hook_active", "tool_use_id", "tool_name", "trigger", "permission_mode", "kind", "tool_target_is_remote":
		case "cwd":
			d[key] = "/repo"
		case "prompt", "last_assistant_message", "tool_response":
			if v != nil {
				d[key] = "x"
			}
		case "tool_input":
			input, _ := v.(map[string]any)
			clean := map[string]any{}
			for k := range input {
				clean[k] = "x"
			}
			if command, ok := input["command"].(string); ok && d["tool_name"] == "apply_patch" {
				clean["command"] = host.ScrubPatch(command)
			}
			d[key] = clean
		default:
			delete(d, key)
		}
	}
	return json.Marshal(d, json.Deterministic(true))
}
