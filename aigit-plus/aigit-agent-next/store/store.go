// Package store 存取一个仓库的事件，以及谁怎样回答了它们。只有服务一个进程写。
package store

import (
	"bufio"
	"bytes"
	"cmp"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	segmentSize = 4 << 20
	keepSize    = 64 << 20
	keepFor     = 7 * 24 * time.Hour
	keepRecent  = 1024     // 内存里至少留最近这么多条
	keepBig     = 16 << 20 // 大块内容只留在内存里，最多这么多
	reserve     = 1000     // 一次预留的编号数
)

// Reply 是一个回答。全空表示没意见。
type Reply struct {
	Text     string         `json:"text,omitzero"`
	Deny     string         `json:"deny,omitzero"`
	Rewrite  map[string]any `json:"rewrite,omitzero"`
	Continue string         `json:"continue,omitzero"`
	// 这两项只在送话之前问它时有用：照送，或者不送了和为什么。
	Keep bool   `json:"keep,omitzero"`
	Drop string `json:"drop,omitzero"`
	// OrDeny 是此刻改写不了时，改成拦下并说明该换成什么。
	OrDeny bool `json:"or_deny,omitzero"`
}

// Empty 表示没意见。
func (r Reply) Empty() bool {
	return r.Text == "" && r.Deny == "" && len(r.Rewrite) == 0 && r.Continue == ""
}

// Answer 是一家对一条事件的回答。
type Answer struct {
	Seq    uint64 `json:"seq"`
	By     string `json:"by"`
	Where  string `json:"where,omitzero" doc:"是哪个规则文件的第几行"`
	TookMS int64  `json:"took_ms"`
	Reply  Reply  `json:"reply"`
	Error  string `json:"error,omitzero" doc:"超时、出错或格式不对的原因，当作没意见"`
}

// Result 是合并后的结果。
type Result struct {
	Seq   uint64   `json:"seq"`
	Reply Reply    `json:"reply"`
	Notes []string `json:"notes,omitzero" doc:"合并时没采纳的和原因"`
}

// record 是文件里的一行：一条事件、一个回答或一次合并结果。
type record struct {
	Answer *Answer `json:"answer,omitzero"`
	Result *Result `json:"result,omitzero"`
}

// Log 是一个仓库的事件记录。
type Log struct {
	dir string

	mu       sync.Mutex
	file     *os.File
	size     int64
	next     uint64 // 下一个编号
	reserved uint64
	recent   []*event.Event // 按编号从小到大
	byID     map[string]*event.Event
	answers  map[uint64][]Answer
	big      int
	changed  chan struct{} // 有新事件时关掉换新的
}

// Open 打开记录。末尾没写完的一行丢掉。
func Open(dir string) (*Log, error) {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	l := &Log{dir: dir, byID: map[string]*event.Event{}, answers: map[uint64][]Answer{}, changed: make(chan struct{})}
	segments, err := l.segments()
	if err != nil {
		return nil, err
	}
	l.next = 1
	if data, err := os.ReadFile(l.seqPath()); err == nil {
		bound, err := strconv.ParseUint(strings.TrimSpace(string(data)), 10, 64)
		if err != nil {
			return nil, kit.Errorf("data", "%s 里不是编号", l.seqPath())
		}
		l.next = bound
	}
	for _, first := range segments[max(0, len(segments)-2):] {
		if err := l.load(l.segmentPath(first)); err != nil {
			return nil, err
		}
	}
	current := l.next
	if len(segments) > 0 {
		current = segments[len(segments)-1]
	}
	if err := l.use(l.segmentPath(current)); err != nil {
		return nil, err
	}
	return l, nil
}

func (l *Log) seqPath() string { return filepath.Join(l.dir, "next") }
func (l *Log) segmentPath(first uint64) string {
	return filepath.Join(l.dir, strconv.FormatUint(first, 10)+".jsonl")
}

