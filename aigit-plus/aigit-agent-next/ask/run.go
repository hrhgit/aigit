package ask

import (
	"bytes"
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"strings"
	"sync"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// maxReply 再长的回答当作出错。
const maxReply = 1 << 20

// Asker 去问插件。
type Asker struct {
	Log *store.Log
	// Failed 在一个插件异常退出时调用，重试后好了也算。
	Failed func(e *event.Event, plugin, reason string)
}

// All 同时问要回答这条事件的插件，等它们都答完或到时限。已经答过的不再问。
func (a *Asker) All(ctx context.Context, r *Registry, e *event.Event) store.Result {
	answers := a.Log.Answers(e.Seq)
	answered := map[string]bool{}
	for _, old := range answers {
		answered[old.By] = true
	}
	var wait sync.WaitGroup
	var mu sync.Mutex
	for i := range r.Plugins {
		p := &r.Plugins[i]
		c, ok := p.picks(e, true)
		if !ok || answered[p.Name] {
			continue
		}
		wait.Go(func() {
			answer := a.one(ctx, r, p, e, c)
			mu.Lock()
			defer mu.Unlock()
			answers = append(answers, answer)
		})
	}
	wait.Wait()
	result := Merge(e, answers)
	if len(answers) > 0 {
		_ = a.Log.SaveResult(result)
	}
	return result
}

// Tell 把一条事件告诉只听的插件，不等它回答什么。
func (a *Asker) Tell(ctx context.Context, r *Registry, p *Plugin, e *event.Event) {
	if c, ok := p.picks(e, false); ok {
		a.one(ctx, r, p, e, c)
	}
}

func (a *Asker) one(ctx context.Context, r *Registry, p *Plugin, e *event.Event, c call) store.Answer {
	started := time.Now()
	ctx, cancel := context.WithTimeout(ctx, c.timeout)
	defer cancel()
	answer := store.Answer{Seq: e.Seq, By: p.Name}
	program := r.locate.Find(p.Name)
	if program == "" {
		answer.Error = "找不到程序 aigit-" + p.Name
	} else if input, err := e.With(c.want); err != nil {
		answer.Error = err.Error()
	} else {
		// 崩了再问一次，超时和格式不对不再问。
		for range 2 {
			var crashed bool
			answer.Reply, answer.Error, crashed = run(ctx, program, e, input, c.timeout)
			if !crashed {
				break
			}
			a.Failed(e, p.Name, answer.Error)
		}
	}
	answer.TookMS = time.Since(started).Milliseconds()
	if !errors.Is(ctx.Err(), context.Canceled) {
		_ = a.Log.SaveAnswer(answer)
	}
	return answer
}

// Program 找一个插件的程序，找不到是空的。
func (r *Registry) Program(name string) string { return r.locate.Find(name) }

// Question 单独问一个插件一件事，不记进回答里。没问成时 problem 说明原因。
func (r *Registry) Question(ctx context.Context, name string, e *event.Event, limit time.Duration) (reply store.Reply, problem string) {
	ctx, cancel := context.WithTimeout(ctx, limit)
	defer cancel()
	program := r.Program(name)
	if program == "" {
		return reply, "找不到程序 aigit-" + name
	}
	input, err := e.Encode()
	if err != nil {
		return reply, err.Error()
	}
	reply, problem, _ = run(ctx, program, e, input, limit)
	return reply, problem
}

func run(ctx context.Context, program string, e *event.Event, input []byte, limit time.Duration) (reply store.Reply, problem string, crashed bool) {
	cmd := kit.Command(e.Dir, program, "agent-event")
	var stdout, stderr bytes.Buffer
	cmd.Stdin, cmd.Stdout, cmd.Stderr = bytes.NewReader(input), &stdout, &stderr
	// 插件退出后，它留下的后台程序可能还拿着输出管道，不等它们。
	cmd.WaitDelay = 200 * time.Millisecond
	group, err := kit.StartGroup(cmd)
	if err != nil {
		return reply, err.Error(), true
	}
	defer group.Close()
	select {
	case <-group.Done():
	case <-ctx.Done():
		_ = group.Finish(0)
		return reply, fmt.Sprintf("超过 %s 没回答", limit), false
	}
	state, _ := group.Wait()
	if !state.Success() {
		return reply, strings.TrimSpace(kit.ExitStatus(state) + "\n" + tail(stderr.String(), 2000)), true
	}
	out := bytes.TrimSpace(stdout.Bytes())
	if len(out) == 0 {
		return reply, "", false
	}
	if len(out) > maxReply {
		return reply, "回答太长", false
	}
	if err := json.Unmarshal(out, &reply, json.RejectUnknownMembers(true)); err != nil {
		return store.Reply{}, fmt.Sprintf("回答读不出来：%v", err), false
	}
	return reply, "", false
}

func tail(text string, n int) string { return strings.ToValidUTF8(text[max(0, len(text)-n):], "") }
