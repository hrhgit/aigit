package host

import (
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestOutputWindowContinuesAtCompleteRows(t *testing.T) {
	p := filepath.Join(t.TempDir(), "session.jsonl")
	if err := os.WriteFile(p, []byte("10 first\n11 second\n20 third"), 0o600); err != nil {
		t.Fatal(err)
	}
	parse := func(line []byte) HistoryRow {
		stamp, text, _ := strings.Cut(strings.TrimSpace(string(line)), " ")
		at, err := strconv.ParseInt(stamp, 10, 64)
		if err != nil {
			t.Fatal(err)
		}
		return HistoryRow{At: time.UnixMilli(at), Items: Content(at/1000, "agent", text)}
	}
	q := OutputQuery{At: 20, Count: 2}
	initial, err := ReadOutputs(p, q, parse, nil)
	if err != nil || len(initial.Before) != 2 || len(initial.After) != 0 || initial.Cursor == nil {
		t.Fatalf("应当等剩余的行写完：%+v %v", initial, err)
	}
	// 文字按宿主保存的长度保留。追加后只读上次的末尾。
	long := strings.Repeat("长", 90000)
	f, err := os.OpenFile(p, os.O_WRONLY|os.O_APPEND, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.WriteString("\n21 " + long + "\n22 more\n"); err != nil {
		t.Fatal(err)
	}
	if err := f.Close(); err != nil {
		t.Fatal(err)
	}
	q.Cursor = initial.Cursor
	got, err := ReadOutputs(p, q, parse, nil)
	if err != nil || len(got.Before) != 0 || len(got.After) != 2 || got.After[0].Text != "third" ||
		got.After[1].Text != long || got.Cursor != nil {
		t.Fatalf("恢复读到前 %d 后 %d 条，游标是否存在 %t：%v", len(got.Before), len(got.After), got.Cursor != nil, err)
	}
}
