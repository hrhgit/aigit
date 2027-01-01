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

// tableSize 是整理一次之前至少攒多大。
const tableSize = 4 << 20

// Table 是一张小表，全在内存里，改一项就在文件后面接一行，同一项以最后一行为准。
// 比每次整份替换快得多，攒大了再重写一份。
type Table struct {
	path string

	mu   sync.Mutex
	file *os.File
	size int64
	base int64 // 上次整理完有多大
	rows map[string]jsontext.Value
	// durable 让整理时也先落盘再替换。要紧的表才用。
	durable bool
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
func OpenTable(path string) (t *Table, bad int, err error) { return openTable(path, false) }

// OpenDurable 打开一张丢不起的表，用 Save 存。
func OpenDurable(path string) (t *Table, bad int, err error) { return openTable(path, true) }

func openTable(path string, durable bool) (t *Table, bad int, err error) {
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
	t = &Table{path: path, rows: rows, durable: durable}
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
	write := kit.WritePrivateAtomic
	if t.durable {
		write = func(path string, data []byte) error { return kit.WriteFileAtomic(path, data, true) }
	}
	if err := write(t.path, data); err != nil {
		return err
	}
	f, err := os.OpenFile(t.path, os.O_RDWR, 0o600)
	if err != nil {
		return err
	}
	if t.file != nil {
		_ = t.file.Close()
	}
	t.file, t.size, t.base = f, int64(len(data)), int64(len(data))
	return f.Chmod(0o600)
}

// Rows 是现在的全部内容。
func (t *Table) Rows() map[string]jsontext.Value {
	t.mu.Lock()
	defer t.mu.Unlock()
	return maps.Clone(t.rows)
}

// Row 是要存的一项，Value 是 nil 时删掉。
type Row struct {
	Key   string
	Value any
}

// Put 存一项，value 是 nil 时删掉。只进系统缓存，进程被杀不会丢，断电可能丢。
func (t *Table) Put(key string, value any) error { return t.save([]Row{{key, value}}, false) }

// Save 一起存几项，落盘以后才返回。没存成时内存里也不变。
func (t *Table) Save(rows ...Row) error { return t.save(rows, true) }

func (t *Table) save(all []Row, sync bool) error {
	var lines []byte
	values := make([]jsontext.Value, len(all))
	for i, r := range all {
		data, err := json.Marshal(r.Value)
		if err != nil {
			return err
		}
		line, err := json.Marshal(row{r.Key, data})
		if err != nil {
			return err
		}
		lines, values[i] = append(append(lines, line...), '\n'), data
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	_, err := t.file.WriteAt(lines, t.size)
	if err == nil && sync {
		err = t.file.Sync()
	}
	if err != nil {
		_ = t.file.Truncate(t.size)
		return kit.Errorf("write", "写不进 %s：%v", t.path, err)
	}
	t.size += int64(len(lines))
	for i, r := range all {
		if r.Value == nil {
			delete(t.rows, r.Key)
		} else {
			t.rows[r.Key] = values[i]
		}
	}
	// 本来就有这么多内容时，每次都整理没有用。
	if t.size > max(tableSize, 2*t.base) {
		return t.rewrite()
	}
	return nil
}

// Close 关掉文件。
func (t *Table) Close() {
	t.mu.Lock()
	defer t.mu.Unlock()
	_ = t.file.Close()
}
