package main

import (
	"fmt"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type state string
type reason string

const (
	waiting state = "waiting"
	active  state = "active"
	paused  state = "paused"
	closed  state = "closed"
)
const (
	none     reason = ""
	stopped  reason = "stopped"
	blocked  reason = "blocked"
	failed   reason = "failed"
	done     reason = "done"
	dropped  reason = "dropped"
	replaced reason = "replaced"
)

// 省略或 null 表示没有原因。显式给出的字符串必须是已知原因，包括空串也要核对。
func (r *reason) UnmarshalText(text []byte) error {
	v := reason(text)
	if v.parent() == "" {
		return kit.Errorf("format", "未知的任务卡原因 %q", text)
	}
	*r = v
	return nil
}

func (r reason) parent() state {
	switch r {
	case stopped, blocked, failed:
		return paused
	case done, dropped, replaced:
		return closed
	case none:
		return ""
	}
	return ""
}

func (c *card) validate() error {
	if c.Format != 2 {
		return kit.Errorf("format", "不支持的任务卡格式，需要格式 2，原文件已保留")
	}
	switch c.State {
	case waiting, active:
		if c.Reason != none {
			return kit.Errorf("format", "状态 %s 不接受原因 %s", c.State, c.Reason)
		}
	case paused, closed:
		if c.Reason.parent() != c.State {
			return kit.Errorf("format", "状态 %s 的原因无效：%s", c.State, c.Reason)
		}
	default:
		return kit.Errorf("format", "未知的任务卡状态 %q", c.State)
	}
	if c.Moving != nil {
		if c.Moving.Previous == nil {
			return kit.Errorf("format", "缺少交接前的任务卡")
		}
		return c.Moving.Previous.validate()
	}
	return nil
}

func (c *card) awaiting() bool {
	return c.machine == nil && c.To == nil && c.State == active && c.Result != nil
}

// 建卡时就暂停，尚未发出叫停指令，也没有要停下的进程。
func (c *card) pausedAtCreation() bool {
	return c.State == paused && c.Reason == stopped && c.Order == nil && c.Dir == ""
}

func (c *card) away() bool  { return c.State != closed && c.On != nil }
func (c *card) here() bool  { return c.machine == nil && c.To != nil && c.On == nil }
func (c *card) fresh() bool { return c.State == active && c.last >= now()-86400 }
func (c *card) ordered() int64 {
	if c.Order != nil {
		return c.Order.At
	}
	return 0
}

func (c *card) older(other *card) bool {
	return c.Generation < other.Generation || c.Generation == other.Generation && c.ordered() < other.ordered()
}

func (c *card) owns(agent *string, dir string) bool {
	if c.machine != nil || c.On != nil {
		return false
	}
	if c.Agent != nil {
		return equal(c.Agent, agent)
	}
	return c.Dir != "" && c.Dir == dir
}

// 派工刚开工、还没报会话号时，只有带着本次执行号的才是它。
// 同目录的旧会话只按目录对得上，不能把它当成自己的卡。
func (c *card) unclaimedRun() bool {
	return c.here() && c.Agent == nil && !equal(c.Execution, agentEnv("AIGIT_CARD_EXECUTION"))
}

func (c *card) label() string {
	if c.Reason == none {
		return string(c.State)
	}
	return fmt.Sprintf("%s (%s)", c.State, c.Reason)
}

func (c *card) leftTag() string {
	if len(c.Left) == 0 {
		return ""
	}
	return fmt.Sprintf(" · 还剩 %d 项没做完或没验证", len(c.Left))
}

func title(s string) string { return strings.ToUpper(s[:1]) + s[1:] }

// 派工版本里的状态沿用 Rust 枚举的写法，执行中改计划不换执行凭据。
func (c *card) dispatchRevision() string {
	label := title(string(c.State))
	if c.Reason != none {
		label += "(" + title(string(c.Reason)) + ")"
	}
	rev := fmt.Sprintf("%d:%d:%s:%s", c.Generation, c.ordered(), value(c.Execution), label)
	if c.State == waiting && c.Revision != 0 {
		rev += fmt.Sprintf(":%d", c.Revision)
	}
	return rev
}

func (c *card) expect(rev string) error {
	if !c.here() || c.dispatchRevision() != rev {
		return kit.Errorf("changed", "任务卡已有更新的执行轮次或指令")
	}
	return nil
}

func (c *card) expectExecutor(execution *string, dir string, agent *string) error {
	host, _, ok := strings.Cut(value(agent), "/")
	if !c.here() || c.State != active || execution == nil || !equal(c.Execution, execution) || c.Dir != normalize(dir) || agent != nil &&
		(c.Agent != nil &&
			!equal(c.Agent, agent) || !ok || host != *c.To) {
		return kit.Errorf("changed", "结果或操作来自旧的或不同的执行轮次、目录或会话")
	}
	return nil
}

// keepsResult 说明已写的结果还能用：它回答的就是现在这版计划。
// 开工以后才改的计划按没回答算，接着做时重新写。
func (c *card) keepsResult() bool {
	return c.Result != nil && c.Started != nil && *c.Started == c.Revision
}

func (c *card) recordResult(result string, lessons, left []string) {
	// 写结果也算卡变了一版，计划没变，要一起往前挪。
	if c.Started != nil && *c.Started == c.Revision {
		c.Started = ptr(c.Revision + 1)
	}
	c.Revision++
	if c.Execution != nil {
		r := executionResult{*c.Execution, result, lessons, left}
		n := len(c.ExecutionResults)
		if n > 0 && c.ExecutionResults[n-1].Execution == r.Execution {
			c.ExecutionResults[n-1] = r
		} else {
			c.ExecutionResults = append(c.ExecutionResults, r)
		}
	}
	c.Result, c.Lessons, c.Left = &result, lessons, left
}

func (c *card) reportTarget() (string, bool) {
	_, session, ok := strings.Cut(value(c.By), "/")
	return session, ok && c.ByDir != nil
}

func (c *card) markReport() {
	_, ok := c.reportTarget()
	c.ReportPending = ok && (c.State == paused || c.State == closed)
}

func (c *card) finish(why reason, result *string, lessons, left []string) {
	c.EditPending = false
	c.End = ptr(now())
	c.State, c.Reason = closed, why
	c.Wait = nil
	c.Result, c.Lessons, c.Left = result, lessons, left
	c.markReport()
}

func (c *card) setOrder(say *string) {
	c.Order = &order{max(now(), c.ordered()+1), say}
	c.markReport()
}

func (c *card) pause(why reason, result *string) {
	c.Execution = nil
	c.State, c.Reason = paused, why
	c.Wait = nil
	c.Result, c.Started = result, nil // 这里写的是停下的原因，不是做完的结果
	c.setOrder(nil)
}

func (c *card) dropStaleResult() {
	if !c.keepsResult() {
		c.Result, c.Lessons, c.Left = nil, nil, nil
	}
}

func (c *card) resume(say *string) {
	c.Launch = nil
	c.Execution = nil
	c.State, c.Reason = waiting, none
	c.Wait = nil
	c.Result = nil
	c.Left = nil
	c.setOrder(say)
}

func (c *card) restoreOrder(previous *order) {
	var at int64
	var say *string
	if previous != nil {
		at, say = previous.At, previous.Say
	}
	if c.Wait != nil && c.Wait.StartedOrderAt == nil {
		w := *c.Wait
		w.StartedOrderAt = &at
		c.Wait = &w
	}
	c.Order = &order{max(now(), c.ordered()+1), say}
}

func (c *card) retry(why *string, checkAt, orderAt *int64) error {
	var w *wait
	if (why == nil) != (checkAt == nil) {
		return kit.Errorf("usage", "--wait 和 --check-at 要一起使用")
	}
	if why != nil {
		r := strings.TrimSpace(*why)
		if r == "" {
			return kit.Errorf("usage", "--wait 原因码不能为空")
		}
		if *checkAt <= 0 {
			return kit.Errorf("usage", "--check-at 需要有效的 Unix 秒时间戳")
		}
		w = &wait{r, *checkAt, now(), ptr(c.ordered())}
	}
	if !c.here() {
		return kit.Errorf("not_dispatched", "只有本机派工的任务卡可以重试")
	}
	if orderAt != nil && *orderAt != c.ordered() {
		return kit.Errorf("changed", "任务卡已有更新的指令，忽略迟到的重试")
	}
	if c.State == active {
		c.State = waiting
		c.Launch = nil
		c.dropStaleResult()
		c.Wait = w
		return nil
	}
	if c.State != waiting || w == nil || c.Wait == nil {
		return kit.Errorf("not_active", "只有正在做的任务卡可以重试")
	}
	if c.Wait.Reason == w.Reason {
		w.Since = c.Wait.Since
		if c.Wait.StartedOrderAt != nil {
			w.StartedOrderAt = c.Wait.StartedOrderAt
		}
	}
	c.Wait = w
	return nil
}

func (w *wait) tag(at int64) string {
	if w == nil {
		return ""
	}
	label := "已到点"
	if at < w.CheckAt {
		label = "还有 " + kit.FormatDuration(w.CheckAt-at)
	}
	return fmt.Sprintf(" [等 %s，到 %s（%s）]", w.Reason, kit.UTCTime(w.CheckAt), label)
}

func (c *card) public() object {
	row := asObject(c)
	for _, key := range []string{"moving", "handoff_orders", "move_results", "edit_pending", "own_stop"} {
		delete(row, key)
	}
	if c.Reason == none {
		row["reason"] = nil
	}
	if c.here() {
		row["dispatch_revision"] = c.dispatchRevision()
	}
	if c.Order != nil {
		row["order"].(object)["stopped"] = c.State == paused
	}
	return row
}
