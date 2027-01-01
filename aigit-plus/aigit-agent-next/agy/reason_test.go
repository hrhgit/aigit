package agy

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
)

func TestStoppedByQuota(t *testing.T) {
	root := t.TempDir()
	dir := filepath.Join(root, "log")
	if err := os.Mkdir(dir, 0700); err != nil {
		t.Fatal(err)
	}
	target := host.Target{Session: "4ee02330-fa6f-4421-923e-495acd12b6c5", Address: host.Address{"app": root}}
	data := "I1230 21:20:00.000000 1 server.go:1] conversation " + target.Session + "\nE1230 21:28:03.000000 1 errorreport.go:282] agent executor error: RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 1h34m5s.\n"
	if err := os.WriteFile(filepath.Join(dir, "cli-1.log"), []byte(data), 0600); err != nil {
		t.Fatal(err)
	}
	start := time.Date(2026, 12, 30, 21, 20, 0, 0, time.Local).Unix()
	got := Host{}.Reason(target, host.Selector{Start: start})
	if got.Reason != "quota" || got.ResetAt == nil || *got.ResetAt != start+483+5645 {
		t.Fatal(got)
	}
	if got := (Host{}).Reason(target, host.Selector{Start: start, End: start + 100}); got.Reason != "" {
		t.Fatal(got)
	}

	for _, other := range []string{
		strings.Replace(data, "agent executor error:", "conversation title generation for x:", 1),
		strings.Replace(data, "Resets in 1h34m5s", "Retry in 1h34m5s", 1),
		strings.Replace(data, "E1230", "I1230 21:21:00.000000 1 server.go:1] conversation 512cf1c6-7312-4221-aaed-f321bf40f503\nE1230", 1),
	} {
		if err := os.WriteFile(filepath.Join(dir, "cli-1.log"), []byte(other), 0600); err != nil {
			t.Fatal(err)
		}
		if got := (Host{}).Reason(target, host.Selector{Start: start}); got.Reason != "" {
			t.Fatal(got)
		}
	}
}
