package claude

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

func TestLimitAcrossSummaryAndQueue(t *testing.T) {
	path := filepath.Join(t.TempDir(), "log")
	log := `{"type":"user","promptId":"a","sentAtMs":1798728480000,"message":{"content":"go"}}
{"type":"user","isCompactSummary":true,"message":{"content":"summary"}}
{"type":"user","message":{"content":"<task-notification>done</task-notification>"}}
{"type":"assistant","error":"rate_limit","apiError":"usage_limit_reached","isApiErrorMessage":true,"quotaLimits":{"status":"rejected","resetsAt":1798735000}}
{"type":"queue-operation","timestamp":"2026-12-31T00:00:00Z"}
{"type":"user","promptId":"b","sentAtMs":1798730045000,"message":{"content":"again"}}
{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1798735000}}
{"type":"assistant","error":"rate_limit","isApiErrorMessage":true}
`
	if err := os.WriteFile(path, []byte(log), 0600); err != nil {
		t.Fatal(err)
	}
	for _, start := range []int64{1798728480, 1798730045} {
		got := Host{}.Reason(host.Target{Address: host.Address{"transcript": path}}, host.Selector{Start: start})
		if got.Reason != "quota" || got.ResetAt == nil || *got.ResetAt != 1798735000 {
			t.Fatalf("%d %+v", start, got)
		}
	}
}

func TestLimitBelongsToOneRequest(t *testing.T) {
	path := filepath.Join(t.TempDir(), "log")
	log := `{"type":"user","promptId":"a","sentAtMs":1798728480123,"message":{"content":"one"}}
{"type":"assistant","error":"rate_limit","apiError":"usage_limit_reached","isApiErrorMessage":true}
{"type":"user","promptId":"b","sentAtMs":1798728480789,"message":{"content":"two"}}
{"type":"system","subtype":"api_retry","usageLimit":{"resetsAt":1798735000}}
{"type":"assistant","message":{"content":"OK"}}
{"type":"user","promptId":"c","sentAtMs":1798728481000,"message":{"content":"three"}}
{"type":"system","subtype":"api_retry","error":"overloaded"}
`
	if err := os.WriteFile(path, []byte(log), 0600); err != nil {
		t.Fatal(err)
	}
	target := host.Target{Address: host.Address{"transcript": path}}
	for _, sel := range []host.Selector{{Start: 1798728480}, {Turn: "b"}, {Turn: "c"}, {}} {
		if got := (Host{}).Reason(target, sel); got.Reason != "" || got.ResetAt != nil {
			t.Fatalf("%+v: %+v", sel, got)
		}
	}
	if got := (Host{}).Reason(target, host.Selector{Turn: "a"}); got.Reason != "quota" {
		t.Fatal(got)
	}
}
