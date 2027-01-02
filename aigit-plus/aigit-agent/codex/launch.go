package codex

import "encoding/json/v2"

// 只有快速请求还没有执行任何内容时，连接阶段的 403 才是启动拒绝。
func (Host) LaunchResult(line []byte, speed string, executed bool) (string, bool) {
	var row struct {
		Type  string         `json:"type"`
		Error map[string]any `json:"error"`
	}
	if json.Unmarshal(line, &row) != nil {
		return "", false
	}
	switch row.Type {
	case "item.started", "item.completed", "item.updated", "turn.completed":
		return "", true
	case "error", "turn.failed":
		if row.Error == nil {
			_ = json.Unmarshal(line, &row.Error)
		}
	default:
		return "", false
	}
	info, _ := row.Error["codexErrorInfo"].(map[string]any)
	data, _ := row.Error["data"].(map[string]any)
	for _, field := range []any{row.Error["code"], data["code"], row.Error["codexErrorInfo"], info["code"]} {
		if field == "service_tier_not_allowed" || field == "serviceTierNotAllowed" {
			return "service_tier_not_allowed", false
		}
	}
	if _, ok := info["serviceTierNotAllowed"]; ok {
		return "service_tier_not_allowed", false
	}
	if speed == "fast" && !executed {
		for _, key := range []string{"httpConnectionFailed", "responseStreamConnectionFailed", "responseTooManyFailedAttempts"} {
			failure, _ := info[key].(map[string]any)
			if failure["httpStatusCode"] == float64(403) {
				return "fast_request_forbidden", false
			}
		}
	}
	return "", false
}
