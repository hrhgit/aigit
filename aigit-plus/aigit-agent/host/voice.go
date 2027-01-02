package host

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"slices"
	"strings"
	"time"
)

// Address 是从外面找到一个会话要用的。适配器自己写自己读，底座只替它存着。
type Address map[string]string

// Target 是要往里送话的那个会话。
type Target struct {
	Session string // 宿主自己的会话号
	PID     int
	Dir     string
	Address Address
}

// Got 是宿主对一句话的反应。
type Got int

// 三种反应。分不清有没有收下就是 Silent，由底座去会话记录里查。
const (
	Silent  Got = iota // 送出去了，没有回音
	Took               // 收下了
	Refused            // 明确没收下
)

// Receipt 是从外面送一次话的结果。
type Receipt struct {
	Got Got
	Why string
}

// Refuse 说明为什么没收下。
func Refuse(why string) Receipt { return Receipt{Refused, why} }

// Waker 能叫醒闲着的会话，为这句话开一轮。会话其实在忙时要么拒绝，要么排到它闲下来。
type Waker interface {
	Wake(ctx context.Context, to Target, text string) Receipt
}

// Interrupter 能停下会话手上的一轮，换成新的话。
type Interrupter interface {
	Interrupt(ctx context.Context, to Target, text string) Receipt
}

// Trace 是在会话记录里找几句话的结果。
type Trace struct {
	Found []string
	// Settled 表示记录已经走到了必然会带上它们的地方，没找到的就是没送到。
	Settled bool
}

// Sent 是当时怎样送的。
type Sent struct {
	At time.Time
	// Outside 是从外面送的，宿主可能先收着，过一阵才写进记录。不是的就是随 hook 的回答送的。
	Outside bool
}

// Recorder 能读会话记录，核对话送到没有。marks 是每句话里的记号。
type Recorder interface {
	Trace(to Target, sent Sent, marks []string) (Trace, error)
}

// Abilities 是一家从外面能做的事。
func Abilities(h Host) []string {
	can := []string{}
	if _, ok := h.(Waker); ok {
		can = append(can, "wake")
	}
	if _, ok := h.(Interrupter); ok {
		can = append(can, "interrupt")
	}
	if _, ok := h.(Recorder); ok {
		can = append(can, "history")
	}
	if _, ok := h.(Controller); ok {
		can = append(can, "start", "resume", "stop", "identify", "models", "recent")
	}
	if _, ok := h.(OutputReader); ok {
		can = append(can, "output_window")
	}
	if _, ok := h.(Meter); ok {
		can = append(can, "quota")
	}
	if _, ok := h.(Diagnosis); ok {
		can = append(can, "stop_reason")
	}
	return can
}

// Line 是会话记录里的一行说明了什么。
type Line struct {
	At     time.Time // 没写时间是零值
	Heard  []string  // 送进会话的话，不含 agent 自己说的和工具的输出
	Queued bool      // 只进了宿主队列，还没进入模型的上下文
	// Asked 是这一行说明又要调用模型了，此前送进去的都已经在记录里。
	Asked bool
}

// Search 在一份一行一个 JSON 的会话记录里找记号，从末尾往回读到 since 之前为止。
func Search(path string, since time.Time, marks []string, read func(line []byte) Line) (Trace, error) {
	var t Trace
	// 记录的时间和这边的可能差一点，行也不严格按时间排，多往回看一段。
	stop := since.Add(-time.Minute)
	err := Backwards(path, func(raw []byte) bool {
		l := read(raw)
		for _, text := range l.Heard {
			for _, mark := range marks {
				if strings.Contains(text, mark) && !slices.Contains(t.Found, mark) {
					t.Found = append(t.Found, mark)
				}
			}
		}
		if l.Asked && l.At.After(since) {
			t.Settled = true
		}
		return len(t.Found) < len(marks) && (l.At.IsZero() || l.At.After(stop))
	})
	return t, err
}

// Backwards 从最后一行往前给，each 返回 false 时停下。没写完的最后一行不给。
func Backwards(path string, each func([]byte) bool) error {
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	return backwards(f, func(_ int64, line []byte) bool { return each(line) })
}

func backwards(f *os.File, each func(int64, []byte) bool) error {
	end, err := f.Seek(0, io.SeekEnd)
	if err != nil {
		return err
	}
	var tail []byte
	whole := false
	for end > 0 {
		chunk := make([]byte, min(end, 256<<10))
		end -= int64(len(chunk))
		if _, err := f.ReadAt(chunk, end); err != nil {
			return err
		}
		tail = append(chunk, tail...)
		for {
			i := bytes.LastIndexByte(tail, '\n')
			if i < 0 {
				break
			}
			line := tail[i+1:]
			tail = tail[:i]
			if whole && len(line) > 0 && !each(end+int64(i)+1, line) {
				return nil
			}
			whole = true
		}
	}
	if whole && len(tail) > 0 {
		each(0, tail)
	}
	return nil
}

// Texts 收集一段内容里的文字：可以就是一段文字，也可以是几块，每块的 text 里有字。
func Texts(content any) (all []string) {
	switch c := content.(type) {
	case string:
		return []string{c}
	case []any:
		for _, part := range c {
			switch p := part.(type) {
			case string:
				all = append(all, p)
			case map[string]any:
				if text, ok := p["text"].(string); ok {
					all = append(all, text)
				}
			}
		}
	}
	return all
}

// Clock 读 RFC 3339 的时间，读不出来是零值。
func Clock(text string) time.Time {
	at, _ := time.Parse(time.RFC3339Nano, text)
	return at
}

// ReadAnswer 读对方的一行 JSON。没读到、不完整或看不懂都不能说明它没收下。
func ReadAnswer(from io.Reader, into any) error {
	line, err := bufio.NewReader(io.LimitReader(from, 64<<10)).ReadBytes('\n')
	if err != nil {
		if errors.Is(err, io.EOF) {
			return io.ErrUnexpectedEOF
		}
		return err
	}
	return json.Unmarshal(line, into)
}

// Incoming 是这次 hook 里可能带着底座送去的话的那段文字。
func (r *Report) Incoming() string {
	if r.Heard != "" || r.Big.Prompt == nil {
		return r.Heard
	}
	return *r.Big.Prompt
}
