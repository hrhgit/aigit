package store

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"maps"
	"os"
	"slices"
	"sync"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// tableSize 是整理一次之前最多攒多大。
const tableSize = 4 << 20

// Table 是一张小表，全在内存里，改一项就在文件后面接一行，同一项以最后一行为准。
// 比每次整份替换快得多，攒大了再重写一份。
type Table struct {
	path string

	mu   sync.Mutex
	file *os.File
	size int64
	rows map[string]jsontext.Value
}

type row struct {
	Key   string         `json:"key"`
	Value jsontext.Value `json:"value"` // null 是删掉
}

// ReadTable 只读一遍，不改文件。读不出来的行数在 bad 里，没写完的最后一行不算。
func ReadTable(path string) (rows map[string]jsontext.Value, bad int, err error) {
	rows = map[string]jsontext.Value{}
	f, err := os.Open(path)
	if os.IsNotExist(err) {
		return rows, 0, nil
	}
	if err != nil {
		return nil, 0, err
	}
	defer func() { _ = f.Close() }()
	lines := bufio.NewReaderSize(f, 64<<10)
	for {
		line, err := lines.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			return rows, bad, nil
		}
		if err != nil {
			return nil, 0, err
		}
		var r row
		if json.Unmarshal(line, &r) != nil || r.Key == "" {
			bad++
			continue
		}
		if r.Value.Kind() == 'n' {
			delete(rows, r.Key)
		} else {
			rows[r.Key] = r.Value.Clone()
		}
	}
}

// OpenTable 打开一张表，顺便整理。
func OpenTable(path string) (t *Table, bad int, err error) {
	rows, bad, err := ReadTable(path)
	if err != nil {
		return nil, 0, err
	}
	if bad > 0 { // 整理会丢掉读不出来的行，先留一份
		data, err := os.ReadFile(path)
		if err == nil {
			err = kit.WritePrivateAtomic(path+".bad", data)
		}
		if err != nil {
			return nil, bad, err
		}
	}
	t = &Table{path: path, rows: rows}
	return t, bad, t.rewrite()
}

func (t *Table) rewrite() error {
	var data []byte
	for _, key := range slices.Sorted(maps.Keys(t.rows)) {
		line, err := json.Marshal(row{key, t.rows[key]})
		if err != nil {
			return err
		}
		data = append(append(data, line...), '\n')
	}
	if err := kit.WritePrivateAtomic(t.path, data); err != nil {
		return err
	}
	f, err := os.OpenFile(t.path, os.O_RDWR, 0o600)
	if err != nil {
		return err
	}
	if t.file != nil {
		_ = t.file.Close()
	}
	t.file, t.size = f, int64(len(data))
	return nil
}

// Rows 是现在的全部内容。
func (t *Table) Rows() map[string]jsontext.Value {
	t.mu.Lock()
	defer t.mu.Unlock()
	return maps.Clone(t.rows)
}

// Put 存一项，value 是 nil 时删掉。
func (t *Table) Put(key string, value any) error {
	data, err := json.Marshal(value)
	if err != nil {
		return err
	}
	line, err := json.Marshal(row{key, data})
	if err != nil {
		return err
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if value == nil {
		delete(t.rows, key)
	} else {
		t.rows[key] = data
	}
	if t.size > tableSize {
		return t.rewrite()
	}
	if _, err := t.file.WriteAt(append(line, '\n'), t.size); err != nil {
		_ = t.file.Truncate(t.size)
		return kit.Errorf("write", "写不进 %s：%v", t.path, err)
	}
	t.size += int64(len(line)) + 1
	return nil
}

// Close 关掉文件。
func (t *Table) Close() {
	t.mu.Lock()
	defer t.mu.Unlock()
	_ = t.file.Close()
}
