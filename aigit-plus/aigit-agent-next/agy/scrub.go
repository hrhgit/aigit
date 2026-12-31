package agy

import (
	"encoding/json/v2"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// Scrub 舍掉记录目录、原话和结果，只保留工具参数的形状及影响翻译的值。
func (Host) Scrub(raw []byte) ([]byte, error) {
	var d map[string]any
	if err := kit.Decode(raw, &d); err != nil {
		return nil, err
	}
	for key, v := range d {
		switch key {
		case "hookEventName", "conversationId", "rootConversationId", "invocationNum", "executionNum", "stepIdx", "initialNumSteps", "modelName", "terminationReason", "fullyIdle", "continuationActive":
		case "cwd":
			d[key] = "/repo"
		case "lastUserInput", "result", "error":
			if v != nil && v != "" {
				d[key] = "x"
			}
		case "toolCall":
			call, _ := v.(map[string]any)
			args, _ := call["args"].(map[string]any)
			for k, val := range args {
				switch k {
				case "Path":
					args[k] = "/repo/file"
				case "Overwrite", "WaitMsBeforeAsync":
				default:
					if _, ok := val.(string); ok {
						args[k] = "x"
					} else {
						delete(args, k)
					}
				}
			}
			d[key] = map[string]any{"name": call["name"], "id": call["id"], "args": args}
		default:
			delete(d, key)
		}
	}
	return json.Marshal(d, json.Deterministic(true))
}
