package main

import (
	"os"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type launchReport struct {
	Protocol  uint32  `json:"protocol"`
	Host      string  `json:"host"`
	Session   *string `json:"session"`
	Confirmed bool    `json:"confirmed"`
	Error     *string `json:"error"`
	settings
}

func (c *card) recordLaunch(report launchReport, execution, work string) error {
	if !equal(c.To, &report.Host) {
		return kit.Errorf("changed", "宿主与本轮派工不符")
	}
	var agent *string
	if report.Session != nil {
		agent = kit.HostAgent(report.Host, *report.Session)
		if agent == nil {
			return kit.Errorf("session", "会话号无效")
		}
	}
	if err := c.expectExecutor(&execution, work, agent); err != nil {
		return err
	}
	if report.Confirmed && (agent == nil || report.Error != nil) {
		return kit.Errorf("protocol", "确认启动需要会话号，且不能同时报告失败")
	}
	c.Agent = first(c.Agent, agent)
	if prev := c.Launch; prev != nil && prev.Execution == execution && (prev.Confirmed || prev.Error != nil) && !report.Confirmed && (report.Error == nil || prev.Error != nil) {
		return nil
	}
	e := &evidence{Execution: execution, Error: report.Error, Model: report.Model, Effort: report.Effort, Speed: report.Speed}
	incomplete, mismatch := false, false
	for _, pair := range [][2]*string{{c.Model, e.Model}, {c.Effort, e.Effort}, {c.Speed, e.Speed}} {
		if pair[0] != nil {
			incomplete = incomplete || pair[1] == nil
			mismatch = mismatch || !equal(pair[0], pair[1])
		}
	}
	switch {
	case e.Error != nil:
		e.Reason = ptr("launch_failed")
	case !report.Confirmed:
		e.Reason = ptr("unconfirmed")
	case incomplete:
		e.Reason = ptr("incomplete")
	case mismatch:
		e.Reason = ptr("mismatch")
	default:
		e.Confirmed = true
	}
	c.Launch = e
	return nil
}

func (r repository) launched() (object, error) {
	var report launchReport
	if err := input(&report); err != nil {
		return nil, err
	}
	if report.Protocol != 1 {
		return nil, kit.Errorf("protocol", "需要启动回报协议 1")
	}
	id, ok := os.LookupEnv("AIGIT_CARD_ID")
	if !ok {
		return nil, kit.Errorf("changed", "缺少任务卡号")
	}
	execution, ok := os.LookupEnv("AIGIT_CARD_EXECUTION")
	if !ok {
		return nil, kit.Errorf("changed", "缺少执行号")
	}
	h := r.history()
	lock, err := r.lock()
	if err != nil {
		return nil, err
	}
	defer func() {
		if lock != nil {
			lock.Unlock()
		}
	}()
	cs, err := r.load(true)
	if err != nil {
		return nil, err
	}
	c, err := cs.find(id)
	if err != nil {
		return nil, err
	}
	if c.ID != id || cs.worker(c) != c {
		return nil, kit.Errorf("changed", "任务卡已换机或卡号不符")
	}
	if err = c.recordLaunch(report, execution, r.work); err != nil {
		return nil, err
	}
	if err = c.save(r.root); err != nil {
		return nil, err
	}
	cs.updateFacts(h)
	lock.Unlock()
	lock = nil
	if c.EditPending {
		cs.notifyEdit(c)
	}
	return object{"ok": true, "protocol": 1, "launch": c.launchView()}, nil
}
