package claude

import (
	"encoding/json/v2"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

type rejection struct {
	Status, ErrorCode string
	ResetsAt          any
}

type record struct {
	Type, Subtype, Timestamp, Error, APIError, StartupFailureReason   string
	PromptID, TurnPromptID, UUID, UserMessageUUID                     string
	SentAtMs                                                          int64
	IsSidechain, IsMeta, IsCompactSummary, IsAPIErrorMessage, IsError bool
	APIErrorStatus                                                    int
	Message                                                           struct{ Content any }
	QuotaLimits, RateLimitInfo, UsageLimit                            rejection
	NoResponse                                                        any
}

func (r record) request() bool {
	if r.Type != "user" || r.IsCompactSummary || r.IsMeta {
		return false
	}
	items := host.Content(0, "user", r.Message.Content)
	if len(items) == 0 {
		return r.PromptID != "" && r.Message.Content == nil
	}
	return !strings.HasPrefix(strings.TrimSpace(items[0].Text), "<task-notification>")
}

func (r record) failure() host.Stop {
	if r.Type == "result" && r.IsError {
		if r.StartupFailureReason == "gateway_signin_required" {
			return host.Stop{Reason: "auth"}
		}
		if r.Subtype == "error_max_turns" {
			return host.Stop{Reason: "other"}
		}
		return host.Stop{Reason: map[int]string{401: "auth", 403: "auth", 402: "billing", 429: "rate_limit"}[r.APIErrorStatus]}
	}
	if r.Type != "assistant" && r.Type != "rate_limit_event" {
		return host.Stop{}
	}
	for _, limit := range []rejection{r.QuotaLimits, r.RateLimitInfo} {
		if limit.Status == "rejected" {
			if limit.ErrorCode == "credits_required" {
				return host.Stop{Reason: "billing"}
			}
			return host.Stop{Reason: "quota", ResetAt: host.Timestamp(limit.ResetsAt)}
		}
	}
	if r.APIError == "usage_limit_reached" {
		return host.Stop{Reason: "quota"}
	}
	if r.APIError == "no_credential" {
		return host.Stop{Reason: "auth"}
	}
	switch r.Error {
	case "rate_limit", "overloaded":
		return host.Stop{Reason: "rate_limit"}
	case "authentication_failed", "authentication_error", "invalid_api_key", "oauth_org_not_allowed", "account_on_hold", "cloud_credential_error":
		return host.Stop{Reason: "auth"}
	case "billing_error":
		return host.Stop{Reason: "billing"}
	case "network_error", "connection_error":
		return host.Stop{Reason: "network"}
	}
	return host.Stop{}
}

type evidence struct {
	stop     host.Stop
	final    bool
	answered bool
}

func (e *evidence) observe(r record) {
	if e.answered {
		return
	}
	if r.Type == "system" && r.Subtype == "api_retry" {
		// 重试本身不能证明最后失败，只补充本轮最终错误的细节。
		if !e.final {
			return
		}
		switch {
		case e.stop.Reason == "rate_limit" && r.UsageLimit.ResetsAt != nil:
			e.stop = host.Stop{Reason: "quota", ResetAt: host.Timestamp(r.UsageLimit.ResetsAt)}
		case e.stop.Reason == "" && r.NoResponse != nil:
			e.stop.Reason = "network"
		case e.stop.Reason == "" && r.Error == "overloaded":
			e.stop.Reason = "rate_limit"
		}
		return
	}
	failure := r.failure()
	if failure.Reason != "" {
		if e.stop.Reason == "" || e.stop.Reason == "rate_limit" && (failure.Reason == "quota" || failure.Reason == "billing") {
			e.stop = failure
		}
	} else if r.Type == "assistant" && !r.IsAPIErrorMessage {
		e.answered = true
	}
	e.final = e.final || r.IsAPIErrorMessage || r.IsError
}

// 从末尾逐轮读，只有真正的新请求才能分隔两轮。队列变化和压缩摘要不截断证据。
func (Host) Reason(t host.Target, s host.Selector) host.Stop {
	var result host.Stop
	var seen evidence
	var matched, byID bool
	err := host.Backwards(transcript(t), func(line []byte) bool {
		var r record
		if json.Unmarshal(line, &r, json.MatchCaseInsensitiveNames(true)) != nil || r.IsSidechain {
			return true
		}
		if s.Turn != "" && (s.Turn == r.UserMessageUUID || s.Turn == r.TurnPromptID) {
			byID = true
		}
		if !r.request() {
			seen.observe(r)
			return true
		}
		defer func() { seen = evidence{} }()
		if s.Turn != "" {
			if !byID && r.PromptID != s.Turn && r.UUID != s.Turn {
				return true
			}
			result = seen.stop
			return false
		}
		at := r.SentAtMs / 1000
		if at == 0 {
			at = host.Seconds(r.Timestamp)
		}
		if s.Start == 0 {
			result = seen.stop
			return false
		}
		if at != s.Start {
			return !matched
		}
		if matched {
			result = host.Stop{}
			return false
		}
		matched = true
		result = seen.stop
		return true
	})
	if err != nil {
		return host.Stop{}
	}
	return result
}