// segments 给出各段的第一个编号，从旧到新。
func (l *Log) segments() ([]uint64, error) {
	entries, err := os.ReadDir(l.dir)
	if err != nil {
		return nil, err
	}
	var all []uint64
	for _, entry := range entries {
		if name, ok := strings.CutSuffix(entry.Name(), ".jsonl"); ok {
			if first, err := strconv.ParseUint(name, 10, 64); err == nil {
				all = append(all, first)
			}
		}
	}
	slices.Sort(all)
	return all, nil
}

func (l *Log) load(path string) error {
	return scan(path, func(e *event.Event, r record) bool {
		switch {
		case e != nil:
			l.next = max(l.next, e.Seq+1)
			l.remember(e)
		case r.Answer != nil:
			l.answers[r.Answer.Seq] = append(l.answers[r.Answer.Seq], *r.Answer)
		}
		return true
	})
}

// scan 逐行读一段，each 返回 false 时停下。没写完的最后一行不算。
func scan(path string, each func(*event.Event, record) bool) error {
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	lines := bufio.NewReaderSize(f, 64<<10)
	for {
		line, err := lines.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
		var e *event.Event
		var r record
		// 会话有标签时，tags 排在 v 前面。只有回答与合并结果用各自的外层字段包起来。
		if !bytes.HasPrefix(line, []byte(`{"answer":`)) && !bytes.HasPrefix(line, []byte(`{"result":`)) {
			e, err = event.Decode(line)
		} else if err = json.Unmarshal(line, &r); err != nil {
			err = kit.Errorf("data", "%v", err)
		}
		if err != nil {
			return kit.Errorf("data", "%s 里有一行读不出来：%v", path, err)
		}
		if !each(e, r) {
			return nil
		}
	}
}

func (l *Log) use(path string) error {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return err
	}
	size, err := wholeLines(f)
	if err == nil {
		err = f.Truncate(size)
	}
	if err != nil {
		_ = f.Close()
		return err
	}
	if l.file != nil {
		_ = l.file.Close()
	}
	l.file, l.size = f, size
	return nil
}

// wholeLines 给出最后一个换行之后的位置。
func wholeLines(f *os.File) (int64, error) {
	end, err := f.Seek(0, io.SeekEnd)
	if err != nil {
		return 0, err
	}
	chunk := make([]byte, 64<<10)
	for end > 0 {
		n := min(end, int64(len(chunk)))
		if _, err := f.ReadAt(chunk[:n], end-n); err != nil {
			return 0, err
		}
		if i := bytes.LastIndexByte(chunk[:n], '\n'); i >= 0 {
			return end - n + int64(i) + 1, nil
		}
		end -= n
	}
	return 0, nil
}

// Append 存下几条事件并给它们编号。同一个 id 已经存过的不再存，沿用原来的编号。
func (l *Log) Append(events ...*event.Event) error { return l.appendEvents(false, events...) }

// AppendDurable 定时记录推进前，事件也要落盘。
func (l *Log) AppendDurable(e *event.Event) error { return l.appendEvents(true, e) }

func (l *Log) appendEvents(sync bool, events ...*event.Event) error {
	l.mu.Lock()
	defer l.mu.Unlock()
	var lines []byte
	var fresh []*event.Event
	next := l.next
	for _, e := range events {
		if old := l.byID[e.ID]; old != nil {
			e.Seq = old.Seq
			continue
		}
		if next >= l.reserved {
			if err := l.reserveFrom(next); err != nil {
				return err
			}
		}
		e.Seq = next
		next++
		line, err := e.Encode()
		if err != nil {
			return err
		}
		lines = append(append(lines, line...), '\n')
		fresh = append(fresh, e)
	}
	if len(fresh) == 0 {
		return nil
	}
	if l.size >= segmentSize {
		if err := l.use(l.segmentPath(fresh[0].Seq)); err != nil {
			return err
		}
		l.prune()
	}
	if err := l.write(lines); err != nil {
		return err
	}
	if sync {
		if err := l.file.Sync(); err != nil {
			l.size -= int64(len(lines))
			_ = l.file.Truncate(l.size)
			return err
		}
	}
	l.next = next
	for _, e := range fresh {
		l.remember(e)
	}
	close(l.changed)
	l.changed = make(chan struct{})
	return nil
}

