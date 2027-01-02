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

// Table 是一张小表，全在内存里，每次改动接一行，同一项以最后一行为准。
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
	Value jsontext.Value `json:"value" kit:"nullable"` // null 是删掉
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
		var batch []row
		if jsontext.Value(line).Kind() == '[' {
			err = kit.Decode(line, &batch)
		} else {
			batch = make([]row, 1)
			err = kit.Decode(line, &batch[0])
		}
		if err != nil || len(batch) == 0 || slices.ContainsFunc(batch, func(r row) bool { return r.Key == "" }) {
			bad++
			continue
		}
		apply(rows, batch)
	}
}

func apply(rows map[string]jsontext.Value, batch []row) {
	for _, r := range batch {
		if r.Value.Kind() == 'n' {
			delete(rows, r.Key)
		} else {
			rows[r.Key] = r.Value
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

// Save 一起存几项，落盘以后才返回。多项共用一行，截断后整批都不生效。
func (t *Table) Save(rows ...Row) error { return t.save(rows, true) }

func (t *Table) save(all []Row, sync bool) error {
	if len(all) == 0 {
		return nil
	}
	batch := make([]row, len(all))
	for i, r := range all {
		data, err := json.Marshal(r.Value)
		if err != nil {
			return err
		}
		batch[i] = row{r.Key, data}
	}
	var record any = batch
	if len(batch) == 1 {
		record = batch[0]
	}
	line, err := json.Marshal(record)
	if err != nil {
		return err
	}
	line = append(line, '\n')
	t.mu.Lock()
	defer t.mu.Unlock()
	// 先整理再追加。整理失败时，本次改动还没有写入。
	if t.size > max(tableSize, 2*t.base) {
		if err := t.rewrite(); err != nil {
			return err
		}
	}
	_, err = t.file.WriteAt(line, t.size)
	if err == nil && sync {
		err = t.file.Sync()
	}
	if err != nil {
		_ = t.file.Truncate(t.size)
		return kit.Errorf("write", "写不进 %s：%v", t.path, err)
	}
	t.size += int64(len(line))
	apply(t.rows, batch)
	return nil
}

// Close 关掉文件。
func (t *Table) Close() {
	t.mu.Lock()
	defer t.mu.Unlock()
	_ = t.file.Close()
}
