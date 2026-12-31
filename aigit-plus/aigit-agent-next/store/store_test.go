package store

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
)

func open(t *testing.T, dir string) *Log {
	t.Helper()
	l, err := Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(l.Close)
	return l
}

func turn(id string) *event.Event {
	return &event.Event{V: event.Version, ID: id, Type: event.TurnStart, Can: []string{}, Data: event.Asked{By: "user"}}
}

func ids(t *testing.T, l *Log, since uint64) string {
	t.Helper()
	var all []string
	for {
		batch, _, err := l.Since(since, 100)
		if err != nil {
			t.Fatal(err)
		}
		if len(batch) == 0 {
			return strings.Join(all, " ")
		}
		for _, e := range batch {
			if e.Seq <= since {
				t.Fatalf("编号没有递增：%d 在 %d 之后", e.Seq, since)
			}
			all, since = append(all, e.ID), e.Seq
		}
	}
}

func TestSameEventIsKeptOnce(t *testing.T) {
	dir := t.TempDir()
	l := open(t, dir)
	first, again := turn("a"), turn("a")
	if err := l.Append(first, turn("b")); err != nil {
		t.Fatal(err)
	}
	if err := l.SaveAnswer(Answer{Seq: first.Seq, By: "guard"}); err != nil {
		t.Fatal(err)
	}
	reopened := open(t, dir)
	if err := reopened.Append(again, turn("c")); err != nil {
		t.Fatal(err)
	}
	if again.Seq != first.Seq || ids(t, reopened, 0) != "a b c" || len(reopened.Answers(first.Seq)) != 1 {
		t.Fatalf("重开后 a 的编号 %d、%d，记录 %q", first.Seq, again.Seq, ids(t, reopened, 0))
	}
}

func TestHalfLineIsDropped(t *testing.T) {
	dir := t.TempDir()
	l := open(t, dir)
	if err := l.Append(turn("a"), turn("b")); err != nil {
		t.Fatal(err)
	}
	path := l.segmentPath(1)
	data, _ := os.ReadFile(path)
	if err := os.WriteFile(path, data[:len(data)-9], 0o600); err != nil {
		t.Fatal(err)
	}
	reopened := open(t, dir)
	if err := reopened.Append(turn("c")); err != nil {
		t.Fatal(err)
	}
	if got := ids(t, open(t, dir), 0); got != "a c" {
		t.Fatalf("剩下 %q", got)
	}
}

// 断电可能丢掉最后几条事件，丢掉的编号不能再发给别的事件。
func TestLostNumbersAreNotReused(t *testing.T) {
	dir := t.TempDir()
	a, b := turn("a"), turn("b")
	if err := open(t, dir).Append(a); err != nil {
		t.Fatal(err)
	}
	if err := os.Truncate(filepath.Join(dir, "1.jsonl"), 0); err != nil {
		t.Fatal(err)
	}
	if err := open(t, dir).Append(b); err != nil {
		t.Fatal(err)
	}
	if b.Seq <= a.Seq {
		t.Fatalf("编号 %d 用了两次", a.Seq)
	}
}

func TestBrokenLineIsReported(t *testing.T) {
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "1.jsonl"), []byte("{\"v\":1 坏了\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := Open(dir); err == nil {
		t.Fatal("中间坏了应当报错，不能当没有")
	}
	if Check(dir) == nil {
		t.Fatal("自查应当发现")
	}
}

// 写满几段后，最近的从内存取，早的从文件取，两边接得上，大块内容不越积越多。
func TestManyEvents(t *testing.T) {
	dir := t.TempDir()
	l := open(t, dir)
	pad := strings.Repeat("x", 3000)
	for i := range 3000 {
		e := turn(fmt.Sprint(i))
		e.Cwd, e.Big.Output = pad, &pad
		if i == 2999 {
			huge := strings.Repeat("y", keepBig)
			e.Big.Output = &huge
		}
		if err := l.Append(e); err != nil {
			t.Fatal(err)
		}
	}
	segments, _ := l.segments()
	if len(segments) < 3 {
		t.Fatalf("只有 %d 段", len(segments))
	}
	if got := strings.Fields(ids(t, l, 0)); len(got) != 3000 || got[0] != "0" || got[2999] != "2999" {
		t.Fatalf("读回 %d 条", len(got))
	}
	if l.big > keepBig || l.Find("2998").Big.Output != nil {
		t.Fatalf("内存里还留着 %d 字节大块内容", l.big)
	}
	if w, err := l.Explain(5); err != nil || w == nil || w.Event.ID != "4" {
		t.Fatalf("找不到早的事件：%v %v", w, err)
	}
}

func TestTable(t *testing.T) {
	path := filepath.Join(t.TempDir(), "t.jsonl")
	reopen := func(bad int) *Table {
		t.Helper()
		table, got, err := OpenTable(path)
		if err != nil || got != bad {
			t.Fatalf("打开：%v，读不出来 %d 行", err, got)
		}
		t.Cleanup(table.Close)
		return table
	}
	table := reopen(0)
	big := strings.Repeat("x", 100<<10)
	for i := range 100 { // 超过上限，中间会整理
		if err := errors.Join(table.Put("a", big), table.Put("b", i), table.Put("c", 1)); err != nil {
			t.Fatal(err)
		}
	}
	if err := table.Put("c", nil); err != nil {
		t.Fatal(err)
	}
	if info, _ := os.Stat(path); info.Size() > tableSize+300<<10 {
		t.Errorf("没有整理，已有 %d 字节", info.Size())
	}
	f, _ := os.OpenFile(path, os.O_APPEND|os.O_WRONLY, 0)
	_, _ = f.WriteString("乱的\n{\"key\":\"b\",\"val")
	_ = f.Close()
	rows := reopen(1).Rows()
	if len(rows) != 2 || string(rows["b"]) != "99" {
		t.Errorf("读回 %d 项，b 是 %s", len(rows), rows["b"])
	}
	if again := reopen(0).Rows(); len(again) != 2 {
		t.Errorf("整理后剩 %d 项", len(again))
	}
}