// reserveFrom 先把一段编号落盘再用。断电丢了事件，丢掉的编号也不会再发给别的事件。
func (l *Log) reserveFrom(next uint64) error {
	bound := next + reserve
	if err := kit.WriteFileAtomic(l.seqPath(), strconv.AppendUint(nil, bound, 10), true); err != nil {
		return err
	}
	l.reserved = bound
	return nil
}

// write 要么整段写进去，要么不留下半截。
func (l *Log) write(lines []byte) error {
	if _, err := l.file.WriteAt(lines, l.size); err != nil {
		_ = l.file.Truncate(l.size)
		return kit.Errorf("write", "事件写不进 %s：%v", l.dir, err)
	}
	l.size += int64(len(lines))
	return nil
}

func (l *Log) remember(e *event.Event) {
	l.recent = append(l.recent, e)
	l.byID[e.ID] = e
	l.big += bigSize(e)
	for i := 0; l.big > keepBig && i < len(l.recent); i++ {
		l.big -= bigSize(l.recent[i])
		// 换一份新的，别处可能正在读旧的。
		light := *l.recent[i]
		light.Big = event.Big{}
		l.recent[i] = &light
		l.byID[light.ID] = &light
	}
	if len(l.recent) >= 2*keepRecent {
		for _, old := range l.recent[:keepRecent] {
			l.big -= bigSize(old)
			delete(l.byID, old.ID)
			delete(l.answers, old.Seq)
		}
		l.recent = slices.Clone(l.recent[keepRecent:])
	}
}

func bigSize(e *event.Event) (n int) {
	for _, s := range []*string{e.Big.Input, e.Big.Output, e.Big.Prompt, e.Big.Reply} {
		if s != nil {
			n += len(*s)
		}
	}
	return n
}

// prune 删掉过期和超出总量的旧段。正在写的那段不删。
func (l *Log) prune() {
	segments, err := l.segments()
	if err != nil {
		return
	}
	total := l.size
	for i := len(segments) - 2; i >= 0; i-- {
		path := l.segmentPath(segments[i])
		info, err := os.Stat(path)
		if err != nil {
			continue
		}
		if total += info.Size(); total > keepSize || time.Since(info.ModTime()) > keepFor {
			_ = os.Remove(path)
		}
	}
}

// SaveAnswer 存下一家的回答。
func (l *Log) SaveAnswer(a Answer) error {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.answers[a.Seq] = append(l.answers[a.Seq], a)
	return l.writeRecord(record{Answer: &a})
}

// SaveResult 存下合并后的结果。
func (l *Log) SaveResult(r Result) error {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.writeRecord(record{Result: &r})
}

func (l *Log) writeRecord(r record) error {
	line, err := json.Marshal(r)
	if err != nil {
		return err
	}
	return l.write(append(line, '\n'))
}

// Answers 是这条事件已经收到的回答。
func (l *Log) Answers(seq uint64) []Answer {
	l.mu.Lock()
	defer l.mu.Unlock()
	return slices.Clone(l.answers[seq])
}

// Last 是最近一条的编号，没有时是 0。
func (l *Log) Last() uint64 {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.next - 1
}

// Visit 顺序读一遍需要的记录，避免分页时反复从段首扫描。
func (l *Log) Visit(after uint64, each func(*event.Event)) error {
	last := l.Last()
	if after >= last {
		return nil
	}
	return l.each(after+1, func(e *event.Event, _ record) bool {
		if e != nil && e.Seq > after && e.Seq <= last {
			each(e)
		}
		return e == nil || e.Seq < last
	})
}

