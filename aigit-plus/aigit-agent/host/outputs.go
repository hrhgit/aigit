package host

import (
	"bufio"
	"errors"
	"io"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// OutputReader 读一个送话时刻前后的 AI 文字，用游标继续已开始的读取。
type OutputReader interface {
	Outputs(Target, OutputQuery) (OutputPage, error)
}

type OutputQuery struct {
	At     int64         `json:"at"`
	Mark   string        `json:"mark,omitzero"`
	Count  int           `json:"count"`
	Cursor *OutputCursor `json:"cursor,omitzero"`
}

type OutputCursor struct {
	Source    string       `json:"source"`
	Offset    int64        `json:"offset"`
	Prior     []OutputText `json:"prior,omitzero"`
	AnchorAt  *int64       `json:"anchor_at"`
	Collected int          `json:"collected"`
}

type OutputText struct {
	At   int64  `json:"at"` // Unix 毫秒
	Text string `json:"text"`
}

type OutputPage struct {
	Before   []OutputText  `json:"before"`
	After    []OutputText  `json:"after"`
	AnchorAt *int64        `json:"anchor_at"`
	Cursor   *OutputCursor `json:"cursor"`
}

// HistoryRow 是适配器读出的一行，Recent 沿用 Item 原有的秒级时间。
type HistoryRow struct {
	At    time.Time
	Items []Item
}

func (r HistoryRow) Seconds() int64 {
	if r.At.IsZero() {
		return 0
	}
	return r.At.Unix()
}

func (r HistoryRow) Outputs() (out []OutputText) {
	var at int64
	if !r.At.IsZero() {
		at = r.At.UnixMilli()
	}
	for _, item := range r.Items {
		if item.Who == "agent" && strings.TrimSpace(item.Text) != "" {
			out = append(out, OutputText{At: at, Text: item.Text})
		}
	}
	return
}

// ReadOutputs 第一次从送话时刻附近开始，之后只读文件里新写完的行。
// 写了 Mark 时，以宿主记录中实际收到这一句的位置为界。
func ReadOutputs(path string, query OutputQuery, parse func([]byte) HistoryRow, heard func([]byte) Line) (OutputPage, error) {
	page := OutputPage{Before: []OutputText{}, After: []OutputText{}}
	if path == "" {
		return page, kit.Errorf("no_history", "找不到会话记录")
	}
	f, err := os.Open(path)
	if errors.Is(err, os.ErrNotExist) {
		return page, kit.Errorf("no_history", "找不到会话记录")
	}
	if err != nil {
		return page, err
	}
	defer func() { _ = f.Close() }()

	cursor := OutputCursor{Source: path}
	if query.Cursor == nil {
		err = cursor.start(f, query, parse)
	} else {
		cursor = *query.Cursor
		info, statErr := f.Stat()
		if statErr != nil {
			return page, statErr
		}
		if cursor.Source != path || cursor.Offset > info.Size() {
			return page, kit.Errorf("history_changed", "原会话记录的位置已变化")
		}
	}
	if err != nil {
		return page, err
	}
	if _, err := f.Seek(cursor.Offset, io.SeekStart); err != nil {
		return page, err
	}
	if query.Mark == "" && cursor.AnchorAt == nil {
		page.anchor(&cursor, query.At)
	}
	return page.read(bufio.NewReader(f), &cursor, query, parse, heard)
}

func (c *OutputCursor) start(f *os.File, q OutputQuery, parse func([]byte) HistoryRow) error {
	err := backwards(f, func(offset int64, line []byte) bool {
		row := parse(line)
		if row.At.IsZero() || row.At.UnixMilli() >= q.At {
			return true
		}
		if c.Offset == 0 {
			c.Offset = offset + int64(len(line)) + 1
		}
		words := row.Outputs()
		slices.Reverse(words)
		c.Prior = append(c.Prior, words[:min(len(words), q.Count-len(c.Prior))]...)
		return len(c.Prior) < q.Count
	})
	slices.Reverse(c.Prior)
	return err
}

func (p *OutputPage) anchor(c *OutputCursor, at int64) {
	c.AnchorAt = &at
	p.Before = append(p.Before, c.Prior...)
	c.Prior = nil
}

func (p OutputPage) read(reader *bufio.Reader, c *OutputCursor, q OutputQuery, parse func([]byte) HistoryRow, heard func([]byte) Line) (OutputPage, error) {
	for c.Collected < q.Count {
		raw, err := reader.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			p.Cursor = c
			break
		}
		if err != nil {
			return p, err
		}
		c.Offset += int64(len(raw))
		if c.AnchorAt == nil {
			row := heard(raw)
			if !row.Queued && slices.ContainsFunc(row.Heard, func(text string) bool { return strings.Contains(text, q.Mark) }) {
				at := q.At
				if !row.At.IsZero() {
					at = row.At.UnixMilli()
				}
				p.anchor(c, at)
				continue
			}
		}
		words := parse(raw).Outputs()
		if len(words) == 0 {
			continue
		}
		if c.AnchorAt == nil {
			c.Prior = append(c.Prior, words...)
			if extra := len(c.Prior) - q.Count; extra > 0 {
				c.Prior = slices.Delete(c.Prior, 0, extra)
			}
			continue
		}
		words = words[:min(len(words), q.Count-c.Collected)]
		p.After = append(p.After, words...)
		c.Collected += len(words)
	}
	p.AnchorAt = c.AnchorAt
	return p, nil
}
