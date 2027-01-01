package script

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"io"
	"os"
	"runtime/debug"
	"runtime/metrics"
	"strconv"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	// maxHeld 是规则一直占着不放的内存最多多少，超了就退出，由底座重起。
	maxHeld = 384 << 20
	// softLimit 是用到多少就多收垃圾。比上面大一截，不然快到上限时光顾着收垃圾，什么都算不动。
	softLimit = 640 << 20
)

// Host 是脚本进程：收底座的行，交给各个引擎。
type Host struct {
	out   io.Writer
	outMu sync.Mutex
	watch *watch

	engines map[string]*engine // 只有读行的那个协程碰

	mu    sync.Mutex
	next  uint64
	calls map[string]chan *pipe.Down
}

// Run 一直跑到底座关掉这一头。
func Run(in io.Reader, out io.Writer) error {
	h := &Host{out: out, engines: map[string]*engine{}, calls: map[string]chan *pipe.Down{}}
	h.watch = &watch{now: map[string]*spell{}, fatal: func(s *spell, why string) {
		h.send(pipe.Up{N: s.n, File: s.file, Fatal: why})
		_, _ = fmt.Fprintln(os.Stderr, why)
		os.Exit(3)
	}}
	debug.SetMemoryLimit(softLimit)
	go h.watch.loop()
	return pipe.Lines(in, func(line []byte) {
		d := &pipe.Down{}
		if err := json.Unmarshal(line, d); err != nil {
			_, _ = fmt.Fprintf(os.Stderr, "读不懂底座写来的一行：%v\n", err)
			return
		}
		h.take(d)
	})
}

func (h *Host) send(up pipe.Up) {
	line, err := pipe.Line(up)
	if err != nil {
		line, _ = pipe.Line(pipe.Up{N: up.N, File: up.File, Error: err.Error()})
	}
	h.outMu.Lock()
	defer h.outMu.Unlock()
	if _, err := h.out.Write(line); err != nil {
		os.Exit(0) // 底座没了
	}
}

func (h *Host) take(d *pipe.Down) {
	switch {
	case d.Hello != nil && d.Hello.V != pipe.Version:
		_, _ = fmt.Fprintf(os.Stderr, "底座说的是第 %d 版，这里只懂第 %d 版，两个程序要一起更新\n", d.Hello.V, pipe.Version)
		os.Exit(1)
	case d.OK != nil:
		h.mu.Lock()
		answer := h.calls[d.ID]
		delete(h.calls, d.ID)
		h.mu.Unlock()
		if answer != nil {
			answer <- d
		}
	case d.Flow != nil:
		go h.replay(*d)
	case d.Load != nil:
		h.load(d.N, d.Load)
	case d.Drop != "":
		if e := h.engines[d.Drop]; e != nil {
			delete(h.engines, d.Drop)
			e.retire()
		}
	case d.Rule != nil:
		e := h.engines[d.Rule.File]
		if e == nil {
			h.send(pipe.Up{N: d.N, Error: "没有装载 " + d.Rule.File})
			return
		}
		if e.load.Dry && d.Rule.At >= 0 && d.Rule.At < len(e.loaded.Rules) && e.loaded.Rules[d.Rule.At].Flow != "" {
			// 试跑也单独装载，f 的动作交给试跑记录，脚本拿不到普通规则的函数。
			e = newEngine(h, e.load)
			e.flowOp = e.op
			if err := e.start(d.N); err != nil {
				h.send(pipe.Up{N: d.N, Error: err.Error()})
				return
			}
			e.retired = true
			go e.loop()
		}
		e.mu.Lock()
		e.running++
		e.mu.Unlock()
		e.do(func() { e.fire(d.N, d.Rule.At, d.Event) })
	}
}

// load 装一个规则文件。装不上时原来的那个接着用。
func (h *Host) load(n uint64, load *pipe.Load) {
	e := newEngine(h, load)
	done := make(chan error, 1)
	go e.loop()
	e.do(func() { done <- e.start(n) })
	// 读行的协程等在这里，所以装载时不能向底座要东西，见 promise。
	if err := <-done; err != nil {
		e.retire()
		h.send(pipe.Up{N: n, File: load.File, Loaded: &pipe.Loaded{Rules: []pipe.Listen{}, Used: e.loaded.Used, Error: err.Error()}})
		return
	}
	if old := h.engines[load.File]; old != nil {
		old.retire()
	}
	h.engines[load.File] = e
	h.send(pipe.Up{N: n, File: load.File, Loaded: &e.loaded})
}

// call 让底座做一件事，等它的结果。
func (h *Host) call(up pipe.Up) (jsontext.Value, *kit.Error) {
	answer := make(chan *pipe.Down, 1)
	h.mu.Lock()
	h.next++
	up.ID = strconv.FormatUint(h.next, 10)
	h.calls[up.ID] = answer
	h.mu.Unlock()
	h.send(up)
	d := <-answer
	if !*d.OK {
		return nil, &kit.Error{Code: d.Error, Message: d.Message}
	}
	return d.Data, nil
}

// watch 盯着正在算的引擎：太久了先打断，打断不了的和吃光内存的只能整个退出。
type watch struct {
	mu    sync.Mutex
	now   map[string]*spell
	wake  chan struct{}
	fatal func(s *spell, why string)
}

// spell 是一口气算的一段。
type spell struct {
	file  string
	n     uint64
	began time.Time
	stop  func()
	cut   bool
}

// enter 开始算一段，给出算完时要调的。
func (w *watch) enter(file string, n uint64, stop func()) (leave func()) {
	s := &spell{file: file, n: n, began: time.Now(), stop: stop}
	w.mu.Lock()
	defer w.mu.Unlock()
	key := strconv.FormatUint(n, 10) + " " + file
	w.now[key] = s
	if w.wake != nil {
		close(w.wake)
		w.wake = nil
	}
	return func() {
		w.mu.Lock()
		defer w.mu.Unlock()
		delete(w.now, key)
	}
}

func (w *watch) loop() {
	sample := []metrics.Sample{{Name: "/gc/heap/live:bytes"}}
	for {
		w.mu.Lock()
		if len(w.now) == 0 {
			// 没有在算的就睡着，不白白醒来。
			wake := make(chan struct{})
			w.wake = wake
			w.mu.Unlock()
			<-wake
			time.Sleep(10 * time.Millisecond)
			continue
		}
		var oldest *spell
		for _, s := range w.now {
			if oldest == nil || s.began.Before(oldest.began) {
				oldest = s
			}
			if !s.cut && time.Since(s.began) > slice {
				s.cut = true
				s.stop()
			}
		}
		stuck := time.Since(oldest.began) > 2*slice
		w.mu.Unlock()
		metrics.Read(sample)
		if used := sample[0].Value.Uint64(); used > maxHeld {
			w.fatal(oldest, fmt.Sprintf("全部规则一共占着 %d MB 内存，超过 %d MB", used>>20, maxHeld>>20))
		}
		if stuck {
			w.fatal(oldest, fmt.Sprintf("一口气算了超过 %s，打断不了，多半是正则表达式回溯太多", slice))
		}
		time.Sleep(10 * time.Millisecond)
	}
}
