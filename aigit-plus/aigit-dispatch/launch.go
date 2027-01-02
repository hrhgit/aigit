package main

import (
	"bytes"
	"encoding/json/v2"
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

func (w *worker) launch(a *assignment, session, why string, verified *guardReply, log *os.File) (int, error) {
	model, effort := a.Model, a.Effort
	if verified != nil {
		if model == nil {
			model = verified.Model
		}
		if effort == nil {
			effort = verified.Effort
		}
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

	env := map[string]string{"AIGIT_CARD_ID": a.ID, "AIGIT_CARD_EXECUTION": a.Execution}
	tags, err := json.Marshal(map[string]string{"execution": a.Execution})
	if err != nil {
		return -1, err
	}
	cmd, err := w.agentCommand(w.dir, env, append(args, "--log", log.Name(), "--lock", w.file(a.ID, "host-lock"), "--tags", string(tags), "--json")...)
	if err != nil {
		return -1, err
	}
	cmd.Stderr = log
	notify := func(id, code string) error {
		var sessionID, reason *string
		if id != "" {
			sessionID = &id
		}
		if code != "" {
			reason = &code
		}
		// 拿到会话号只能确认开了哪一轮。配置是否生效由宿主报告。
		fields := map[string]any{"protocol": 1, "host": a.To, "session": sessionID, "confirmed": false, "error": reason}
		if code == "service_tier_not_allowed" || code == "fast_request_forbidden" {
			fields["speed"] = "fast"
		}
		report, err := json.Marshal(fields)
		if err != nil {
			return err
		}
		send := kit.Command(w.dir, "", "card", "launched", "--json")
		send.Stdin = bytes.NewReader(report)
		send.Env = append(send.Env, "AIGIT_CARD_ID="+a.ID, "AIGIT_CARD_EXECUTION="+a.Execution)
		raw, err := send.Output()
		if err != nil {
			_, _ = log.Write(raw)
		}
		return err
	}
	raw, err := cmd.Output()
	if err != nil {
		var failure struct {
			Error string `json:"error"`
		}
		if kit.Decode(raw, &failure) == nil && (failure.Error == "service_tier_not_allowed" || failure.Error == "fast_request_forbidden") {
			return -1, notify(session, failure.Error)
		}
		if failure.Error != "start_failed" {
			_, _ = log.Write(raw)
		}
		return -1, nil
	}
	var started struct {
		Session string `json:"session"`
		Run     string `json:"run"`
		Log     string `json:"log"`
		PID     int    `json:"pid"`
	}
	if err = kit.Checked(raw, &started, "agent start"); err != nil {
		return -1, err
	}
	host, id, ok := strings.Cut(started.Session, "/")
	if !ok || host != a.To || id == "" {
		return -1, kit.Errorf("protocol", "启动返回的会话地址不符")
	}
	stop := func() error { return command(w.dir, &struct{}{}, "agent", "stop", started.Session, "--end") }
	group := w.file(a.ID, "group")
	if err := kit.WriteFileAtomic(group, []byte(strconv.Itoa(started.PID)+" "+strconv.FormatInt(time.Now().Unix(), 10)), true); err != nil {
		_ = stop()
		return -1, err
	}
	if err = notify(id, ""); err != nil {
		_ = stop()
		return -1, err
	}
	var answer struct {
		Exit int    `json:"exit"`
		Code string `json:"error_code"`
	}
	done := make(chan error, 1)
	go func() { done <- command(w.dir, &answer, "agent", "join", started.Session, "--run", started.Run) }()
	ticker := time.NewTicker(poll)
	defer ticker.Stop()
	for {
		select {
		case err := <-done:
			if err != nil {
				return -1, err
			}
			_ = os.Remove(group)
			if answer.Code != "" {
				return -1, notify(id, answer.Code)
			}
			return answer.Exit, nil
		case <-ticker.C:
			if stopped := w.checkStop(); stopped != nil {
				if err := stop(); err != nil {
					return -1, err
				}
				return -1, stopped
			}
		}
	}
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
