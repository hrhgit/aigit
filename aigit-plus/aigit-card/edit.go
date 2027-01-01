package main

import (
	"reflect"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type caller struct {
	execution *string
	dir       string
	agent     *string
	explicit  bool
}

func (cs *cards) references(p *plan) error {
	p.After = slices.Clone(p.After)
	for i, ref := range p.After {
		id, name := cutAfter(ref)
		prev, err := cs.find(id)
		if err != nil {
			return err
		}
		p.After[i] = prev.ID
		if name = strings.TrimSpace(name); name != "" {
			if err = cs.worker(prev).requirePart(prev.ID, name); err != nil {
				return err
			}
			p.After[i] += ":" + name
		}
	}
	if p.Follows != nil {
		prev, err := cs.find(*p.Follows)
		if err != nil {
			return err
		}
		p.Follows = ptr(prev.ID)
	}
	return nil
}

func (cs *cards) apply(c *card, op operation, by *caller) (string, error) {
	if c.State == closed {
		return "", kit.Errorf("closed", "任务卡已经结束，要接着改就发一张带 --follows 的新卡")
	}
	var note string
	switch op.Op {
	case "edit":
		return cs.edit(c, *op.Plan, by)
	case "done":
		if c.State != active {
			return "", kit.Errorf("queued", "只有正在做的任务卡可以写完成结果")
		}
		if c.To != nil && by != nil && (!by.explicit || by.execution != nil) {
			if err := c.expectExecutor(by.execution, by.dir, by.agent); err != nil {
				return "", err
			}
			c.Agent = first(c.Agent, by.agent)
		}
		if !equal(c.Result, op.Result) || !slices.Equal(c.Lessons, op.Lesson) || !slices.Equal(c.Left, op.Left) {
			c.recordResult(*op.Result, op.Lesson, op.Left)
			c.Revision++
		}
	case "drop":
		result := op.Result
		if op.ReplacedBy != nil {
			result = c.Result
		}
		if c.claiming() && !c.rejected() {
			c.recordReceipt(receipt{State: "dropped", Result: result})
		}
		if op.ReplacedBy == nil {
			c.finish(dropped, result, nil, nil)
		} else {
			c.finish(replaced, result, c.Lessons, c.Left)
			c.ReplacedBy = op.ReplacedBy
		}
	case "stop":
		if !c.stop(op.Blocked) {
			return "", nil
		}
	case "resume", "resume_configured":
		if !c.canResume() {
			return "", kit.Errorf("not_stopped", "这张卡没有暂停或定时等待")
		}
		c.ResumeOnly = c.Append != nil
		if op.Settings != nil {
			if by == nil {
				var err error
				note, err = op.Settings.prepare(c)
				if err != nil {
					return "", err
				}
			}
			op.Settings.apply(&c.plan)
			c.ResumeOnly = true
		}
		c.resume(op.Say)
	default:
		return "", kit.Errorf("usage", "未知操作 %s", op.Op)
	}
	if (op.Op == "stop" || op.Op == "drop") && by != nil && equal(c.By, by.agent) {
		c.ReportPending = false
	}
	return note, nil
}

func (cs *cards) canReassign(c *card) (bool, error) {
	launchFailed := c.State == paused && !value(c.Launch).Confirmed && (c.Reason == failed || value(c.Launch).Error != nil)
	if c.Handoff != nil || c.State != waiting && !launchFailed && !c.pausedAtCreation() {
		return false, nil
	}
	if c.Dir == "" {
		return true, nil
	}
	if !(c.State == waiting && c.To == nil || launchFailed) {
		return false, nil
	}
	running, err := cs.running(c)
	if err != nil {
		return false, err
	}
	return !running && len(c.actual)+len(c.pending)+len(c.landed)+len(c.ExecutionResults) == 0 && clean(c.Dir), nil
}

func (cs *cards) edit(c *card, p plan, by *caller) (string, error) {
	if c.Moving != nil {
		return "", kit.Errorf("changed", "任务卡正在交接，请等执行机确认")
	}
	if err := cs.references(&p); err != nil {
		return "", err
	}
	if c.Append != nil && p.assigns() {
		return "", kit.Errorf("usage", "追加卡沿用原会话，调整模型请在暂停后用 card continue")
	}
	content := p.Goal != nil || p.Plan != nil || p.DoneWhen != nil || len(p.Bounds)+len(p.Files)+len(p.Alters)+len(p.Tests)+len(p.Parts) > 0
	merged := c.plan
	merged.update(p)
	var note string
	if p.assigns() {
		ok, err := cs.canReassign(c)
		if err != nil {
			return "", err
		}
		if !ok {
			return "", kit.Errorf("started", "任务卡 %[1]s 已开工或已有改动，换机或换宿主请用 aigit card move %[1]s --on <机器> --to <宿主> --model <模型> --effort <强度>，续做时改模型请用 aigit card continue %[1]s --model <模型>", c.ID)
		}
		note, err = merged.vet(cs.work)
		if err != nil {
			return "", err
		}
		if err = cs.check(&merged); err != nil {
			return "", err
		}
		if c.To == nil {
			c.By = c.Agent
			c.ByDir = ptr(c.Dir)
			c.Published = ptr(now())
		}
		if c.Dir != "" || c.Wait != nil {
			c.Dir = ""
			c.Agent = nil
			c.Log = nil
			c.resume(nil)
		}
		if merged.On != nil {
			c.Generation++
			c.AssignedBy = nil
		}
	}
	if len(p.After) > 0 && c.State == active {
		if c.here() {
			if by == nil || by.execution == nil {
				return "", kit.Errorf("started", "请先用 aigit card stop %s 停下，再改前置任务", c.ID)
			}
			if err := c.expectExecutor(by.execution, by.dir, by.agent); err != nil {
				return "", err
			}
		}
		c.State = waiting
		c.Execution = nil
		c.Launch = nil
		c.Result = nil
		c.Left = nil
	}
	if content {
		c.Auto = false
	}
	if !reflect.DeepEqual(c.plan, merged) {
		if content && (by == nil || by.agent == nil || !equal(by.agent, c.Agent)) {
			c.EditPending = true
		}
		c.plan = merged
		c.Revision++
	}
	return note, nil
}
