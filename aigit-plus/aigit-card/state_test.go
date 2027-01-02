package main

import (
	"strings"
	"testing"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func dispatched() *card {
	c := queue("deadbeef", plan{Goal: ptr("测试等待"), To: ptr("codex"), Model: ptr("m"), Effort: ptr("high")}, nil, strings.Repeat("0", 40))
	c.State = active
	c.Dir = "/tmp/work"
	c.Agent = ptr("codex/s1")
	return c
}

func TestUTC(t *testing.T) {
	for at, want := range map[int64]string{0: "1970-01-01 00:00:00 UTC", 1709164800: "2024-02-29 00:00:00 UTC", 1798569900: "2026-12-29 18:45:00 UTC"} {
		if got := kit.UTCTime(at); got != want {
			t.Error(got)
		}
	}
}

func TestRetry(t *testing.T) {
	c := dispatched()
	quota, at := "quota", now()+300
	for _, err := range []error{c.retry(&quota, nil, nil), c.retry(nil, &at, nil), c.retry(ptr("  "), &at, nil), c.retry(&quota, ptr(int64(0)), nil)} {
		if !kit.IsCode(err, "usage") {
			t.Fatal(err)
		}
	}
	if err := c.retry(&quota, &at, ptr(int64(0))); err != nil {
		t.Fatal(err)
	}
	if c.State != waiting || c.Dir != "/tmp/work" || *c.Agent != "codex/s1" || *c.Model != "m" || *c.Effort != "high" || c.Wait.CheckAt != at || c.Wait.Reason != quota {
		t.Fatal(c)
	}
	since := c.Wait.Since
	at += 600
	if err := c.retry(&quota, &at, ptr(int64(0))); err != nil || c.Wait.Since != since || c.Wait.CheckAt != at {
		t.Fatal(err, c.Wait)
	}
}

func TestResultSurvivesOnlyTheSamePlan(t *testing.T) {
	at := now() + 60
	written := func() *card {
		c := dispatched()
		c.Started = ptr(c.Revision)
		c.recordResult("做完了", nil, []string{"没跑全仓"})
		return c
	}
	c := written()
	if err := c.retry(ptr("quota"), &at, nil); err != nil || value(c.Result) != "做完了" || len(c.Left) != 1 {
		t.Fatal(err, c.Result, c.Left)
	}
	// 开工以后改过计划，旧结果不能拿来交差。
	c = written()
	c.Revision++
	if err := c.retry(ptr("quota"), &at, nil); err != nil || c.Result != nil || c.Left != nil {
		t.Fatal(err, c.Result, c.Left)
	}
	// 先改计划再写结果也一样：开工时给的还是旧计划。
	c = dispatched()
	c.Started = ptr(c.Revision)
	c.Revision++
	c.recordResult("做完了", nil, nil)
	if c.keepsResult() {
		t.Fatal(c.Result)
	}
	// 停下时写进去的是原因。
	c = written()
	c.pause(stopped, ptr("额度用完"))
	if c.keepsResult() {
		t.Fatal(c.Result)
	}
}

func TestStaleRetry(t *testing.T) {
	c := dispatched()
	c.pause(stopped, nil)
	q, at, old := "quota", now()+60, int64(0)
	if c.Wait != nil || !kit.IsCode(c.retry(&q, &at, &old), "changed") || !kit.IsCode(c.retry(&q, &at, nil), "not_active") {
		t.Fatal(c)
	}
	c.resume(nil)
	c.State = active
	if !kit.IsCode(c.retry(&q, &at, &old), "changed") || c.State != active || c.Wait != nil {
		t.Fatal(c)
	}
}

func TestRestoreWait(t *testing.T) {
	c := dispatched()
	c.State = waiting
	c.Wait = &wait{Reason: "quota", CheckAt: 100, Since: 50}
	c.Order = &order{At: 95}
	c.restoreOrder(&order{At: 42})
	if c.ordered() <= 95 {
		t.Fatal(c.Order)
	}
	if err := c.retry(ptr("quota"), ptr(int64(200)), ptr(c.ordered())); err != nil || *c.Wait.StartedOrderAt != 42 || c.Wait.Since != 50 || c.Wait.CheckAt != 200 {
		t.Fatal(err, c.Wait)
	}
}

func TestCardFormat(t *testing.T) {
	c := dispatched()
	root := t.TempDir()
	if err := c.save(root); err != nil {
		t.Fatal(err)
	}
	if got, err := readCard(root, c.ID); err != nil || got.dispatchRevision() != "0:0::Active" || !confirmed(root, c.Agent, c.Dir) {
		t.Fatal(err, got)
	}
	for _, pair := range [][2]string{{"active", "oops"}, {"closed", "stopped"}, {"paused", ""}, {"paused", "unknown"}, {"unknown", ""}} {
		c.State = state(pair[0])
		c.Reason = reason(pair[1])
		if err := c.save(root); err != nil {
			t.Fatal(err)
		}
		if _, err := readCard(root, c.ID); err == nil {
			t.Error(pair)
		}
	}
}

func TestReasonWithoutValue(t *testing.T) {
	for _, s := range []state{active, waiting} {
		row := asObject(dispatched())
		row["state"] = s
		for _, input := range []any{nil, ""} {
			row["reason"] = input
			var got card
			err := kit.Decode(encode(row), &got)
			if input == nil && (err != nil || got.Reason != none) {
				t.Errorf("%s 应接受 null: %v", s, err)
			}
			if input == "" && err == nil {
				t.Errorf("%s 应拒绝空字符串", s)
			}
		}
	}
}

func TestHandoffReceiptFields(t *testing.T) {
	for _, data := range []string{
		`{"state":"accepted"}`,
		`{"blocked":null,"state":"cancelled"}`,
		`{"result":"停止","state":"dropped"}`,
		`{"error":"conflict","message":"文件冲突","state":"failed"}`,
	} {
		var r receipt
		if err := kit.Decode([]byte(data), &r); err != nil || string(encode(r)) != data {
			t.Fatalf("%s: %+v %v", data, r, err)
		}
	}
	for _, data := range []string{`{"state":"failed"}`, `{"state":"unknown"}`} {
		var r receipt
		if kit.Decode([]byte(data), &r) == nil {
			t.Fatal(data)
		}
	}
}
