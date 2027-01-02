package codex

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestMissingReportsOneAlarmPerSessionAndDirectory(t *testing.T) {
	home := t.TempDir()
	t.Setenv("CODEX_HOME", home)
	dir := filepath.Join(home, "sessions", "2027", "01", "02")
	if err := os.MkdirAll(dir, 0700); err != nil {
		t.Fatal(err)
	}
	record := func(file, id, work, at string) {
		t.Helper()
		log := fmt.Sprintf(`{"type":"session_meta","payload":{"id":%q,"cwd":%q}}
{"type":"event_msg","timestamp":%q,"payload":{"type":"task_complete"}}
`, id, work, at)
		if err := os.WriteFile(filepath.Join(dir, "rollout-"+file+".jsonl"), []byte(log), 0600); err != nil {
			t.Fatal(err)
		}
	}
	record("a", "desktop", "/work", "1970-01-01T00:00:25Z")
	record("b", "desktop", "/work", "1970-01-01T00:00:20Z")
	record("c", "desktop", "/other", "1970-01-01T00:00:21Z")
	record("d", "seen", "/work", "1970-01-01T00:00:22Z")
	record("e", "older", "/work", "1970-01-01T00:00:09Z")
	alarms, err := (Host{}).Missing(map[string]int64{"/work": 10, "/other": 10}, map[string]bool{"codex/seen": true})
	if err != nil {
		t.Fatal(err)
	}
	if len(alarms) != 2 || alarms[0]["dir"] != "/work" || alarms[0]["since"] != int64(20) || alarms[1]["dir"] != "/other" {
		t.Fatal(alarms)
	}
	for _, alarm := range alarms {
		if alarm["kind"] != "hook_missing" || alarm["session"] != "codex/desktop" || !strings.Contains(alarm["text"].(string), "完全退出") {
			t.Fatal(alarm)
		}
	}
}
