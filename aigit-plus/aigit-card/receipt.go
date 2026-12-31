package main

import (
	"slices"
	"strconv"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type receipt struct {
	State   string  `json:"state"`
	Blocked *string `json:"blocked,omitzero"`
	Result  *string `json:"result,omitzero"`
	Error   string  `json:"error,omitzero" kit:"optional"`
	Message string  `json:"message,omitzero" kit:"optional"`
}

// 只有失败回执带错误码和说明。取消和放弃时保留可为 null 的原字段。
func (r receipt) MarshalJSON() ([]byte, error) {
	row := object{"state": r.State}
	switch r.State {
	case "accepted":
	case "cancelled":
		row["blocked"] = r.Blocked
	case "dropped":
		row["result"] = r.Result
	case "failed":
		row["error"], row["message"] = r.Error, r.Message
	default:
		return nil, kit.Errorf("format", "未知的交接回执 %q", r.State)
	}
	return encode(row), nil
}

func (r *receipt) UnmarshalJSON(data []byte) error {
	type raw receipt
	if err := kit.Decode(data, (*raw)(r)); err != nil {
		return err
	}
	switch r.State {
	case "accepted", "cancelled", "dropped":
		return nil
	case "failed":
		var fields struct {
			Error   string `json:"error"`
			Message string `json:"message"`
		}
		return kit.Decode(data, &fields)
	}
	return kit.Errorf("format", "未知的交接回执 %q", r.State)
}

func (c *card) receipt(generation uint64) receipt {
	return c.HandoffReceipts[strconv.FormatUint(generation, 10)]
}

func (c *card) recordReceipt(r receipt) {
	if c.HandoffReceipts == nil {
		c.HandoffReceipts = map[string]receipt{}
	}
	c.HandoffReceipts[strconv.FormatUint(c.Generation, 10)] = r
}

func (c *card) claiming() bool { return c.Handoff != nil && c.AssignedBy != nil && c.Dir == "" }
func (c *card) rejected() bool {
	return c.claiming() && slices.Contains([]string{"cancelled", "dropped", "failed"}, c.receipt(c.Generation).State)
}

func (c *card) canResume() bool {
	return !c.rejected() && (c.State == paused || c.State == waiting && c.Wait != nil)
}

func (c *card) stop(why *string) bool {
	if c.rejected() || c.State == paused && c.Moving == nil && !c.claiming() {
		return false
	}
	if c.claiming() {
		c.recordReceipt(receipt{State: "cancelled", Blocked: why})
	}
	if why != nil {
		c.pause(blocked, why)
	} else {
		c.pause(stopped, c.Result)
	}
	return true
}

func (c *card) rememberResult(key string, answer object) {
	if c.MoveResults == nil {
		c.MoveResults = map[string]object{}
	}
	c.MoveResults[key] = answer
}
