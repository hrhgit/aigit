package ask

import (
	"bytes"
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	// idleLink 是闲多久就关掉，要用时再起。
	idleLink = 10 * time.Minute
	// 起来不到这么久就没了算起不来。连着几次就歇一阵，免得每次工具调用都陪着等。
	tooSoon   = 2 * time.Second
	maxFailed = 3
	failRest  = 10 * time.Second
	// 连着这么多次没有回音就当它卡死了，结束掉重起。
	maxSilent = 3
	goodbye   = 2 * time.Second
)

// Link 是一个一直开着的程序：要用时才起，没了下次再起，闲久了关掉。
type Link struct {
	// Command 是怎样起它。
	Command func() (*exec.Cmd, error)
	Hello   pipe.Hello
	// Ready 在刚起来、别的都还没说之前调用，可以先装载东西。
	Ready func(call func(pipe.Down) (pipe.Up, error)) error
	// Op 做它要的一个操作，各在自己的协程里。
	Op func(up pipe.Up) (any, error)
	// Note 收它随手说的：记着的值和日志。按先后来，不能久等。
	Note func(up pipe.Up)
	// Died 在它异常退出时调用。
	Died func(problem, detail string)

	mu     sync.Mutex
	now    *process
	failed int // 连着几次起不来
	rest   time.Time
	closed bool
}

// process 是起来的那一个。
type process struct {
	link  *Link
	group *kit.ProcessGroup
	began time.Time
	lines chan []byte
	errs  tailBuffer
	gone  chan struct{} // 它已经退出，写来的也都读完了
	ready chan struct{}
	bad   error // 没能准备好的原因，ready 关掉后才能看

	mu      sync.Mutex
	next    uint64
	waiting map[uint64]chan pipe.Up
	silent  int
	idle    *time.Timer
	fatal   *pipe.Up
	leaving bool // 是我们让它走的
}

// fate 是问一次的结局。
type fate int

const (
	answered fate = iota
	failed        // 问不成，再问也一样
	lost          // 问到一半它没了，可以再问一次
)

// call 问一次，等它回。problem 说明没问成的原因。
func (l *Link) call(ctx context.Context, d pipe.Down) (up pipe.Up, how fate, problem string) {
	p, err := l.get()
	if err != nil {
		return up, failed, kit.AsError(err).Message
	}
	select {
	case <-p.ready:
	case <-ctx.Done():
		return up, failed, "还没起来"
	}
	if p.bad != nil {
		return up, failed, kit.AsError(p.bad).Message
	}
	return p.call(ctx, d)
}

// Call 问一次，它中途没了就重起再问一次。是这一次害它退出的，回来的 Fatal 里写着原因。
func (l *Link) Call(ctx context.Context, d pipe.Down) (up pipe.Up, problem string) {
	up, how, problem := l.call(ctx, d)
	if how == lost {
		up, _, problem = l.call(ctx, d)
	}
	return up, problem
}

// Tell 告诉在跑的那个一句话，不用回。没在跑就不用说。
func (l *Link) Tell(d pipe.Down) {
	l.mu.Lock()
	p := l.now
	l.mu.Unlock()
	if p != nil {
		p.queue(context.Background(), d)
	}
}

