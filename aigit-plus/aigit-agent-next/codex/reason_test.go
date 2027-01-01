package codex

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

func TestOnlyTerminalErrorForSelectedTurn(t *testing.T) {
	path := filepath.Join(t.TempDir(), "history")
	log := `{"type":"event_msg","timestamp":"1970-01-01T00:00:10Z","payload":{"type":"task_started","turn_id":"first"}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"first","error":{"codex_error_info":"usage_limit_exceeded","resets_at":99}}}
{"type":"event_msg","payload":{"type":"task_started","turn_id":"second","started_at":20}}
{"type":"event_msg","payload":{"type":"error","turn_id":"second","error":{"codex_error_info":"usage_limit_exceeded"}}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"second","error":{"status":429,"message":"usage_limit_exceeded"}}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"third","started_at":20,"error":{"codexErrorInfo":"rateLimitExceeded"}}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"fourth","started_at":30,"error":{"codexErrorInfo":{"responseStreamDisconnected":{}}}}}
`
	if err := os.WriteFile(path, []byte(log), 0600); err != nil {
		t.Fatal(err)
	}
	target := host.Target{Address: host.Address{"transcript": path}}
	for query, want := range map[host.Selector]string{
		{Start: 10}: "quota", {Turn: "first"}: "quota", {Turn: "second"}: "", {Start: 20}: "", {Turn: "third"}: "rate_limit", {}: "network", {Start: 31}: "",
	} {
		got := (Host{}).Reason(target, query)
		if got.Reason != want || want == "quota" && (got.ResetAt == nil || *got.ResetAt != 99) {
			t.Errorf("%+v got %+v, want %s", query, got, want)
		}
	}
}
