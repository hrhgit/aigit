package main

import (
	"fmt"
	"strconv"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type worker struct {
	*dispatch
	id         string
	lock       *kit.FileLock
	quota      *quotaWait
	dir        string
	guardKey   string
	revision   string
	resumeOnly bool
}

// 收场时仍占着卡锁。有人同时叫继续时，自己重读并接着做。
func (w *worker) run(b *batch, c *card) error {
	for c.Wanted {
		w.revision, w.resumeOnly = c.Revision, c.ResumeOnly
		w.guardKey = ""
		if name, key, ok := strings.Cut(value(c.Message), ":"); ok && name != "" && key != "" && !strings.ContainsAny(name, " .\n\t/") {
			protocol, err := w.git.Config("aigit-dispatch.guard." + name)
			if err != nil {
				return err
			}
			if protocol != nil {
				if *protocol != "v1" {
					return kit.Errorf("protocol", "不支持 %s 的 guard 版本 %s", name, *protocol)
				}
				w.guardKey = value(c.Message)
			}
		}
		err := w.work(b, c)
		if err != nil {
			switch kit.AsError(err).Code {
			case "busy", "stopped", "handoff_waiting", "quota_wait":
				return nil
			case "changed", "rescheduled":
			default:
				err = w.end(kit.SystemError(err))
			}
		} else {
			err = w.end(nil)
		}
		if err != nil && !kit.IsCode(err, "changed") && !kit.IsCode(err, "rescheduled") {
			return err
		}
		b, err = w.read(w.id)
		if err != nil {
			return err
		}
		c, err = b.lookup(w.id)
		if err != nil {
			return err
		}
	}
	return nil
}

func (w *worker) end(problem error) error {
	args := []string{"card", "end", w.id, "--json", "--expect", w.revision}
	if problem != nil {
		e := kit.AsError(problem)
		if err := w.writeLog(w.id, e.Message); err != nil {
			return err
		}
		kit.Log(kit.LevelWarn, e.Code, fmt.Sprintf("任务卡 %s：%s", w.id, e.Message))
		flag := "--error"
		switch e.Code {
		case "repair_abandoned":
			flag = "--dropped"
		case "no_result", "launch_blocked":
			flag = "--blocked"
		}
		args = append(args, flag, e.Message)
	}
	if err := command(w.cwd, nil, args...); err != nil {
		return err
	}
	return remove(w.file(w.id, "quota"))
}

func (w *worker) work(b *batch, c *card) error {
	if c.AppendError != nil {
		return kit.Errorf("launch_blocked", "%s", c.AppendError.Message)
	}
	if w.guardKey != "" {
		r, err := w.startGuard(w.guardKey)
		if err != nil || r == nil {
			return err
		}
	}
	var s *slot
	var err error
	if c.State == "active" || c.Dir != "" {
		s, err = w.hold(c.Dir)
	} else {
		s, err = w.take(b)
	}
	if err != nil {
		return err
	}
	defer s.lock.Unlock()
	w.dir = s.dir
	why := ""
	if c.State == "active" {
		why, err = w.resumeReason(c)
		if err != nil || why == "" {
			return err
		}
	} else {
		if c.Append != nil {
			if b.claimed(w.dir) {
				return kit.Errorf("busy", "原目录正在执行另一张任务卡")
			}
			reason, err := unlanded(w.dir)
			if err != nil {
				return err
			}
			if reason != "" {
				return kit.Errorf("launch_blocked", "%s", reason)
			}
		}
		if c.quotaWait() {
			why = "上一轮额度用完了，现在接着做"
		}
	}
	return w.attempts(c, s.syncDir, why)
}

func (w *worker) resumeReason(c *card) (string, error) {
	if !c.hasResult() {
		if c.Order == nil {
			return "上一轮没做完就断了，可能是电脑重启或程序被关掉", nil
		}
		if c.Order.Say == nil {
			return "上一轮停下了，现在继续", nil
		}
		return "上一轮停下了，现在继续。发卡的补充：" + *c.Order.Say, nil
	}
	if w.guardKey != "" {
		if done, err := w.finishGuard(); err != nil || done {
			return "", err
		}
	}
	return unlanded(w.dir)
}

func (w *worker) claim(newDir, syncDir, fresh bool) (*assignment, error) {
	if err := w.checkStop(); err != nil {
		return nil, err
	}
	args := []string{"card", "start", w.id, "--dir", w.dir, "--log", w.file(w.id, "log"), "--expect", w.revision}
	if fresh {
		args = append(args, "--fresh-session")
	}
	if newDir && syncDir {
		args = append(args, "--sync-dir")
	}
	var result struct {
		Card assignment `json:"card"`
	}
	if err := command(w.cwd, &result, args...); err != nil {
		return nil, err
	}
	w.revision, w.resumeOnly = result.Card.Revision, result.Card.ResumeOnly
	return &result.Card, nil
}

// 每次启动前重新核对修复和会话。新卡不能接着空闲目录里的上一张卡做。
func (w *worker) attempts(c *card, syncDir bool, why string) error {
	retry, err := w.git.Config("aigit-dispatch.retry")
	if err != nil {
		return err
	}
	pauses := "10,60,300"
	if retry != nil {
		pauses = *retry
	}
	delays := strings.Split(pauses, ",")
	newDir, fresh := c.Dir == "", false
	for {
		var verified *guardReply
		if w.guardKey != "" {
			verified, err = w.startGuard(w.guardKey)
			if err != nil || verified == nil {
				return err
			}
		}
		var session string
		if !fresh && !newDir {
			session, err = w.session()
			if err != nil {
				return err
			}
		}
		if w.resumeOnly && session == "" {
			return kit.Errorf("launch_blocked", "找不到原会话，无法按新配置续做")
		}
		a, err := w.claim(newDir, syncDir, session == "")
		if err != nil {
			return err
		}
		newDir = false
		if verified != nil {
			err = w.mark(w.dir, w.guardKey)
		} else if c.Dir == "" {
			err = remove(w.marker(w.dir))
		}
		if err != nil {
			return err
		}
		out, err := w.execute(a, session, why, verified)
		if err != nil {
			return err
		}
		if !out.status.Success() {
			model := c.Model
			if model == nil && verified != nil {
				model = verified.Model
			}
			wait, err := w.quota.interrupted(w.dispatch, out.current, out.turn, model)
			if err != nil {
				return err
			}
			if wait {
				return kit.Errorf("quota_wait", "等待额度恢复")
			}
			// 恢复原会话失败，且没有新请求、没有改动的修复卡可以另开会话。
			if verified != nil && !a.ResumeOnly && !fresh && c.Agent != nil && session != "" && out.turn == nil {
				reason, err := unlanded(w.dir)
				if err != nil {
					return err
				}
				if reason == "" {
					fresh, why = true, ""
					continue
				}
			}
		}
		why, err = w.retryReason(c, out)
		if err != nil || why == "" {
			return err
		}
		known := out.status.Success() || session != "" || out.turn != nil
		if !known || w.quota.Retries >= uint64(len(delays)) {
			return kit.Errorf("agent", "%s。完整输出在 %s", why, w.file(w.id, "log"))
		}
		delay := delays[w.quota.Retries]
		w.quota.Retries++
		if err := w.writeLog(w.id, why+"，接着做"); err != nil {
			return err
		}
		if !out.status.Success() {
			if err := w.pause(delay); err != nil {
				return err
			}
		}
		fresh = false
	}
}

func (w *worker) retryReason(c *card, out *outcome) (string, error) {
	log := w.file(w.id, "log")
	if !out.status.Success() {
		return fmt.Sprintf("%s %s：%s", *c.To, kit.ExitStatus(out.status), out.lastSaid(log)), nil
	}
	if w.guardKey != "" {
		if done, err := w.finishGuard(); err != nil || done {
			return "", err
		}
	} else if !out.current.hasResult() {
		return "", kit.Errorf("no_result", "agent 正常退出但没有写结果：%s", out.lastSaid(log))
	}
	reason, err := unlanded(w.dir)
	if err != nil || reason != "" || w.guardKey == "" {
		return reason, err
	}
	r, err := w.startGuard(w.guardKey)
	if err != nil {
		return "", err
	}
	if r != nil {
		return "", kit.Errorf("repair_unfinished", "复验发现主干仍有原来的失败")
	}
	return "", remove(w.marker(w.dir))
}

func (w *worker) pause(delay string) error {
	seconds, err := strconv.ParseUint(strings.TrimSpace(delay), 10, 64)
	if err != nil {
		return kit.Errorf("config", "aigit-dispatch.retry 要是逗号隔开的秒数")
	}
	var reply struct {
		Card struct {
			Revision   string `json:"dispatch_revision"`
			ResumeOnly bool   `json:"resume_only" kit:"optional"`
		} `json:"card"`
	}
	if err := command(w.cwd, &reply, "card", "retry", w.id, "--expect", w.revision); err != nil {
		return err
	}
	w.revision, w.resumeOnly = reply.Card.Revision, reply.Card.ResumeOnly
	for start := time.Now(); uint64(time.Since(start)/time.Second) < seconds; {
		if err := w.checkStop(); err != nil {
			return err
		}
		time.Sleep(poll)
	}
	current, err := w.show(w.id)
	if err != nil {
		return err
	}
	if !current.Wanted || current.Revision != w.revision {
		return kit.Errorf("rescheduled", "等待期间任务卡已经重新安排")
	}
	return nil
}
