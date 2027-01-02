package main

import (
	"encoding/json/v2"
	"math"
	"os"
	"strconv"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 额度记录留在执行机。重启后仍认同一次指令、同一个重置点和已用的重试次数。
type quotaWait struct {
	OrderAt int64   `json:"order_at"`
	Reset   *int64  `json:"reset_at"`
	Tried   *int64  `json:"tried_at"`
	Model   *string `json:"model"`
	Retries uint64  `json:"retries"`
	probing bool
}
type quotaAnswer struct {
	OK     bool    `json:"ok"`
	State  *string `json:"state"`
	Reason *string `json:"reason"`
	Reset  *int64  `json:"reset_at"`
}

func (d *dispatch) ask(c *card, args ...string) (quotaAnswer, error) {
	cmd, err := d.agentCommand(c.Dir, nil, append(args, "--json")...)
	if err != nil {
		return quotaAnswer{}, err
	}
	data, err := cmd.Output()
	var answer quotaAnswer
	if err != nil || kit.Decode(data, &answer) != nil || !answer.OK {
		return quotaAnswer{}, nil
	}
	return answer, nil
}

func (d *dispatch) query(c *card, model *string) (quotaAnswer, error) {
	args := []string{"quota", *c.To}
	if model != nil {
		args = append(args, "--model", *model)
	}
	return d.ask(c, args...)
}

type quotaKey struct {
	host, model string
	specified   bool
}
type quotaRound map[quotaKey]quotaAnswer

// 同一批、同一宿主和模型只问一次。重置点已过却问不到时只实试一次。
func (round quotaRound) recheck(d *dispatch, c *card) (*quotaWait, error) {
	var orderAt int64
	if c.Order != nil {
		orderAt = c.Order.At
	}
	w := quotaWait{OrderAt: orderAt}
	if !c.quotaWait() {
		return &w, nil
	}
	if c.Wait.StartedOrderAt != nil {
		w.OrderAt = *c.Wait.StartedOrderAt
	}
	data, err := os.ReadFile(d.file(c.ID, "quota"))
	if err == nil {
		var saved quotaWait
		if err := kit.Decode(data, &saved); err != nil {
			return nil, err
		}
		if saved.OrderAt == w.OrderAt {
			w = saved
		}
	} else if !os.IsNotExist(err) {
		return nil, err
	}
	model := c.Model
	if model == nil {
		model = w.Model
	}
	key := quotaKey{*c.To, value(model), model != nil}
	answer, ok := round[key]
	if !ok {
		answer, err = d.query(c, model)
		if err != nil {
			return nil, err
		}
		round[key] = answer
	}
	switch value(answer.State) {
	case "available":
		w.OrderAt = orderAt
		return &w, nil
	case "exhausted":
		w.Reset = answer.Reset
	default:
		if w.Reset != nil && *w.Reset <= time.Now().Unix() && (w.Tried == nil || *w.Tried != *w.Reset) {
			w.Tried = w.Reset
			w.probing = true
			if err := w.save(d, c); err != nil {
				return nil, err
			}
			w.OrderAt = orderAt
			return &w, nil
		}
	}
	return nil, w.postpone(d, c)
}

func (w *quotaWait) save(d *dispatch, c *card) error {
	data, err := json.Marshal(w)
	if err != nil {
		return err
	}
	return kit.WriteAtomic(d.file(c.ID, "quota"), data)
}

func (w *quotaWait) postpone(d *dispatch, c *card) error {
	now := time.Now().Unix()
	var check int64
	if w.Reset != nil && *w.Reset > now {
		check = *w.Reset
	} else {
		interval, err := d.git.Config("aigit-dispatch.quotaInterval")
		if err != nil {
			return err
		}
		seconds := int64(300)
		if interval != nil {
			seconds, err = strconv.ParseInt(strings.TrimSpace(*interval), 10, 64)
		}
		if err != nil || seconds <= 0 || seconds > math.MaxInt64-now {
			return kit.Errorf("config", "aigit-dispatch.quotaInterval 要是大于 0 的秒数")
		}
		check = now + seconds
	}
	if err := w.save(d, c); err != nil {
		return err
	}
	return command(d.git.CommonDir, nil, "card", "retry", c.ID, "--wait", "quota", "--check-at", strconv.FormatInt(check, 10), "--expect", c.Revision)
}

func (w *quotaWait) interrupted(d *dispatch, c *card, turn *turn, model *string) (bool, error) {
	var stop quotaAnswer
	if turn != nil {
		var err error
		stop, err = d.ask(c, "stop-reason", *c.To+"/"+turn.Session, "--start", strconv.FormatInt(*turn.Start, 10))
		if err != nil {
			return false, err
		}
	}
	probing := w.probing
	w.probing = false
	reason := value(stop.Reason)
	switch {
	case reason == "quota" && stop.Reset != nil:
		w.Reset = stop.Reset
	case stop.Reason == nil || reason == "unknown" || reason == "quota":
		snapshot, err := d.query(c, model)
		if err != nil {
			return false, err
		}
		switch {
		case value(snapshot.State) == "exhausted":
			w.Reset = snapshot.Reset
		case reason == "quota" || probing && (snapshot.State == nil || *snapshot.State == "unknown"):
			w.Reset = nil
		default:
			return false, nil
		}
	default:
		return false, nil
	}
	if c.Model == nil {
		w.Model = model
	}
	return true, w.postpone(d, c)
}
