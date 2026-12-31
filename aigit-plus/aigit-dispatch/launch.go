package main

import (
	"fmt"
	"os"
	"runtime"
	"strconv"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const (
	poll     = 200 * time.Millisecond
	grace    = 3 * time.Second
	stopWait = 8 * time.Second
)

func (d *dispatch) gone(id string) (bool, error) {
	start := time.Now()
	for {
		busy, err := d.running(id)
		if err != nil || !busy {
			return !busy, err
		}
		if time.Since(start) > stopWait {
			return false, nil
		}
		time.Sleep(poll)
	}
}

func (d *dispatch) stop(id string) error {
	if err := os.WriteFile(d.file(id, "stop"), nil, 0o666); err != nil {
		return err
	}
	if gone, err := d.gone(id); err != nil || gone {
		return err
	}
	// 派工进程可能先没了，留下的 agent 仍持有卡锁。
	if runtime.GOOS != "windows" {
		data, err := os.ReadFile(d.file(id, "group"))
		pid, started, _ := strings.Cut(string(data), " ")
		group, pidErr := strconv.Atoi(pid)
		at, timeErr := strconv.ParseInt(started, 10, 64)
		if err == nil && pidErr == nil && timeErr == nil {
			if err := kit.FinishOrphanGroup(group, at, grace); err != nil {
				return err
			}
			if gone, err := d.gone(id); err != nil || gone {
				return err
			}
		}
	}
	return kit.Errorf("still_running", "任务卡 %s 已经叫停，还没停下来，它做完手上这一步就停", id)
}

func (w *worker) checkStop() error {
	if exists(w.file(w.id, "stop")) {
		return kit.Errorf("stopped", "被叫停了")
	}
	return nil
}

func (w *worker) check(deadline *int64) error {
	if err := w.checkStop(); err != nil {
		return err
	}
	return checkDeadline(deadline)
}

func (w *worker) wait(p *kit.ProcessGroup, deadline *int64) (*os.ProcessState, error) {
	defer p.Close()
	path := w.file(w.id, "group")
	row := fmt.Sprintf("%d %d", p.PID(), time.Now().Unix())
	if err := os.WriteFile(path, []byte(row), 0o666); err != nil {
		return nil, err
	}
	for {
		select {
		case <-p.Done():
			status, err := p.Wait()
			if err != nil {
				return nil, err
			}
			return status, remove(path)
		default:
		}
		if stopped := w.check(deadline); stopped != nil {
			if err := p.Finish(grace); err != nil {
				return nil, err
			}
			if err := remove(path); err != nil {
				return nil, err
			}
			return nil, stopped
		}
		time.Sleep(poll)
	}
}

func (w *worker) launch(a *assignment, session, why string, verified *repair, log *os.File) (*os.ProcessState, error) {
	model, effort := a.Model, a.Effort
	var deadline *int64
	if verified != nil {
		deadline = verified.Deadline
		if model == nil {
			model = verified.Model
		}
		if effort == nil {
			effort = verified.Effort
		}
	}
	if err := checkDeadline(deadline); err != nil {
		return nil, err
	}
	args := []string{"start", a.To, "--unattended", "--prompt", a.prompt(session, why, verified)}
	if model != nil {
		args = append(args, "--model", *model)
	}
	if effort != nil {
		args = append(args, "--effort", *effort)
	}
	if a.Speed != nil {
		args = append(args, "--speed", *a.Speed)
	}
	if session != "" {
		args = append(args, "--resume", session)
	}
	cmd, err := w.agentCommand(w.dir, args...)
	if err != nil {
		return nil, err
	}
	cmd.Stdout, cmd.Stderr = log, log
	cmd.Env = append(cmd.Env, "AIGIT_CARD_ID="+a.ID, "AIGIT_CARD_EXECUTION="+a.Execution)
	w.lock.Inherit(cmd)
	p, err := kit.StartGroup(cmd)
	if err != nil {
		return nil, err
	}
	return w.wait(p, deadline)
}

func (c *card) launchError(code string) error {
	var reason string
	switch code {
	case "service_tier_not_allowed":
		reason = "宿主拒绝快速模式"
	case "fast_request_forbidden":
		reason = "快速请求被拒绝（HTTP 403，具体原因未知）"
	default:
		return kit.Errorf("launch_blocked", "宿主拒绝启动：%s", code)
	}
	if _, session, _ := strings.Cut(value(c.Agent), "/"); session != "" {
		return kit.Errorf("launch_blocked", "%s，请运行 aigit card continue %s --speed standard", reason, c.ID)
	}
	return kit.Errorf("launch_blocked", "%s。尚未取得会话号，任务已暂停", reason)
}
