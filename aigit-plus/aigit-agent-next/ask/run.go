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
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/store"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// maxReply 再长的回答当作出错。
const maxReply = 1 << 20

// Program 是插件找自己的底座用的环境变量，里面是主程序的路径。
const Program = "AIGIT_AGENT_PROGRAM"

// Asker 去问各家。
type Asker struct {
	Log *store.Log
	// Link 给出一直开着的那个程序，每次一启的是 nil。
	Link func(p *Plugin) *Link
	// Failed 在一个每次一启的插件异常退出时调用，重试后好了也算。
	Failed func(e *event.Event, plugin, reason string)
	// Done 在问完一次后调用。
	Done func(p *Plugin, e *event.Event, a store.Answer)
}

// All 同时问要回答这条事件的各家，等它们都答完或到时限。已经答过的不再问。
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

// Tell 把一条事件告诉只听的一家，不等它回答什么。
func (a *Asker) Tell(ctx context.Context, r *Registry, p *Plugin, e *event.Event) {
	if c, ok := p.picks(e, false); ok {
		a.one(ctx, r, p, e, c)
	}
}

func (a *Asker) one(ctx context.Context, r *Registry, p *Plugin, e *event.Event, c call) store.Answer {
	started := time.Now()
	ctx, cancel := context.WithTimeout(ctx, c.timeout)
	defer cancel()
	answer := store.Answer{Seq: e.Seq, By: p.Name, Where: p.Where}
	answer.Reply, answer.Error = a.put(ctx, r, p, e, c)
	answer.TookMS = time.Since(started).Milliseconds()
	if !errors.Is(ctx.Err(), context.Canceled) {
		_ = a.Log.SaveAnswer(answer)
		if a.Done != nil {
			a.Done(p, e, answer)
		}
	}
	return answer
}

// put 把事件交给它，拿回答。崩了再问一次，超时和格式不对不再问。
func (a *Asker) put(ctx context.Context, r *Registry, p *Plugin, e *event.Event, c call) (reply store.Reply, problem string) {
	input, err := e.With(c.want)
	if err != nil {
		return reply, err.Error()
	}
	if link := a.Link(p); link != nil {
		d := pipe.Down{Event: input, Answer: c.answer, Rule: p.Rule}
		up, how, problem := link.call(ctx, d)
		if how == lost {
			up, how, problem = link.call(ctx, d)
		}
		if how != answered && ctx.Err() == context.DeadlineExceeded {
			problem = fmt.Sprintf("超过 %s 没回答", c.timeout)
		}
		if problem != "" {
			return reply, problem
		}
		return read(up.Reply, p, c.answer)
	}
	program := r.Program(p.Name)
	if program == "" {
		return reply, "找不到程序 aigit-" + p.Name
	}
	for range 2 {
		var crashed bool
		reply, problem, crashed = run(ctx, program, e, input, c.timeout)
		if !crashed {
			break
		}
		a.Failed(e, p.Name, problem)
	}
	return reply, problem
}

// read 读一条回答。规则常写成一行箭头函数，没人等的时候返回了什么都不要紧，除非它真想回答。
func read(data []byte, p *Plugin, waits bool) (reply store.Reply, problem string) {
	if len(data) == 0 {
		return reply, ""
	}
	err := json.Unmarshal(data, &reply, json.RejectUnknownMembers(true))
	switch {
	case !waits && p.Rule != nil && err == nil && !reply.Empty():
		return store.Reply{}, "它返回了回答，可是没写 { answer: true }，或此刻接不住，没有起作用"
	case !waits && p.Rule != nil:
		return store.Reply{}, ""
	case err != nil:
		return store.Reply{}, fmt.Sprintf("回答读不出来：%v", err)
	}
	return reply, ""
}

// Program 找一个插件的程序，找不到是空的。
func (r *Registry) Program(name string) string { return r.locate.Find(name) }

// CanAsk 看送话之前问不问得到这一家。
func (r *Registry) CanAsk(from string) bool {
	return len(r.checkers(from)) > 0 || r.Program(from) != ""
}

// checkers 是一个规则文件里等着被问的几条，或一直开着的那个插件。
func (r *Registry) checkers(from string) (all []*Plugin) {
	probe := &event.Event{Type: event.MessageCheck, Can: []string{event.CanKeep}}
	for i := range r.Plugins {
		p := &r.Plugins[i]
		if p.Group != from {
			continue
		}
		if _, ok := p.picks(probe, true); ok && p.Rule != nil || p.Serve {
			all = append(all, p)
		}
	}
	return all
}

// Question 单独问说话的那一家一件事，不记进回答里。没问成时 problem 说明原因。
func (a *Asker) Question(ctx context.Context, r *Registry, from string, e *event.Event, limit time.Duration) (reply store.Reply, problem string) {
	ctx, cancel := context.WithTimeout(ctx, limit)
	defer cancel()
	c := call{timeout: limit, answer: true}
	for _, p := range r.checkers(from) {
		if reply, problem = a.put(ctx, r, p, e, c); problem != "" || !reply.Empty() || reply.Keep || reply.Drop != "" {
			return reply, problem
		}
	}
	if len(r.checkers(from)) > 0 {
		return reply, ""
	}
	return a.put(ctx, r, &Plugin{Name: from, Group: from}, e, c)
}

func run(ctx context.Context, program string, e *event.Event, input []byte, limit time.Duration) (reply store.Reply, problem string, crashed bool) {
	cmd := kit.Command(e.Dir, program, "agent-event")
	cmd.Env = append(cmd.Environ(), Program+"="+Self())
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

// Self 是主程序自己的路径，插件用它来说话。
var Self = sync.OnceValue(func() string {
	path, _ := kit.InvokedExe()
	return path
})

func tail(text string, n int) string { return strings.ToValidUTF8(text[max(0, len(text)-n):], "") }
