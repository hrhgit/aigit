package main

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"slices"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

type deliverySample struct {
	ID      string                  `json:"id"`
	Status  string                  `json:"status"`
	Via     string                  `json:"via"`
	Before  []struct{ Text string } `json:"before"`
	After   []struct{ Text string } `json:"after"`
	Anchor  *int64                  `json:"anchor_at"`
	Trigger []uint64                `json:"triggers"`
	Message *struct{ Text string }  `json:"message"`
}

func deliveryProgram(t *testing.T, r *rig) func(any, ...string) bool {
	t.Helper()
	bin := kittest.Program(t, "aigit-delivery", "aigit-plus/aigit-delivery")
	r.git("-C", r.dir, "config", "aigit.delivery.program", bin)
	run := func(args ...string) ([]byte, error) {
		cmd := exec.Command(bin, append(args, "--json")...)
		cmd.Dir, cmd.Env = r.dir, r.scene.env
		return cmd.CombinedOutput()
	}
	if out, err := run("install"); err != nil {
		t.Fatalf("登记采集插件：%v %s", err, out)
	}
	return func(into any, args ...string) bool {
		raw, err := run(args...)
		if err != nil {
			var report struct {
				Error string `json:"error"`
			}
			if json.Unmarshal(raw, &report) == nil && report.Error == "not_found" {
				return false
			}
			t.Fatalf("%v：%v %s", args, err, raw)
		}
		if err := json.Unmarshal(raw, into, json.MatchCaseInsensitiveNames(true)); err != nil {
			t.Fatalf("%v：%v %s", args, err, raw)
		}
		return true
	}
}

func outputRows(r *rig, first, last int) {
	for n := first; n <= last; n++ {
		r.remember(payload{"type": "response_item", "timestamp": now(), "payload": payload{
			"type": "message", "role": "assistant", "content": []payload{{"type": "output_text", "text": fmt.Sprint(n)}},
		}})
	}
}

func TestDeliveryArchive(t *testing.T) {
	t.Parallel()
	r := newRig(t, "codex")
	run := deliveryProgram(t, r)
	r.begin()
	var show struct{ Delivery deliverySample }
	await := func(id, state string, after int) deliverySample {
		r.eventually(fmt.Sprintf("采样 %s 应是 %s，送话后 %d 条，当前 %+v", id, state, after, show.Delivery), func() bool {
			return run(&show, "show", id) && show.Delivery.Status == state && len(show.Delivery.After) == after
		})
		return show.Delivery
	}
	outputRows(r, 1, 12)
	m := r.say("核对失败用例", "--from", "ci", "--when", "next")
	has(t, r.fire(onStep, ""), m.ID)
	before := await(m.ID, "collecting", 0)
	if len(before.Before) != 10 || before.Before[0].Text != "3" || before.Before[9].Text != "12" ||
		before.Message == nil || before.Message.Text != "核对失败用例" || before.Via != "text" {
		t.Fatalf("送话前的记录不对：%+v", before)
	}

	r.remember(r.line("这行是用户的话"))
	r.remember(payload{"type": "response_item", "timestamp": now(), "payload": payload{"type": "function_call", "name": "check"}})
	outputRows(r, 13, 16)
	r.fire(onStop, "")
	await(m.ID, "collecting", 4)
	if !r.kill() {
		t.Fatal("没能重启底座")
	}
	r.fire(onPrompt, "接着做")
	outputRows(r, 17, 25)
	r.fire(onStop, "")
	full := await(m.ID, "complete", 10)
	for i, row := range full.After {
		if row.Text != fmt.Sprint(13+i) {
			t.Fatalf("第 %d 条后续输出不对：%+v", i+1, row)
		}
	}
	if !slices.Equal(before.Before, full.Before) {
		t.Fatalf("完成后更改了送话前的文字：%+v", full)
	}

	manual := r.say("手工补一句", "--when", "next", "--need", "read")
	dropped := r.say("改主意了", "--from", "ci", "--when", "next", "--need", "read")
	r.ask(&struct{}{}, "recall", dropped.ID)
	has(t, r.fire(onPrompt, "检查别的"), manual.ID)
	r.fire(onStop, "")

	wake := r.say("叫醒查一遍", "--when", "idle", "--wake", "--from", "ci")
	in := r.arrived(1)
	r.becomes(wake.ID, "delivered", "")
	pending := await(wake.ID, "collecting", 0)
	if pending.Anchor != nil {
		t.Fatalf("只进了宿主队列时已有收话位置：%+v", pending)
	}
	outputRows(r, 26, 27)
	r.remember(r.line(in))
	r.fire(onPrompt, in)
	outputRows(r, 28, 29)
	r.fire(onEnd, "")
	last := await(wake.ID, "short", 2)
	if last.Via != "wake" || last.Anchor == nil || len(last.Before) != 10 ||
		last.Before[9].Text != "27" || last.After[0].Text != "28" {
		t.Fatalf("应以会话记下送话的位置为界：%+v", last)
	}
	var listed struct{ Deliveries []deliverySample }
	run(&listed, "list", "--session", r.to)
	if len(listed.Deliveries) != 2 {
		t.Fatalf("手工送话、撤回、重启都不应多出采样：%+v", listed)
	}
}

func TestDirectDeliveryReceipt(t *testing.T) {
	t.Parallel()
	r := newRig(t, "codex")
	run := deliveryProgram(t, r)
	r.plugin("ci", `{"v":1,"match":{"type":"tool.ask"},"answer":true}`, `say {"text":"检查工具附话"}`)
	r.begin()
	outputRows(r, 1, 1)
	readOnly, err := os.Open(os.Args[0])
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = readOnly.Close() }()
	r.stdout = readOnly
	r.fire(onStep, "")
	r.stdout = nil
	has(t, r.fire(onStep, ""), "检查工具附话")
	outputRows(r, 2, 2)
	r.fire(onEnd, "")
	var listed struct{ Deliveries []deliverySample }
	r.eventually("只记录已经写给宿主的附话", func() bool {
		return run(&listed, "list") && len(listed.Deliveries) == 1 && listed.Deliveries[0].Status == "short"
	})
	var show struct{ Delivery deliverySample }
	run(&show, "show", listed.Deliveries[0].ID)
	d := show.Delivery
	if len(d.Trigger) != 1 || d.Via != "text" || len(d.Before) != 1 || len(d.After) != 1 ||
		d.Before[0].Text != "1" || d.After[0].Text != "2" {
		t.Fatalf("附话采样不对：%+v", d)
	}
}
