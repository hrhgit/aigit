package main

import (
	"fmt"
	"math"
	"slices"
	"strconv"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type watchOptions struct {
	once                           bool
	at, every, estimate            *int64
	completed, overdue, testFailed *string
}

func (o *watchOptions) flags(b *arguments) {
	var at, every, estimate *string
	b.str(&at, "at", "首次执行时间，含时区")
	b.str(&every, "every", "执行间隔，如 30m")
	b.str(&o.completed, "completed", "卡完成时触发，* 表示全部")
	b.str(&o.overdue, "overdue", "卡超时触发")
	b.str(&estimate, "estimate", "预估时长，如 1h")
	b.str(&o.testFailed, "test-failed", "测试失败时触发")
	b.Flags.BoolVar(&o.once, "once", false, "只执行一次")
	b.apply = append(b.apply, func() {
		b.conflict("completed", "at", "every")
		b.conflict("overdue", "at", "every", "completed")
		b.conflict("test-failed", "at", "every", "completed", "overdue")
		if (o.overdue == nil) != (estimate == nil) {
			b.Misused("--overdue 和 --estimate 要一起用")
		}
		if at != nil {
			stamp, err := time.Parse(time.RFC3339, *at)
			if err != nil {
				b.Misused("时间格式有误：%s", *at)
			}
			o.at = ptr(stamp.Unix())
		}
		o.every = duration(b, every)
		o.estimate = duration(b, estimate)
	})
}

func duration(b *arguments, s *string) *int64 {
	if s == nil {
		return nil
	}
	if len(*s) > 1 {
		unit := map[byte]int64{'s': 1, 'm': 60, 'h': 3600, 'd': 86400}[(*s)[len(*s)-1]]
		n, err := strconv.ParseInt((*s)[:len(*s)-1], 10, 64)
		if err == nil && unit != 0 && n > 0 && n <= math.MaxInt64/unit {
			return ptr(n * unit)
		}
	}
	b.Misused("请用正整数加 s、m、h 或 d 表示时长，如 30m")
	return nil
}

type condition struct {
	Kind    string  `json:"kind"`
	At      *int64  `json:"at,omitzero"`
	Every   *int64  `json:"every,omitzero"`
	Card    *string `json:"card,omitzero"`
	Seconds *int64  `json:"seconds,omitzero"`
	Name    *string `json:"name,omitzero"`
}

func (c condition) MarshalJSON() ([]byte, error) {
	if c.Kind == "clock" {
		return encode(object{"kind": c.Kind, "at": c.At, "every": c.Every}), nil
	}
	type plain condition
	return encode(plain(c)), nil
}

func (c condition) valid() bool {
	switch c.Kind {
	case "clock":
		return c.At != nil && (c.Every == nil || *c.Every > 0)
	case "completed":
		return c.Card != nil
	case "overdue":
		return c.Card != nil && c.Seconds != nil
	case "test_failed":
		return c.Name != nil
	}
	return false
}

func (o watchOptions) resolve(cs *cards) (condition, error) {
	if id := first(o.completed, o.overdue); id != nil {
		if *id != "*" {
			c, err := cs.find(*id)
			if err != nil {
				return condition{}, err
			}
			id = &c.ID
		}
		if o.completed != nil {
			return condition{Kind: "completed", Card: id}, nil
		}
		return condition{Kind: "overdue", Card: id, Seconds: o.estimate}, nil
	}
	if o.testFailed != nil {
		if strings.TrimSpace(*o.testFailed) == "" {
			return condition{}, kit.Errorf("usage", "请写明测试块或用例名")
		}
		return condition{Kind: "test_failed", Name: o.testFailed}, nil
	}
	if o.at == nil {
		if o.every == nil {
			return condition{}, kit.Errorf("usage", "请选择 --at、--every、--completed、--overdue 或 --test-failed")
		}
		at := now()
		if *o.every > math.MaxInt64-at {
			return condition{}, kit.Errorf("usage", "时间超出范围")
		}
		o.at = ptr(at + *o.every)
	}
	return condition{Kind: "clock", At: o.at, Every: o.every}, nil
}

func (c condition) single() bool {
	return c.Kind == "clock" && c.Every == nil || c.Card != nil && *c.Card != "*"
}

func (c condition) label() string {
	switch c.Kind {
	case "clock":
		s := kit.UTCTime(*c.At)
		if c.Every != nil {
			s += "，每 " + kit.FormatDuration(*c.Every)
		}
		return s
	case "completed":
		return "任务卡 " + *c.Card + " 完成"
	case "overdue":
		return "任务卡 " + *c.Card + " 超过 " + kit.FormatDuration(*c.Seconds)
	default:
		return "测试 " + *c.Name + " 失败"
	}
}

type trigger struct{ key, reason string }

func (w *rule) events(cs *cards, failures []object, at int64) []trigger {
	c := w.Condition
	var events []trigger
	seen := map[string]bool{}
	for _, key := range w.Seen {
		seen[key] = true
	}
	switch c.Kind {
	case "clock":
		key := strconv.FormatInt(*c.At, 10)
		if at >= *c.At && !seen[key] {
			events = append(events, trigger{key, "定时任务到点 " + kit.UTCTime(*c.At)})
		}
	case "test_failed":
		name := *c.Name
		present := map[string]bool{}
		for _, f := range failures {
			block, ok := f["block"].(string)
			if !ok {
				continue
			}
			if f["unverified"] == true || f["timed_out"] == true || f["state"] != "failing" {
				present[block] = true
				continue
			}
			cases, _ := f["failed_tests"].([]any)
			if name != "*" && name != block && !slices.Contains(cases, any(name)) {
				continue
			}
			present[block] = true
			if !seen[block] {
				commit, ok := f["since_commit"].(string)
				if !ok {
					commit = "未知"
				}
				events = append(events, trigger{block, fmt.Sprintf("主干测试 %s 失败，测试块 %s，起始提交 %s", name, block, commit)})
			}
		}
		w.Seen = slices.DeleteFunc(w.Seen, func(k string) bool { return !present[k] })
	case "completed", "overdue":
		for _, item := range cs.items {
			if *c.Card == "*" &&
				(item.Watch != nil || item.Message != nil) || *c.Card != "*" &&
				*c.Card != item.ID || seen[item.ID] || item.ephemeral || !cs.visible(item) {
				continue
			}
			s := cs.worker(item)
			if s.unavailable || seen[s.ID] || *c.Card != "*" && *c.Card != s.ID {
				continue
			}
			if c.Kind == "completed" && s.Reason == done {
				events = append(events, trigger{s.ID, "任务卡 " + s.ID + " 已完成"})
			}
			if c.Kind == "overdue" && s.State == active && s.Result == nil && s.Start <= at-*c.Seconds {
				events = append(events, trigger{s.ID, fmt.Sprintf("任务卡 %s 仍在执行，已达到预估时长 %s", s.ID, kit.FormatDuration(*c.Seconds))})
			}
		}
	}
	return events
}
