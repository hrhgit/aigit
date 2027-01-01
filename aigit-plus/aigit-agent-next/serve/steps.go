package serve

import (
	"bytes"
	"context"
	"encoding/json/v2"
	"fmt"
	"slices"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/command"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/pipe"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/wire"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (f *flow) resolved(i int) bool {
	return slices.ContainsFunc(f.Replay.Results, func(o pipe.Outcome) bool { return o.Index == i })
}

func (s *Service) checkpoint(ctx context.Context, f flow) error {
	b := &s.jobs
	b.mu.Lock()
	defer b.mu.Unlock()
	if ctx.Err() != nil {
		return ctx.Err()
	}
	return b.save(f)
}

// drive 每次只把已经存好的结果交给脚本。脚本进程退出重算时也只会给出待做清单。
func (s *Service) drive(ctx context.Context, r *repo, f *flow) (string, string) {
	completed := make(chan pipe.Outcome)
	started := map[int]bool{}
	for ctx.Err() == nil {
		up, problem := s.scripts.link.Call(ctx, pipe.Down{Flow: &f.Replay, Event: f.Event})
		if problem != "" {
			return "failed", problem
		}
		if len(up.Steps) < len(f.Steps) {
			return "unsure", "重跑时步骤变少了"
		}
		for i, saved := range f.Steps {
			next := up.Steps[i]
			if saved.Op != next.Op || !bytes.Equal(saved.Args, next.Args) {
				return "unsure", fmt.Sprintf("第 %d 步和存下来的操作不同", i+1)
			}
		}
		if len(up.Steps) > len(f.Steps) {
			since, at := r.log.Last(), time.Now().UnixMilli()
			for _, a := range up.Steps[len(f.Steps):] {
				f.Steps = append(f.Steps, step{Action: a, Since: since, At: at})
			}
			if err := s.checkpoint(ctx, *f); err != nil {
				return "failed", err.Error()
			}
		}
		for i, item := range f.Steps {
			if up.Finished && item.Op == "wait" {
				delete(started, i)
				continue
			}
			if started[i] || f.resolved(i) {
				continue
			}
			started[i] = true
			id := fmt.Sprintf("%s/%d", f.ID, i)
			point := fmt.Sprintf("flow.%d.%s.", i+1, item.Op)
			cwd, who := f.Place.Dir, f.Replay.Source.Name
			go s.guard("flow.step", func() {
				die(point + "before")
				data, err := s.perform(ctx, r, item, id, cwd, who)
				die(point + "called")
				reply := answer(data, err)
				result := pipe.Outcome{Index: i, At: time.Now().UnixMilli(), Data: reply.Data, Code: reply.Error, Message: reply.Message}
				select {
				case completed <- result:
				case <-ctx.Done():
				}
			})
		}
		if up.Finished && len(started) == 0 {
			return "done", ""
		}
		if len(started) == 0 {
			return "failed", "流程在等一个没有对应动作的 Promise"
		}
		select {
		case <-ctx.Done():
			return "", ""
		case result := <-completed:
			delete(started, result.Index)
			if result.Code == "pending" || result.Code == "unsure" {
				return "unsure", fmt.Sprintf("第 %d 步：%s", result.Index+1, result.Message)
			}
			f.Replay.Results = append(f.Replay.Results, result)
			if err := s.checkpoint(ctx, *f); err != nil {
				return "unsure", err.Error()
			}
			die(fmt.Sprintf("flow.%d.%s.saved", result.Index+1, f.Steps[result.Index].Op))
		}
	}
	return "", ""
}

// start 和 say 的编号在动作前就存下。即使宿主先结束、脚本后开始等，仍能从同一个编号往后查。
func (s *Service) perform(ctx context.Context, r *repo, item step, id, cwd, who string) (any, error) {
	if ctx.Err() != nil {
		return nil, ctx.Err()
	}
	if item.Op == "wait" {
		return r.wait(ctx, item.Args, item.Since, time.UnixMilli(item.At))
	}
	c := &Call{flowCtx: ctx, s: s, who: who, req: &wire.Request{V: wire.Version, Op: item.Op, ID: id, Cwd: cwd, Args: item.Args}}
	if err := kit.Decode(item.Args, &c.Args); err != nil {
		return nil, err
	}
	if item.Op == "run" {
		return once(func(*Call) (any, error) { return command.Run(cwd, string(item.Args)) })(c)
	}
	op := Find(item.Op)
	if op == nil || !op.Inside {
		return nil, kit.Errorf("unknown_op", "没有操作 %s", item.Op)
	}
	if op.Local != nil {
		return op.Local(s.home, cwd, c.Args)
	}
	run := op.Run
	switch item.Op {
	case "start", "stop", "say", "tag", "emit":
		delete(c.Args, "id")
		raw, err := json.Marshal(c.Args)
		if err != nil {
			return nil, err
		}
		c.req.Args = raw
	case "recall", "rules":
		run = once(run)
	}
	result, err := run(c)
	if err != nil {
		return nil, err
	}
	if item.Op == "start" || item.Op == "say" {
		out := result.(map[string]any)
		out["seq"] = item.Since
		if item.Op == "say" {
			out["session"] = c.Args["to"]
		}
	}
	return result, nil
}
