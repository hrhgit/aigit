package store

import (
	"os"
	"path/filepath"
	"testing"
)

// 几项一起存，重开后都在。写了一半的最后一行丢掉，不影响前面的。
func TestDurableTable(t *testing.T) {
	path := filepath.Join(t.TempDir(), "t.jsonl")
	table, _, err := OpenDurable(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := table.Save(Row{"a", 1}, Row{"b", 2}, Row{"c", 3}); err != nil {
		t.Fatal(err)
	}
	if err := table.Save(Row{"b", nil}, Row{"c", 4}); err != nil {
		t.Fatal(err)
	}
	table.Close()
	f, err := os.OpenFile(path, os.O_APPEND|os.O_WRONLY, 0)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.WriteString(`{"key":"d","va`); err != nil {
		t.Fatal(err)
	}
	_ = f.Close()
	table, _, err = OpenDurable(path)
	if err != nil {
		t.Fatal(err)
	}
	defer table.Close()
	rows := table.Rows()
	if len(rows) != 2 || string(rows["a"]) != "1" || string(rows["c"]) != "4" {
		t.Errorf("重开后是 %v", rows)
	}
	if info, err := os.Stat(path); err != nil || info.Mode().Perm()&0o077 != 0 {
		t.Errorf("只有本人能读：%v %v", info.Mode(), err)
	}
}

// 同一次 Save 的每个截断点都只能读出整批的前态或后态。包括已经写完
// 第一项、最后一项只缺换行的情形。
func TestBatchCut(t *testing.T) {
	path := filepath.Join(t.TempDir(), "t.jsonl")
	table, _, err := OpenDurable(path)
	if err != nil {
		t.Fatal(err)
	}
	defer table.Close()
	if err := table.Save(Row{"old", 1}); err != nil {
		t.Fatal(err)
	}
	start := table.size
	if err := table.Save(Row{"new", 2}, Row{"old", nil}, Row{"other", 3}); err != nil {
		t.Fatal(err)
	}
	for cut := table.size; cut >= start; cut-- {
		if err := os.Truncate(path, cut); err != nil {
			t.Fatal(err)
		}
		rows, bad, err := ReadTable(path)
		if err != nil || bad != 0 {
			t.Fatalf("写了 %d 字节，坏行 %d：%v", cut-start, bad, err)
		}
		if cut == table.size {
			if len(rows) != 2 || string(rows["new"]) != "2" || string(rows["other"]) != "3" {
				t.Fatalf("写完后读到 %v", rows)
			}
		} else if len(rows) != 1 || string(rows["old"]) != "1" {
			t.Fatalf("在第 %d/%d 字节截断后读到半批 %v", cut-start, table.size-start, rows)
		}
	}
}