func (l *Link) get() (*process, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.now != nil {
		select {
		case <-l.now.gone:
		default:
			return l.now, nil
		}
	}
	if l.closed {
		return nil, kit.Errorf("closing", "底座正在退出")
	}
	if time.Now().Before(l.rest) {
		return nil, kit.Errorf("resting", "刚才连着 %d 次一起来就退出，歇 %s 再试", maxFailed, failRest)
	}
	cmd, err := l.Command()
	if err != nil {
		return nil, err
	}
	p := &process{
		link: l, began: time.Now(), lines: make(chan []byte, 256),
		gone: make(chan struct{}), ready: make(chan struct{}), waiting: map[uint64]chan pipe.Up{},
	}
	in, err := cmd.StdinPipe()
	if err != nil {
		return nil, err
	}
	// 自己开管道，读完才算它没了。用 StdoutPipe 时进程一退出就关，最后几行会丢。
	out, outSide, err := os.Pipe()
	if err != nil {
		return nil, err
	}
	cmd.Stdout, cmd.Stderr = outSide, &p.errs
	cmd.WaitDelay = 200 * time.Millisecond
	p.group, err = kit.StartGroup(cmd)
	_ = outSide.Close()
	if err != nil {
		_ = out.Close()
		return nil, kit.Errorf("start", "起不来：%v", err)
	}
	go func() {
		<-p.group.Done()
		select {
		case <-p.gone:
		case <-time.After(200 * time.Millisecond):
			_ = out.Close() // 它留下的后台程序还拿着管道，不等它们
		}
	}()
	l.now = p
	p.idle = time.AfterFunc(idleLink, func() { p.leave() })
	go p.write(in)
	go p.read(out)
	hello := l.Hello
	hello.V = pipe.Version
	p.queue(context.Background(), pipe.Down{Hello: &hello})
	go func() {
		defer close(p.ready)
		if l.Ready != nil {
			p.bad = l.Ready(func(d pipe.Down) (pipe.Up, error) {
				ctx, cancel := context.WithTimeout(context.Background(), usual)
				defer cancel()
				up, how, problem := p.call(ctx, d)
				if how != answered {
					return up, kit.Errorf("link", "%s", problem)
				}
				return up, nil
			})
		}
	}()
	return p, nil
}

func (p *process) call(ctx context.Context, d pipe.Down) (up pipe.Up, how fate, problem string) {
	answer := make(chan pipe.Up, 1)
	p.mu.Lock()
	p.next++
	d.N = p.next
	p.waiting[d.N] = answer
	p.idle.Reset(idleLink)
	p.mu.Unlock()
	defer func() {
		p.mu.Lock()
		delete(p.waiting, d.N)
		p.mu.Unlock()
	}()
	if p.queue(ctx, d) {
		select {
		case up := <-answer:
			return up, answered, up.Error
		case <-ctx.Done():
		case <-p.gone:
		}
	}
	select {
	case up := <-answer: // 刚好一起到
		return up, answered, up.Error
	case <-p.gone:
		p.mu.Lock()
		defer p.mu.Unlock()
		if p.fatal != nil && p.fatal.N == d.N {
			return *p.fatal, failed, p.fatal.Fatal
		}
		return up, lost, "问到一半退出了"
	default:
	}
	if ctx.Err() == context.DeadlineExceeded {
		p.mu.Lock()
		p.silent++
		stuck := p.silent >= maxSilent
		p.mu.Unlock()
		if stuck {
			p.errs.note(fmt.Sprintf("连着 %d 次没有回音，当作卡死", maxSilent))
			_ = p.group.Finish(0)
		}
	}
	return up, failed, "没有回答"
}

// queue 排上要写的一行，写不进去时最多等到 ctx 结束。
func (p *process) queue(ctx context.Context, d pipe.Down) bool {
	line, err := pipe.Line(d)
	if err != nil {
		return false
	}
	select {
	case p.lines <- line:
		return true
	case <-p.gone:
	case <-ctx.Done():
	}
	return false
}

func (p *process) write(in io.WriteCloser) {
	defer func() { _ = in.Close() }()
	for {
		select {
		case line := <-p.lines:
			if line == nil {
				return
			}
			if _, err := in.Write(line); err != nil {
				return
			}
		case <-p.gone:
			return
		}
	}
}

func (p *process) read(out *os.File) {
	defer func() { _ = out.Close() }()
	err := pipe.Lines(out, func(line []byte) {
		var up pipe.Up
		if err := json.Unmarshal(line, &up, json.RejectUnknownMembers(true)); err != nil {
			// 不知道是回哪一条，正在等的都别再等。
			p.fail(fmt.Sprintf("它写来的一行读不出来：%v", err))
			return
		}
		p.take(up)
	})
	if err != nil && !errors.Is(err, os.ErrClosed) {
		p.errs.note(err.Error())
		_ = p.group.Finish(0)
	}
	state, _ := p.group.Wait()
	p.group.Close()
	p.ended(state.Success(), kit.ExitStatus(state))
}