// Since 给出编号大于 seq 的事件，最多 limit 条。changed 在又有新事件时关闭。
func (l *Log) Since(seq uint64, limit int) (events []*event.Event, changed <-chan struct{}, err error) {
	events, changed, ok := l.sinceRecent(seq, limit)
	if ok {
		return events, changed, nil
	}
	err = l.each(seq+1, func(e *event.Event, _ record) bool {
		if e != nil && e.Seq > seq {
			events = append(events, e)
		}
		return len(events) < limit
	})
	return events, changed, err
}

// sinceRecent 从内存里取。要的比内存里的还早时 ok 是 false。
func (l *Log) sinceRecent(seq uint64, limit int) (events []*event.Event, changed <-chan struct{}, ok bool) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if len(l.recent) > 0 && seq+1 < l.recent[0].Seq {
		return nil, l.changed, false
	}
	i, _ := slices.BinarySearchFunc(l.recent, seq+1, func(e *event.Event, want uint64) int {
		return cmp.Compare(e.Seq, want)
	})
	return slices.Clone(l.recent[i:min(len(l.recent), i+limit)]), l.changed, true
}

// Find 按 id 找最近的一条事件。
func (l *Log) Find(id string) *event.Event {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.byID[id]
}

// each 从含有 from 的那一段起往后读。
func (l *Log) each(from uint64, visit func(*event.Event, record) bool) error {
	segments, err := l.segments()
	if err != nil {
		return err
	}
	start := 0
	for i, first := range segments {
		if first <= from {
			start = i
		}
	}
	more := true
	for _, first := range segments[start:] {
		err := scan(l.segmentPath(first), func(e *event.Event, r record) bool {
			more = visit(e, r)
			return more
		})
		// 读的时候旧段可能正好过期删掉了。
		if err != nil && !os.IsNotExist(err) {
			return err
		}
		if !more {
			break
		}
	}
	return nil
}

// Why 是一条事件的来由：谁听到了，各自回了什么，怎样合并。
type Why struct {
	Event   *event.Event `json:"event"`
	Answers []Answer     `json:"answers"`
	Result  *Result      `json:"result"`
}

// Explain 找一条事件的来由。没有这个编号时是 nil。
func (l *Log) Explain(seq uint64) (*Why, error) {
	all, err := l.explain(seq, func(w *Why) bool { return w.Event.Seq == seq })
	if err != nil || len(all) == 0 {
		return nil, err
	}
	return all[0], nil
}

// Touched 是最近 n 条有人插手的事件。
func (l *Log) Touched(n int) ([]*Why, error) {
	all, err := l.explain(0, func(w *Why) bool { return len(w.Answers) > 0 })
	return all[max(0, len(all)-n):], err
}

func (l *Log) explain(from uint64, keep func(*Why) bool) ([]*Why, error) {
	byseq := map[uint64]*Why{}
	err := l.each(from, func(e *event.Event, r record) bool {
		switch {
		case e != nil:
			byseq[e.Seq] = &Why{Event: e, Answers: []Answer{}}
		case r.Answer != nil && byseq[r.Answer.Seq] != nil:
			byseq[r.Answer.Seq].Answers = append(byseq[r.Answer.Seq].Answers, *r.Answer)
		case r.Result != nil && byseq[r.Result.Seq] != nil:
			byseq[r.Result.Seq].Result = r.Result
		}
		return true
	})
	var all []*Why
	for _, w := range byseq {
		if keep(w) {
			all = append(all, w)
		}
	}
	slices.SortFunc(all, func(a, b *Why) int { return cmp.Compare(a.Event.Seq, b.Event.Seq) })
	return all, err
}

// Check 把一个仓库的记录全读一遍，读不了就报错。不改任何东西。
func Check(dir string) error {
	l := &Log{dir: dir}
	return l.each(0, func(*event.Event, record) bool { return true })
}

// Close 关掉文件。
func (l *Log) Close() {
	l.mu.Lock()
	defer l.mu.Unlock()
	_ = l.file.Close()
}
