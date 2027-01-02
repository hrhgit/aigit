package dsh

import (
	"os"
	"path/filepath"
	"slices"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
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

func TestPackedOutputWindowUsesTheMessagePosition(t *testing.T) {
	path := filepath.Join(t.TempDir(), "session.jsonl.zstd")
	log := `{"type":"assistant/message","time":1000,"data":{"message":{"content":[{"type":"text","text":"old-a"}]}}}
{"type":"assistant/message","time":2000,"data":{"message":{"content":[{"type":"text","text":"old-b"}]}}}
{"type":"user/message","time":3000,"data":{"content":"[ci · abcdef0123456789] sent","source":{"kind":"aigit"}}}
{"type":"assistant/message","time":4000,"data":{"message":{"content":[{"type":"text","text":"new-a"}]}}}
`
	enc, err := zstd.NewWriter(nil)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = enc.Close() }()
	if err := os.WriteFile(path, enc.EncodeAll([]byte(log), nil), 0o600); err != nil {
		t.Fatal(err)
	}

	query := host.OutputQuery{At: 2000, Mark: "[ci · abcdef0123456789]", Count: 3}
	first, err := packedOutputs(path, query)
	if err != nil {
		t.Fatal(err)
	}
	if first.AnchorAt == nil || *first.AnchorAt != 3000 || len(first.Before) != 2 || len(first.After) != 1 ||
		!slices.Equal([]string{first.Before[0].Text, first.Before[1].Text, first.After[0].Text}, []string{"old-a", "old-b", "new-a"}) ||
		first.Cursor == nil {
		t.Fatalf("压缩记录里的送话前后位置不对：%+v", first)
	}
	query.Cursor = first.Cursor
	next, err := packedOutputs(path, query)
	if err != nil || len(next.After) != 0 || next.Cursor == nil || next.AnchorAt == nil || *next.AnchorAt != 3000 {
		t.Fatalf("压缩历史的续读应复用上次结果：%+v %v", next, err)
	}
}
