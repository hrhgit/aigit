package main

import (
	"bytes"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (cs *cards) notify(drop []string) ([]object, error) {
	for _, c := range cs.items {
		if c.machine == nil && c.State == active && c.EditPending {
			cs.notifyEdit(c)
		}
	}
	for _, c := range cs.items {
		if c.ReportPending && c.machine == nil {
			if err := cs.report(c); err != nil {
				warn(err, "任务卡 %s 的结果待重试：%v", c.ID, err)
			}
		}
	}
	return cs.notifyReady(drop)
}

func (cs *cards) notifyReady(drop []string) ([]object, error) {
	var ids, stop []string
	for _, c := range cs.items {
		if cs.wanted(c) {
			if c.State != active {
				err := cs.objectsReady(c)
				if kit.IsCode(err, "handoff_waiting") {
					continue
				}
				if err != nil {
					return nil, err
				}
			}
			ids = append(ids, c.ID)
		}
		if c.here() && c.Reason == stopped && !c.pausedAtCreation() {
			stop = append(stop, c.ID)
		}
	}
	stop = append(stop, drop...)
	if len(ids)+len(stop) == 0 {
		return nil, nil
	}
	return cs.sendReady(ids, stop)
}

func (r repository) sendReady(ids, stop []string) ([]object, error) {
	names, err := r.listeners()
	if err != nil {
		return nil, err
	}
	data := encode(object{"protocol": 1, "cards": ids, "stop": stop})
	var told []object
	for _, name := range names {
		cmd := kit.Command(r.work, "", name, "cards-ready", "--json")
		cmd.Stdin = bytes.NewReader(data)
		out, err := cmd.Output()
		var answer object
		parsed := kit.Decode(out, &answer)
		ok := err == nil && parsed == nil && answer["ok"] == true
		if !ok {
			warn(nil, "派工插件 %s 没有接下任务卡：%v", name, answer["message"])
		}
		told = append(told, object{"name": name, "ok": ok, "error": answer["error"], "message": answer["message"]})
	}
	return told, nil
}

func (r repository) deliveryLock(c *card) string { return filepath.Join(r.root, "edit-"+c.ID+".lock") }
func (r repository) notifyEdit(c *card) {
	if err := r.deliverEdit(c); err != nil {
		warn(err, "任务卡 %s 的修改待送：%v", c.ID, err)
	}
}

func (r repository) deliverEdit(observed *card) error {
	delivery, err := kit.TryLock(r.deliveryLock(observed))
	if err != nil || delivery == nil {
		return err
	}
	defer delivery.Unlock()
	c, err := readCard(r.root, observed.ID)
	if err != nil {
		return err
	}
	_, _, ok := strings.Cut(value(c.Agent), "/")
	if c.State != active || !c.EditPending || !ok {
		return nil
	}
	text := "任务卡 " + c.ID + " 已更新，请按新的要求继续。"
	for _, field := range []struct {
		label string
		v     *string
	}{{"目标", c.Goal}, {"做法", c.Plan}, {"边界", ptr(strings.Join(c.Bounds, "、"))}, {"完成标准", c.DoneWhen}, {"模块", ptr(c.partNames())}} {
		if field.v != nil {
			text += "\n" + field.label + "：" + *field.v
		}
	}
	paths := slices.Clone(c.Files)
	if observed.Revision == c.Revision && equal(observed.Execution, c.Execution) {
		paths = append(paths, observed.actual...)
	}
	args := kit.SayArgs("card", "card-edit-"+c.ID, *c.Agent, text, sortedUnique(paths), true)
	if _, err = command(c.Dir, args...); err != nil {
		return err
	}
	return r.updateCard(c.ID, func(current *card) (bool, error) {
		if current.EditPending && current.Revision == c.Revision && equal(current.Execution, c.Execution) {
			current.EditPending = false
			return true, nil
		}
		return false, nil
	})
}

func (r repository) updateCard(id string, apply func(*card) (bool, error)) error {
	lock, err := r.lock()
	if err != nil {
		return err
	}
	defer lock.Unlock()
	c, err := readCard(r.root, id)
	if err != nil {
		return err
	}
	if save, err := apply(c); err != nil || !save {
		return err
	}
	return c.save(r.root)
}

func (c *card) sameReport(b *card) bool {
	return c.Generation == b.Generation &&
		c.State == b.State &&
		c.Reason == b.Reason &&
		c.ordered() == b.ordered() &&
		equal(c.Result, b.Result) &&
		slices.Equal(c.Left, b.Left) &&
		equal(c.By, b.By) &&
		equal(c.ByDir, b.ByDir)
}

func (r repository) settleReport(c *card) error {
	return r.updateCard(c.ID, func(current *card) (bool, error) {
		if current.ReportPending && current.sameReport(c) {
			current.ReportPending = false
			return true, nil
		}
		return false, nil
	})
}

func (r repository) ack(c *card, agent *string) (bool, error) {
	if _, ok := c.reportTarget(); !ok {
		return false, kit.Errorf("not_sender", "请在发卡机器上用发卡会话签收结果")
	}
	if c.machine != nil || !equal(agent, c.By) {
		return false, kit.Errorf("not_sender", "只有发卡会话可以签收结果")
	}
	if c.State != paused && c.State != closed {
		return false, nil
	}
	delivery, err := kit.Lock(r.deliveryLock(c))
	if err != nil {
		return false, err
	}
	defer delivery.Unlock()
	current, err := readCard(r.root, c.ID)
	if err != nil {
		return false, err
	}
	if !current.sameReport(c) {
		return false, kit.Errorf("changed", "任务卡结果已经变化，请重新读取")
	}
	if _, err = command(*c.ByDir, kit.RecallArgs("card", "card-"+c.ID)...); err != nil {
		return false, err
	}
	if current.ReportPending {
		err = r.settleReport(current)
	}
	return true, err
}

func (cs *cards) report(observed *card) error {
	delivery, err := kit.Lock(cs.deliveryLock(observed))
	if err != nil {
		return err
	}
	defer delivery.Unlock()
	c, err := readCard(cs.root, observed.ID)
	if err != nil {
		return err
	}
	if !c.ReportPending || !c.sameReport(observed) {
		return nil
	}
	sent, err := cs.sendResult(c)
	if err != nil || !sent {
		return err
	}
	return cs.settleReport(c)
}

// sendResult leaves the result with the session that sent the card, which may
// have ended: it is told when it comes back. Without its directory there is
// nowhere to leave it, so the report stays pending.
func (cs *cards) sendResult(c *card) (bool, error) {
	_, ok := c.reportTarget()
	if !ok || c.Reason == none {
		return true, nil
	}
	dir := *c.ByDir
	if info, err := os.Stat(dir); err != nil || !info.IsDir() {
		return false, nil
	}
	outcome := map[reason]string{done: "做完了", dropped: "被放弃了", replaced: "被替换了", failed: "没做成", blocked: "做不下去了", stopped: "被停下了"}[c.Reason]
	next := "。要接着改就发一张带 `--follows " + c.ID + "` 的新卡"
	if c.State == paused {
		next = "。要接着做用 `aigit card continue " + c.ID + "`"
	} else if c.Reason == done && (c.Agent != nil || c.On != nil) {
		next = "。给原会话排下一件事用 `aigit card new --append " + c.ID + " --goal <新目标>`"
	}
	result := clip(*first(c.Result, ptr("没写结果")), 1000)
	if len(c.Left) > 0 {
		result += "\n没做完或没验证的：" + clip(strings.Join(c.Left, "；"), 500)
	}
	text := fmt.Sprintf("你派出去的任务卡 %s（%s）%s：%s\n先核对再用：`aigit card show %s` 看改动和落地提交，加 `--recent` 看它最后怎么做的%s。", c.ID, c.headline(), outcome, result, c.ID, next)
	// 派工会话的进程已经退出时，交给原来的派工目录续开。重试沿用同一个消息键。
	if slices.ContainsFunc(cs.items, func(sender *card) bool { return sender.here() && sender.Reason == done && equal(sender.Agent, c.By) }) && !slices.ContainsFunc(cs.items, func(sender *card) bool { return sender.here() && sender.State == active && equal(sender.Agent, c.By) }) {
		key := "card-" + c.ID + "-" + fmt.Sprint(c.ordered())
		reply, err := cs.followUp(*c.By, &key, text, false, nil)
		if err != nil || reply["card"] != nil {
			return err == nil, err
		}
	}
	args := kit.SayArgs("card", "card-"+c.ID, *c.By, text, nil, true)
	if c.Reason == stopped {
		if caller := kit.CurrentAgent(dir); caller != nil {
			args = append(args, "--cause", *caller)
		}
	}
	_, err := command(dir, args...)
	return err == nil, err
}
