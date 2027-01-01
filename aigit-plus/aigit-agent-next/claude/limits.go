package claude

import (
	"bytes"
	"cmp"
	"encoding/json/v2"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

type report struct {
	Limits []struct {
		Kind    string   `json:"kind"`
		Percent *float64 `json:"percent"`
		Reset   any      `json:"resets_at"`
		Scope   struct {
			Surface any
			Model   *struct {
				Display string `json:"display_name"`
			}
		}
	} `json:"limits"`
	Extra struct {
		Enabled bool     `json:"is_enabled"`
		Percent *float64 `json:"utilization"`
		Limit   *float64 `json:"monthly_limit"`
		Used    *float64 `json:"used_credits"`
	} `json:"extra_usage"`
}

func (Host) Quota(dir, model string) (host.Quota, error) {
	out, err := query(dir, `{"type":"user","message":{"role":"user","content":"/usage"}}`, model)
	q := host.Unknown("direct", "usage_report_missing")
	for line := range bytes.Lines(out) {
		var row struct {
			Type, Subtype, APIKeySource, Model string
			Usage                              *struct {
				Limits report `json:"rate_limits"`
			} `json:"usage_report"`
		}
		if json.Unmarshal(line, &row, json.MatchCaseInsensitiveNames(true)) != nil {
			continue
		}
		if row.Type == "system" && row.Subtype == "init" {
			model = cmp.Or(model, row.Model)
			switch row.APIKeySource {
			case "none":
				q.Reason = "not_logged_in"
			case "ANTHROPIC_API_KEY", "apiKeyHelper", "/login managed key":
				q.Reason = "api_key_no_plan_quota"
			}
		}
		if row.Type == "assistant" && row.Usage != nil {
			return row.Usage.Limits.quota(model), nil
		}
	}
	return q, err
}

func family(model string) string {
	for _, word := range strings.FieldsFunc(strings.ToLower(model), func(r rune) bool { return r < 'a' || r > 'z' }) {
		switch word {
		case "haiku", "opus", "sonnet":
			return word
		}
	}
	return ""
}

func (r report) quota(model string) host.Quota {
	q := host.Unknown("direct", "partial")
	partial := false
	for _, w := range r.Limits {
		seconds := map[string]int64{"session": 18000, "five_hour": 18000, "weekly_all": 604800, "weekly_scoped": 604800, "seven_day": 604800}[w.Kind]
		if seconds == 0 {
			partial = true
			continue
		}
		remaining := host.Remaining(w.Percent)
		scoped := w.Scope.Model
		if w.Scope.Surface != nil || scoped != nil && (family(scoped.Display) == "" || family(model) == "") {
			partial = partial || remaining == nil || *remaining == 0
			continue
		}
		if scoped != nil && family(scoped.Display) != family(model) {
			continue
		}
		q.Windows = append(q.Windows, host.Window{Duration: seconds, Remaining: remaining, ResetAt: host.Timestamp(w.Reset)})
	}
	if !partial && len(q.Windows) == 0 {
		q.Reason = "no_known_windows"
	}
	q.Evaluate(false)
	if q.State == "available" && partial {
		q.State, q.Complete, q.Reason = "unknown", false, "partial"
	}
	e := r.Extra
	if q.State == "exhausted" && e.Enabled {
		var available bool
		switch {
		case e.Percent != nil && *e.Percent >= 0:
			available = *e.Percent < 100
		case e.Limit != nil && e.Used != nil && *e.Limit >= 0 && *e.Used >= 0:
			available = *e.Used < *e.Limit
		default:
			q.State, q.Complete, q.Reason, q.ResetAt = "unknown", false, "extra_usage_unknown", nil
			return q
		}
		q.Reason = "extra_usage_exhausted"
		if available {
			q.State, q.Complete, q.Reason, q.ResetAt = "available", !partial, "extra_usage", nil
		}
	}
	return q
}
