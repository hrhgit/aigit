package dsh

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/klauspost/compress/zstd"
)

func TestPackedRecent(t *testing.T) {
	home := t.TempDir()
	dir := filepath.Join(home, "sessions", "p", "s")
	if err := os.MkdirAll(dir, 0700); err != nil {
		t.Fatal(err)
	}
	log := `{"type":"user/message","time":1000,"data":{"content":[{"type":"text","text":"go"}],"source":{"kind":"user"}}}
{"type":"user/message","data":{"content":"context","source":{"kind":"runtime-context"}}}
{"type":"assistant/message","time":2000,"data":{"message":{"content":[{"type":"tool-call","name":"read","arguments":"{}"},{"type":"text","text":"ok"}]}}}
`
	enc, err := zstd.NewWriter(nil)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = enc.Close() }()
	if err = os.WriteFile(filepath.Join(dir, "session.v4.jsonl.zstd"), enc.EncodeAll([]byte(log), nil), 0600); err != nil {
		t.Fatal(err)
	}
	items, err := Host{}.Recent(host.Target{Address: host.Address{"home": home}, Session: "s"}, 3)
	if err != nil || len(items) != 3 || items[0].Text != "go" || items[1].Tool != "read" || items[2].Text != "ok" {
		t.Fatal(items, err)
	}
}
