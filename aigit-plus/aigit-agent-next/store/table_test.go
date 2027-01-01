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