func (p *process) take(up pipe.Up) {
	p.mu.Lock()
	p.silent = 0
	p.idle.Reset(idleLink)
	p.mu.Unlock()
	if up.Fatal != "" {
		p.mu.Lock()
		p.fatal = &up
		p.mu.Unlock()
		return
	}
	if up.Op != "" {
		go p.op(up)
		return
	}
	if (len(up.State) > 0 || up.Log != "") && p.link.Note != nil {
		p.link.Note(up) // 回答之前先存下，下一条才看得到
	}
	p.mu.Lock()
	answer := p.waiting[up.N]
	p.mu.Unlock()
	if answer != nil {
		select {
		case answer <- up:
		default: // 同一条回了两次，只算第一次
		}
	}
}

func (p *process) op(up pipe.Up) {
	data, err := p.link.Op(up)
	ok := err == nil
	d := pipe.Down{ID: up.ID, OK: &ok}
	if ok {
		d.Data, err = json.Marshal(data)
	}
	if err != nil {
		e := kit.AsError(err)
		ok, d.Data, d.Error, d.Message = false, nil, e.Code, e.Message
	}
	p.queue(context.Background(), d)
}

func (p *process) fail(problem string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	for _, answer := range p.waiting {
		select {
		case answer <- pipe.Up{Error: problem}:
		default:
		}
	}
}

// ended 在它退出以后收尾。
func (p *process) ended(clean bool, status string) {
	p.idle.Stop()
	p.mu.Lock()
	leaving, fatal := p.leaving || clean && len(p.waiting) == 0, p.fatal
	p.mu.Unlock()
	l := p.link
	l.mu.Lock()
	if leaving || time.Since(p.began) > tooSoon {
		l.failed = 0
	} else if l.failed++; l.failed >= maxFailed {
		l.failed, l.rest = 0, time.Now().Add(failRest)
	}
	l.mu.Unlock()
	if !leaving && l.Died != nil {
		problem := status
		if fatal != nil {
			problem = fatal.Fatal
		}
		l.Died(problem, p.errs.String())
	}
	close(p.gone)
}

// leave 请它退出：关掉标准输入，不走就结束掉。
func (p *process) leave() {
	p.mu.Lock()
	again := p.leaving
	p.leaving = true
	p.mu.Unlock()
	if again {
		return
	}
	select {
	case p.lines <- nil:
	case <-time.After(goodbye):
	case <-p.gone:
		return
	}
	select {
	case <-p.gone:
	case <-time.After(goodbye):
		_ = p.group.Finish(0)
	}
}

// Close 关掉它，以后也不再起。
func (l *Link) Close() {
	l.mu.Lock()
	l.closed = true
	p := l.now
	l.mu.Unlock()
	if p != nil {
		p.leave()
		<-p.gone
	}
}

// Restart 让下一次用时重新起。
func (l *Link) Restart() {
	l.mu.Lock()
	p := l.now
	l.now = nil
	l.mu.Unlock()
	if p != nil {
		go p.leave()
	}
}

// tailBuffer 留着标准错误的末尾。
type tailBuffer struct {
	mu  sync.Mutex
	buf bytes.Buffer
}

func (t *tailBuffer) Write(data []byte) (int, error) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.buf.Write(data)
	if over := t.buf.Len() - 4000; over > 0 {
		t.buf.Next(over)
	}
	return len(data), nil
}

func (t *tailBuffer) note(text string) { _, _ = t.Write([]byte("\n" + text)) }

func (t *tailBuffer) String() string {
	t.mu.Lock()
	defer t.mu.Unlock()
	return strings.TrimSpace(strings.ToValidUTF8(t.buf.String(), ""))
}
